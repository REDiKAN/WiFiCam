#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Виртуальный телефон для проверки WiFiCam без реального Android-устройства.

  - Отвечает на UDP-поиск ПК (порт 45890, WIFICAM_DISCOVER_V1).
  - Принимает TCP-подключение (порт 45891), читает HELLO и команды.
  - Генерирует H.264 (ffmpeg libx264) и шлёт CONFIG/STATUS/VIDEO по протоколу WiFiCam.
  - Камера "front" -> testsrc2 (движущаяся картинка), "back" -> testsrc (другая картинка).
  - Кодек берётся из HELLO (h264, h265, av1, vp9); --codecs ограничивает список, как у настоящего телефона.
  - По команде set_camera перезапускает поток с другой камеры.
  - По команде set_audio шлёт тон 440 Гц в AAC, по команде set_paused останавливает видео и звук.
  - --battery, --temp, --thermal и --recover-sec проверяют «Экономию батареи», --limit-kbit — медленный Wi-Fi.
  - Сопряжения не требует, как телефоны версий до 2.0.
  - --v14 ведёт себя как приложение версии 1.4 (без полей codec, codecs, bitrate и sizes).

Использование:  python sim_phone.py [--name "SimPhone (тест)"] [--id sim-phone]
"""
import argparse
import base64
import hashlib
import hmac
import json
import os
import re
import socket
import struct
import subprocess
import sys
import threading
import time

try:
    from cryptography.hazmat.primitives.ciphers.aead import AESGCM
except Exception:  # cryptography не установлена — режим --password будет недоступен
    AESGCM = None

DISCOVERY_PORT = 45890
VIDEO_PORT = 45891
DISCOVER_REQUEST = b"WIFICAM_DISCOVER_V1"
MSG_HELLO, MSG_CONTROL, MSG_STATUS, MSG_VIDEO, MSG_CONFIG, MSG_ERROR = 0x01, 0x02, 0x03, 0x10, 0x11, 0x7F
MSG_AUTH_INIT, MSG_AUTH_CHALLENGE, MSG_AUTH_FINISH = 0x04, 0x05, 0x06
MSG_AUDIO, MSG_AUDIO_CONFIG = 0x12, 0x13
# команда -> (поле STATUS, поле команды)
LOOK_COMMANDS = {
    "set_white_balance": ("whiteBalance", "mode"),
    "set_exposure_lock": ("exposureLock", "locked"),
    "set_focus_lock": ("focusLock", "locked"),
    "set_stabilization": ("stabilization", "enabled"),
}
# то же для полей вида {"value": ..., "available": [...]}
MODE_COMMANDS = {
    "set_flicker": "flicker",
    "set_noise_reduction": "noiseReduction",
    "set_sharpness": "sharpness",
    "set_effect": "effect",
}


def log(*a):
    print(time.strftime("%H:%M:%S"), *a, flush=True)


def pack_frame(t, payload):
    return bytes([t]) + struct.pack("<I", len(payload)) + payload


class FrameReader:
    def __init__(self, sock):
        self.sock = sock
        self.buf = bytearray()

    def _read_exact(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                return None
            self.buf += chunk
        out = bytes(self.buf[:n])
        del self.buf[:n]
        return out

    def read_frame(self):
        hdr = self._read_exact(5)
        if hdr is None:
            return None
        t = hdr[0]
        ln = struct.unpack("<I", hdr[1:5])[0]
        if ln > 1_000_000:
            return None
        payload = self._read_exact(ln)
        if payload is None:
            return None
        return t, payload


def normalize_nal(nal):
    i = 0
    while i < len(nal) and nal[i] == 0:
        i += 1
    return b"\x00\x00\x00\x01" + nal[i + 1:]


def nal_type(nal):
    return nal[4] & 0x1F if nal.startswith(b"\x00\x00\x00\x01") else nal[3] & 0x1F


class AnnexBParser:
    """Выделяет NAL-юниты (со стартовыми кодами 00 00 00 01) из потока Annex-B."""

    def __init__(self):
        self.buf = bytearray()

    def feed(self, data):
        self.buf += data
        positions = [m.start() for m in re.finditer(b"\x00\x00\x01", self.buf)]
        if len(positions) < 2:
            return []
        starts = [p - 1 if p > 0 and self.buf[p - 1] == 0 else p for p in positions]
        nals = []
        for i in range(len(starts) - 1):
            nal = normalize_nal(bytes(self.buf[starts[i]:starts[i + 1]]))
            if len(nal) >= 5:
                nals.append(nal)
        del self.buf[:starts[-1]]
        return nals


SIZES = [[960, 540, 60], [1280, 720, 60], [1920, 1080, 60], [3840, 2160, 30]]

# Картинка вместо видео фронтальной камеры (--picture)
PICTURE = ""

ENCODERS = {
    "hevc": ["-c:v", "libx265", "-preset", "ultrafast", "-tune", "zerolatency",
             "-x265-params", "aud=1:repeat-headers=1:scenecut=0:log-level=none", "-f", "hevc"],
    "av1": ["-c:v", "libsvtav1", "-preset", "12", "-svtav1-params", "pred-struct=1:rc=2:scd=0", "-f", "ivf"],
    "vp9": ["-c:v", "libvpx-vp9", "-deadline", "realtime", "-cpu-used", "8", "-row-mt", "1",
            "-lag-in-frames", "0", "-f", "ivf"],
}


class IvfParser:
    """Кадры AV1/VP9 из контейнера IVF."""

    def __init__(self):
        self.buf = bytearray()
        self.header = True

    def feed(self, data):
        self.buf += data
        if self.header:
            if len(self.buf) < 32:
                return []
            del self.buf[:32]
            self.header = False
        out = []
        while len(self.buf) >= 12:
            n = struct.unpack("<I", self.buf[:4])[0]
            if len(self.buf) < 12 + n:
                break
            out.append(bytes(self.buf[12:12 + n]))
            del self.buf[:12 + n]
        return out


class HevcParser:
    """Кадры H.265: каждый начинается с AUD. Возвращает (заголовки, данные, ключевой)."""

    def __init__(self):
        self.nals = AnnexBParser()
        self.au = []

    def feed(self, data):
        out = []
        for nal in self.nals.feed(data):
            t = (nal[4] >> 1) & 0x3F
            if t == 35 and self.au:
                cfg = b"".join(n for k, n in self.au if k in (32, 33, 34))
                out.append((cfg, b"".join(n for k, n in self.au if k < 32), any(16 <= k <= 21 for k, _ in self.au)))
                self.au = []
            self.au.append((t, nal))
        return out


class StreamWorker(threading.Thread):
    def __init__(self, conn, camera, width, height, fps, bitrate, ffmpeg, codec="h264"):
        super().__init__(daemon=True)
        self.conn = conn
        self.camera = camera
        self.width = width
        self.height = height
        self.fps = fps
        self.bitrate = bitrate
        self.ffmpeg = ffmpeg
        self.codec = codec
        self.stop_evt = threading.Event()
        self.proc = None

    def stop(self):
        self.stop_evt.set()
        p = self.proc
        if p is not None:
            try:
                p.terminate()
            except Exception:
                pass
        self.join(timeout=3)
        if p is not None:
            try:
                p.kill()
            except Exception:
                pass

    def run(self):
        if self.codec == "h264":
            self.run_h264()
        else:
            self.run_other()

    def source(self):
        size = f"{self.width}:{self.height}"
        if PICTURE and self.camera == "front":
            fit = f"scale={size}:force_original_aspect_ratio=increase,crop={size}"
            still = PICTURE.lower().endswith((".png", ".jpg", ".jpeg"))
            repeat = ["-loop", "1", "-framerate", str(self.fps)] if still else ["-stream_loop", "-1"]
            return [*repeat, "-i", PICTURE, "-vf", fit]
        name = "testsrc2" if self.camera == "front" else "testsrc"
        return ["-f", "lavfi", "-i", f"{name}=size={size.replace(':', 'x')}:rate={self.fps}"]

    def run_other(self):
        cmd = [self.ffmpeg, "-hide_banner", "-loglevel", "error", "-re"] + self.source() + ["-pix_fmt", "yuv420p",
               "-g", str(self.fps), "-b:v", str(self.bitrate)] + ENCODERS[self.codec] + ["-flush_packets", "1", "pipe:1"]
        self.proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        parser = HevcParser() if self.codec == "hevc" else IvfParser()
        n = 0
        while not self.stop_evt.is_set():
            chunk = self.proc.stdout.read1(65536)
            if not chunk:
                break
            for frame in parser.feed(chunk):
                cfg, data, key = frame if self.codec == "hevc" else (b"", frame, n % self.fps == 0)
                if n == 0:
                    if cfg:
                        self.conn.send(MSG_CONFIG, cfg)
                    self.conn.send_status("streaming", self.camera, self.width, self.height, 0)
                    log(f"[{self.camera}] поток {self.codec}: {self.width}x{self.height}@{self.fps}")
                self.conn.send(MSG_VIDEO, bytes([1 if key else 0]) + struct.pack("<q", n * 1_000_000 // self.fps) + data)
                n += 1

    def run_h264(self):
        cmd = [
            self.ffmpeg, "-hide_banner", "-loglevel", "error", "-re", *self.source(),
            "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
            "-profile:v", "baseline", "-pix_fmt", "yuv420p",
            "-g", str(self.fps), "-keyint_min", str(self.fps), "-sc_threshold", "0",
            "-b:v", str(self.bitrate), "-maxrate", str(self.bitrate), "-bufsize", str(self.bitrate),
            "-x264-params", "aud=1:repeat-headers=1", "-f", "h264", "pipe:1",
        ]
        try:
            self.proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        except Exception as e:
            log("ffmpeg не запустился:", e)
            return

        parser = AnnexBParser()
        sps = pps = None
        last_config = None
        streaming_sent = False
        au = []
        frame_idx = 0
        t0 = time.monotonic()

        def flush(au_nals):
            nonlocal last_config, streaming_sent, frame_idx
            if not au_nals:
                return
            has_idr = any(t == 5 for t, _ in au_nals)
            data = b"".join(nal for t, nal in au_nals if t in (1, 5, 6))
            if sps is not None and pps is not None:
                cfg = sps + pps
                if cfg != last_config:
                    last_config = cfg
                    self.conn.send(MSG_CONFIG, cfg)
                    log(f"[{self.camera}] CONFIG ({len(cfg)} байт)")
            if not data:
                return
            if has_idr and not streaming_sent:
                streaming_sent = True
                self.conn.send_status("streaming", self.camera, self.width, self.height, 0)
                log(f"[{self.camera}] поток пошёл: {self.width}x{self.height}@{self.fps}")
            # время съёмки, как у настоящего телефона: в медленной сети кадры от него отстают
            pts = frame_idx * 1_000_000 // self.fps
            payload = bytes([1 if has_idr else 0]) + struct.pack("<q", pts) + data
            self.conn.send(MSG_VIDEO, payload)
            frame_idx += 1

        try:
            while not self.stop_evt.is_set():
                chunk = self.proc.stdout.read(32768)
                if not chunk:
                    break
                for nal in parser.feed(chunk):
                    t = nal_type(nal)
                    if t == 9:  # AUD — начало нового access unit
                        if au:
                            flush(au)
                        au = [(t, nal)]
                    else:
                        if t == 7:
                            sps = nal
                        elif t == 8:
                            pps = nal
                        au.append((t, nal))
            if au:
                flush(au)
        except Exception as e:
            if not self.stop_evt.is_set():
                log("ошибка потока:", e)
        finally:
            if self.proc is not None:
                try:
                    self.proc.wait(timeout=1)
                except Exception:
                    pass


class AudioWorker(threading.Thread):
    """Тон 440 Гц: AUDIO_CONFIG и кадры AAC-LC (48 кГц, моно) в темпе реального времени."""

    def __init__(self, conn, ffmpeg):
        super().__init__(daemon=True)
        self.conn = conn
        self.ffmpeg = ffmpeg
        self.stop_evt = threading.Event()

    def frames(self):
        cmd = [self.ffmpeg, "-hide_banner", "-loglevel", "error", "-f", "lavfi",
               "-i", "sine=frequency=440:sample_rate=48000:duration=10,volume=4", "-ac", "1",
               "-c:a", "aac", "-b:a", "64k", "-f", "adts", "pipe:1"]
        data = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=30).stdout
        out, i = [], 0
        while i + 7 <= len(data):
            header = 7 if data[i + 1] & 1 else 9
            size = ((data[i + 3] & 3) << 11) | (data[i + 4] << 3) | (data[i + 5] >> 5)
            out.append(data[i + header:i + size])
            i += size
        return out

    def run(self):
        frames = self.frames()
        asc = b"\x11\x88"
        self.conn.send(MSG_AUDIO_CONFIG, struct.pack("<BBIH", 1, 1, 48000, len(asc)) + asc)
        start = time.monotonic()
        n = 0
        while not self.stop_evt.is_set() and not self.conn.closed:
            pts = n * 1024 * 1_000_000 // 48000
            self.conn.send(MSG_AUDIO, b"\0" + struct.pack("<q", pts) + frames[n % len(frames)])
            n += 1
            self.stop_evt.wait(max(0.0, start + n * 1024 / 48000 - time.monotonic()))


class SimConnection:
    def __init__(self, sock, args):
        self.sock = sock
        self.args = args
        self.send_lock = threading.Lock()
        self.reader = FrameReader(sock)
        self.worker = None
        self.camera = "front"
        self.width = args.width
        self.height = args.height
        self.fps = args.fps
        self.bitrate = args.bitrate
        self.codec = "h264"
        self.closed = False
        self.paused = False
        self.streaming = False
        self.audio = None
        self.audio_source = "mic"
        # Шифрование потока (AES-256-GCM после парольного рукопожатия)
        self.encrypted = False
        self.send_cipher = None
        self.recv_cipher = None
        self.send_seq = 0
        self.recv_seq = 0
        # Эмуляция возможностей камеры (зум, фонарик, фокус/экспозиция)
        self.zoom_cur = 1.0
        self.zoom_min = 0.5
        self.zoom_max = 8.0
        self.torch = False
        self.exposure = 0.0
        self.exposure_min = -2.0
        self.exposure_max = 2.0
        self.exposure_step = 0.1
        # поля STATUS версии 2.0, которые меняются командами
        self.look = {"whiteBalance": "auto", "exposureLock": False, "focusLock": False, "stabilization": False}
        strength = ["off", "fast", "high"]
        self.look.update({
            "manualExposure": {"enabled": False, "iso": 400, "isoMin": 50, "isoMax": 6400,
                               "shutter": 20000, "shutterMin": 100, "shutterMax": 33333},
            "manualFocus": {"enabled": False, "distance": 0.0, "max": 10.0},
            "flicker": {"value": "auto", "available": ["auto", "50hz", "60hz", "off"]},
            "noiseReduction": {"value": "fast", "available": strength},
            "sharpness": {"value": "fast", "available": strength},
            "effect": {"value": "off", "available": ["off", "mono", "sepia", "negative"]},
        })

    def send(self, t, payload):
        with self.send_lock:
            if self.closed:
                return
            data_payload = payload
            if self.encrypted:
                if self.send_cipher is None:
                    return
                nonce = b"\x00\x00\x00\x00" + struct.pack(">Q", self.send_seq)
                data_payload = self.send_cipher.encrypt(nonce, payload, bytes([t]))
                self.send_seq += 1
            data = pack_frame(t, data_payload)
            try:
                self.sock.sendall(data)
            except OSError:
                self.closed = True
            if self.args.limit_kbit:
                time.sleep(len(data) * 8 / 1000 / self.args.limit_kbit)

    def send_error(self, message):
        self.send(MSG_ERROR, json.dumps({"error": message}, ensure_ascii=False).encode("utf-8"))

    def read_protocol_frame(self):
        """Читает кадр и расшифровывает payload, если шифрование включено."""
        fr = self.reader.read_frame()
        if fr is None:
            return None
        t, payload = fr
        if self.encrypted:
            if self.recv_cipher is None:
                return None
            try:
                nonce = b"\x00\x00\x00\x00" + struct.pack(">Q", self.recv_seq)
                payload = self.recv_cipher.decrypt(nonce, payload, bytes([t]))
                self.recv_seq += 1
            except Exception:
                self.closed = True
                return None
        return t, payload

    def handle_auth_init(self, payload, password):
        """Парольное рукопожатие как в Android StreamServer.kt; возвращает расшифрованный HELLO или None."""
        if AESGCM is None:
            self.send_error("На телефоне (симуляторе) нет AES-GCM")
            return None
        if not password:
            self.send_error("На телефоне не задан пароль доступа — задайте пароль в приложении WiFiCam")
            return None
        try:
            obj = json.loads(payload.decode("utf-8"))
            iterations = int(obj.get("iter", 0))
            if iterations < 10000 or iterations > 1_000_000:
                raise ValueError("iter")
            salt = base64.b64decode(obj.get("salt", ""))
            client_nonce = base64.b64decode(obj.get("nonce", ""))
            if len(salt) < 8 or len(client_nonce) < 8:
                raise ValueError("nonce")
        except Exception:
            self.send_error("Некорректные параметры шифрования")
            return None

        master = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), salt, iterations, 32)
        server_nonce = os.urandom(16)
        server_proof = hmac.new(master, b"server" + salt + client_nonce + server_nonce, hashlib.sha256).digest()
        self.send(MSG_AUTH_CHALLENGE, json.dumps({
            "nonce": base64.b64encode(server_nonce).decode("ascii"),
            "proof": base64.b64encode(server_proof).decode("ascii"),
        }).encode("utf-8"))

        fin = self.reader.read_frame()  # AUTH_FINISH ещё plaintext
        if fin is None or fin[0] != MSG_AUTH_FINISH:
            self.send_error("Ожидался ответ аутентификации")
            return None
        try:
            fin_obj = json.loads(fin[1].decode("utf-8"))
            client_proof = base64.b64decode(fin_obj.get("proof", ""))
        except Exception:
            client_proof = b""
        expected = hmac.new(master, b"client" + salt + client_nonce + server_nonce, hashlib.sha256).digest()
        if not hmac.compare_digest(expected, client_proof):
            time.sleep(0.3)
            self.send_error("Неверный пароль для подключения")
            return None

        k_c2s = hmac.new(master, b"client-to-server", hashlib.sha256).digest()
        k_s2c = hmac.new(master, b"server-to-client", hashlib.sha256).digest()
        self.recv_cipher = AESGCM(k_c2s)
        self.send_cipher = AESGCM(k_s2c)
        self.recv_seq = 0
        self.send_seq = 0
        self.encrypted = True
        log("шифрование включено: AES-256-GCM")
        return self.read_protocol_frame()  # HELLO уже зашифрован

    def send_status(self, state, camera, w, h, rotation, error=None):
        self.streaming = streaming = state == "streaming"
        a = self.args
        recovered = a.recover_sec and time.monotonic() - a.start >= a.recover_sec
        obj = {
            "paused": self.paused, "battery": 80 if recovered else a.battery, "charging": a.charging,
            "batteryTemp": 30.0 if recovered else a.temp, "thermal": "none" if recovered else a.thermal,
            "audioActive": self.audio is not None, "audioSource": self.audio_source, "audioSupported": not a.no_audio,
            "bitrate": self.bitrate, "sizes": SIZES,
            "codec": self.codec, "codecs": self.args.codecs,
            "state": state, "camera": camera, "width": w, "height": h, "rotation": rotation,
            "zoom": round(self.zoom_cur, 2), "zoomMin": self.zoom_min, "zoomMax": self.zoom_max,
            "torchAvailable": bool(streaming and camera == "back"),
            "torch": bool(streaming and camera == "back" and self.torch),
            "focusSupported": streaming,
            "exposure": round(self.exposure, 3) if streaming else 0.0,
            "exposureMin": self.exposure_min if streaming else 0.0,
            "exposureMax": self.exposure_max if streaming else 0.0,
            "exposureStep": self.exposure_step if streaming else 0.0,
        }
        if not a.v14 and not a.outdated:
            obj["appLevel"] = 1
        if streaming and not a.v14:
            obj.update(self.look, whiteBalances=["auto", "incandescent", "fluorescent", "daylight", "cloudy"])
        if error:
            obj["error"] = error
        if a.v14:
            for name in ("codec", "codecs", "bitrate", "sizes"):
                del obj[name]
        self.send(MSG_STATUS, json.dumps(obj, ensure_ascii=False).encode("utf-8"))

    def send_streaming(self):
        self.send_status("streaming", self.camera, self.width, self.height, 0)

    def telemetry(self):
        while not self.closed:
            time.sleep(2)
            if self.paused:
                self.send_status("paused", self.camera, 0, 0, 0)
            elif self.streaming:
                self.send_streaming()

    def set_audio(self, enabled):
        if self.audio is not None:
            self.audio.stop_evt.set()
            self.audio = None
        if enabled and not self.paused and not self.args.no_audio:
            self.audio = AudioWorker(self, self.args.ffmpeg)
            self.audio.start()

    def stop_worker(self):
        w = self.worker
        self.worker = None
        if w is not None:
            w.stop()

    def start_worker(self):
        self.stop_worker()
        w = StreamWorker(self, self.camera, self.width, self.height, self.fps, self.bitrate, self.args.ffmpeg,
                         self.codec)
        self.worker = w
        w.start()

    def handle(self):
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            password = (getattr(self.args, "password", "") or "").strip()
            fr = self.reader.read_frame()  # первый кадр всегда plaintext: HELLO или AUTH_INIT
            if fr is None:
                return
            if fr[0] == MSG_AUTH_INIT:
                fr = self.handle_auth_init(fr[1], password)
                if fr is None:
                    return
            elif fr[0] == MSG_HELLO:
                if password:
                    self.send_error("Требуется пароль для подключения")
                    return
            else:
                log("ожидался HELLO или AUTH_INIT")
                return
            if fr[0] != MSG_HELLO:
                log("ожидался HELLO")
                return
            try:
                hello = {str(k).lower(): v for k, v in json.loads(fr[1].decode("utf-8")).items()}
            except Exception:
                return

            self.camera = "back" if hello.get("camera") == "back" else "front"
            size = [int(hello.get("width", 1920)), int(hello.get("height", 1080))]
            if size not in [m[:2] for m in SIZES]:
                size = [1280, 720] if size[0] == 1280 else [1920, 1080]
            self.width, self.height = size
            self.fps = max(15, min(60, int(hello.get("fps", 30))))
            self.bitrate = int(hello.get("bitrate", 6_000_000))
            wanted = hello.get("codec", "h264")
            self.codec = wanted if wanted in self.args.codecs else "h264"
            log(f"HELLO: камера={self.camera}, {self.width}x{self.height}@{self.fps}, {self.bitrate // 1000} кбит/с (raw: {fr[1].decode('utf-8', 'replace')})")

            self.send_status("starting", self.camera, 0, 0, 0)
            self.start_worker()
            threading.Thread(target=self.telemetry, daemon=True).start()
            audio_wanted = False

            while not self.closed:
                fr = self.read_protocol_frame()
                if fr is None:
                    break
                t, payload = fr
                if t == MSG_CONTROL:
                    try:
                        cmd = json.loads(payload.decode("utf-8"))
                    except Exception:
                        continue
                    name = cmd.get("cmd")
                    if name == "set_camera":
                        cam = "back" if cmd.get("camera") == "back" else "front"
                        if cam != self.camera:
                            self.camera = cam
                            self.zoom_cur = 1.0
                            self.torch = False
                            self.exposure = 0.0
                            log(f"команда: переключить камеру -> {cam}")
                            self.send_status("starting", cam, 0, 0, 0)
                            self.start_worker()
                    elif name == "set_zoom":
                        try:
                            z = float(cmd.get("zoom", self.zoom_cur))
                        except Exception:
                            continue
                        self.zoom_cur = max(self.zoom_min, min(self.zoom_max, z))
                        log(f"команда: зум -> {self.zoom_cur:.2f}x")
                        self.send_streaming()
                    elif name == "set_bitrate":
                        self.bitrate = max(500_000, min(50_000_000, int(cmd.get("bitrate", self.bitrate))))
                        log(f"команда: битрейт -> {self.bitrate / 1e6:.1f} Мбит/с")
                        self.start_worker()
                    elif name == "set_paused":
                        self.paused = bool(cmd.get("paused"))
                        log(f"команда: пауза -> {self.paused}")
                        self.set_audio(audio_wanted)
                        if self.paused:
                            self.stop_worker()
                            self.send_status("paused", self.camera, 0, 0, 0)
                        else:
                            self.start_worker()
                    elif name == "set_audio":
                        audio_wanted = bool(cmd.get("enabled"))
                        self.audio_source = cmd.get("source", "mic")
                        log(f"команда: звук -> {audio_wanted} ({self.audio_source})")
                        self.set_audio(audio_wanted)
                    elif name == "set_torch":
                        if self.camera == "back":
                            self.torch = bool(cmd.get("enabled", False))
                            log(f"команда: фонарик -> {'вкл' if self.torch else 'выкл'}")
                            self.send_streaming()
                    elif name == "focus_at":
                        log(f"команда: фокус в точку ({cmd.get('x')}, {cmd.get('y')})")
                        self.send_streaming()
                    elif name == "reset_focus":
                        log("команда: сброс фокуса")
                        self.send_streaming()
                    elif name == "set_exposure":
                        try:
                            ev = float(cmd.get("ev", 0.0))
                        except Exception:
                            continue
                        ev = max(self.exposure_min, min(self.exposure_max, ev))
                        self.exposure = round(round(ev / self.exposure_step) * self.exposure_step, 3)
                        log(f"команда: экспозиция -> {self.exposure:+.1f} EV")
                        self.send_streaming()
                    elif name in LOOK_COMMANDS:
                        field, value = LOOK_COMMANDS[name]
                        self.look[field] = cmd.get(value)
                        log(f"команда: {field} -> {self.look[field]}")
                        self.send_streaming()
                    elif name in MODE_COMMANDS:
                        field = MODE_COMMANDS[name]
                        self.look[field]["value"] = cmd.get("mode")
                        log(f"команда: {field} -> {cmd.get('mode')}")
                        self.send_streaming()
                    elif name in ("set_manual_exposure", "set_manual_focus"):
                        field = "manualExposure" if name == "set_manual_exposure" else "manualFocus"
                        self.look[field].update({k: v for k, v in cmd.items() if k != "cmd"})
                        log(f"команда: {field} -> {self.look[field]}")
                        self.send_streaming()
        except OSError:
            pass
        finally:
            self.closed = True
            self.set_audio(False)
            self.stop_worker()
            try:
                self.sock.close()
            except OSError:
                pass
            log("соединение закрыто")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--name", default="SimPhone (тест)")
    ap.add_argument("--id", default="sim-phone")
    ap.add_argument("--width", type=int, default=1920)
    ap.add_argument("--height", type=int, default=1080)
    ap.add_argument("--fps", type=int, default=30)
    ap.add_argument("--bitrate", type=int, default=6_000_000)
    ap.add_argument("--codecs", type=lambda s: s.split(","), default=["h264"] + list(ENCODERS),
                    help="кодеки «телефона» через запятую")
    ap.add_argument("--host", default="0.0.0.0", help="адрес, например 127.0.0.2 для второго симулятора")
    ap.add_argument("--battery", type=int, default=77)
    ap.add_argument("--charging", action="store_true")
    ap.add_argument("--temp", type=float, default=31.5)
    ap.add_argument("--thermal", default="none")
    ap.add_argument("--recover-sec", type=float, default=0, help="когда заряд и температура придут в норму")
    ap.add_argument("--password", default="", help="пароль доступа: телефон требует шифрование AES-256-GCM (как в Android-приложении)")
    ap.add_argument("--no-audio", action="store_true", help="на телефоне нет разрешения на микрофон")
    ap.add_argument("--limit-kbit", type=int, default=0, help="пропускная способность «Wi-Fi»")
    ap.add_argument("--outdated", action="store_true", help="приложение без appLevel: ПК предложит его обновить")
    ap.add_argument("--picture", default="", help="картинка или видео вместо видео фронтальной камеры (например, портрет)")
    ap.add_argument("--v14", action="store_true", help="вести себя как версия 1.4")
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    default_ffmpeg = os.path.join(root, "third_party", "ffmpeg", "bin", "ffmpeg.exe")
    ap.add_argument("--ffmpeg", default=default_ffmpeg if os.path.exists(default_ffmpeg) else "ffmpeg")
    args = ap.parse_args()
    global PICTURE
    PICTURE = args.picture
    args.start = time.monotonic()

    udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    udp.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    udp.bind((args.host, DISCOVERY_PORT))

    def discovery():
        while True:
            try:
                data, addr = udp.recvfrom(2048)
            except OSError:
                break
            if data.strip(b"\x00") == DISCOVER_REQUEST:
                offer = {"proto": 1, "type": "offer", "id": args.id, "name": args.name, "port": VIDEO_PORT}
                try:
                    udp.sendto(json.dumps(offer, ensure_ascii=False).encode("utf-8"), addr)
                except OSError:
                    pass

    threading.Thread(target=discovery, daemon=True).start()

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind((args.host, VIDEO_PORT))
    srv.listen(4)
    log(f'Симулятор телефона "{args.name}" запущен. UDP {DISCOVERY_PORT}, TCP {VIDEO_PORT}. Ctrl+C — выход.')
    try:
        while True:
            client, addr = srv.accept()
            log(f"подключение от {addr[0]}:{addr[1]}")
            conn = SimConnection(client, args)
            threading.Thread(target=conn.handle, daemon=True).start()
    except KeyboardInterrupt:
        pass
    finally:
        srv.close()
        udp.close()


if __name__ == "__main__":
    main()
