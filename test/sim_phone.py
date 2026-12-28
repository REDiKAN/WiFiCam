#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Виртуальный телефон для проверки WiFiCam без реального Android-устройства.

  - Отвечает на UDP-поиск ПК (порт 45890, WIFICAM_DISCOVER_V1).
  - Принимает TCP-подключение (порт 45891), читает HELLO и команды.
  - Генерирует H.264 (ffmpeg libx264) и шлёт CONFIG/STATUS/VIDEO по протоколу WiFiCam.
  - Камера "front" -> testsrc2 (движущаяся картинка), "back" -> testsrc (другая картинка).
  - По команде set_camera перезапускает поток с другой камеры.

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


def nal_type(nal, hevc=False):
    hdr = nal[4] if nal.startswith(b"\x00\x00\x00\x01") else nal[3]
    return ((hdr >> 1) & 0x3F) if hevc else (hdr & 0x1F)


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


class StreamWorker(threading.Thread):
    def __init__(self, conn, camera, width, height, fps, bitrate, ffmpeg, codec="h264", actual_fps=0):
        super().__init__(daemon=True)
        self.conn = conn
        self.camera = camera
        self.width = width
        self.height = height
        self.fps = fps
        self.actual_fps = actual_fps if actual_fps and actual_fps > 0 else fps  # тест: реальная частота кадров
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
        source = "testsrc2" if self.camera == "front" else "testsrc"
        hevc = self.codec == "hevc"
        keyint = max(1, self.actual_fps)
        if hevc:
            # H.265 (HEVC): AUD = 35, VPS/SPS/PPS = 32/33/34, ключевые кадры (IRAP) = 16..21
            cmd = [
                self.ffmpeg, "-hide_banner", "-loglevel", "error", "-re",
                "-f", "lavfi", "-i", f"{source}=size={self.width}x{self.height}:rate={self.actual_fps}",
                "-c:v", "libx265", "-preset", "ultrafast", "-tune", "zerolatency", "-pix_fmt", "yuv420p",
                "-b:v", str(self.bitrate), "-maxrate", str(self.bitrate), "-bufsize", str(self.bitrate),
                "-x265-params",
                f"aud=1:repeat-headers=1:keyint={keyint}:min-keyint={keyint}:scenecut=0:bframes=0:log-level=error",
                "-f", "hevc", "pipe:1",
            ]
            aud_type, cfg_types, key_types = 35, (32, 33, 34), (16, 17, 18, 19, 20, 21)
        else:
            cmd = [
                self.ffmpeg, "-hide_banner", "-loglevel", "error", "-re",
                "-f", "lavfi", "-i", f"{source}=size={self.width}x{self.height}:rate={self.actual_fps}",
                "-c:v", "libx264", "-preset", "ultrafast", "-tune", "zerolatency",
                "-profile:v", "baseline", "-pix_fmt", "yuv420p",
                "-g", str(keyint), "-keyint_min", str(keyint), "-sc_threshold", "0",
                "-b:v", str(self.bitrate), "-maxrate", str(self.bitrate), "-bufsize", str(self.bitrate),
                "-x264-params", "aud=1:repeat-headers=1", "-f", "h264", "pipe:1",
            ]
            aud_type, cfg_types, key_types = 9, (7, 8), (5,)
        try:
            self.proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        except Exception as e:
            log("ffmpeg не запустился:", e)
            return

        parser = AnnexBParser()
        cfg_parts = {}
        last_config = None
        streaming_sent = False
        au = []
        frame_idx = 0
        t0 = time.monotonic()

        def flush(au_nals):
            nonlocal last_config, streaming_sent, frame_idx
            if not au_nals:
                return
            has_idr = any(t in key_types for t, _ in au_nals)
            data = b"".join(nal for t, nal in au_nals if t not in set(cfg_types) and t != aud_type)
            if all(k in cfg_parts for k in cfg_types):
                cfg = b"".join(cfg_parts[k] for k in cfg_types)
                if cfg != last_config:
                    last_config = cfg
                    self.conn.send(MSG_CONFIG, cfg)
                    log(f"[{self.camera}] CONFIG ({len(cfg)} байт, {self.codec})")
            if not data:
                return
            if has_idr and not streaming_sent:
                streaming_sent = True
                self.conn.mark_streaming()
                self.conn.send_status("streaming", self.camera, self.width, self.height, 0)
                log(f"[{self.camera}] поток пошёл: {self.width}x{self.height}@{self.fps} ({self.codec})")
            pts = int((time.monotonic() - t0) * 1_000_000)
            payload = bytes([1 if has_idr else 0]) + struct.pack("<q", pts) + data
            self.conn.send(MSG_VIDEO, payload)
            frame_idx += 1

        try:
            while not self.stop_evt.is_set():
                chunk = self.proc.stdout.read(32768)
                if not chunk:
                    break
                for nal in parser.feed(chunk):
                    t = nal_type(nal, hevc)
                    if t == aud_type:  # AUD — начало нового access unit
                        if au:
                            flush(au)
                        au = [(t, nal)]
                    else:
                        if t in cfg_types:
                            cfg_parts[t] = nal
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
    """Шлёт AAC-LC (48 кГц, моно) тон 440 Гц: AUDIO_CONFIG (0x13) и AUDIO (0x12) с темпом реального времени."""

    def __init__(self, conn, ffmpeg, freq):
        super().__init__(daemon=True)
        self.conn = conn
        self.ffmpeg = ffmpeg
        self.freq = freq
        self.stop_evt = threading.Event()
        self.frames = []
        self.asc = b"\x11\x88"  # AAC-LC, 48000 Гц, моно (по умолчанию)
        self.ready = threading.Event()
        self.started_ok = False

    def _prepare(self):
        # Генерируем 20 секунд тона в ADTS и разбираем на сырые AAC-кадры (без ADTS-заголовков).
        cmd = [
            self.ffmpeg, "-hide_banner", "-loglevel", "error",
            "-f", "lavfi", "-i", f"sine=frequency={self.freq}:sample_rate=48000:duration=20",
            "-ac", "1", "-c:a", "aac", "-b:a", "64k", "-f", "adts", "pipe:1",
        ]
        try:
            proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=30)
        except Exception as e:
            log("audio ffmpeg не запустился:", e)
            return False
        data = proc.stdout or b""
        frames = []
        i = 0
        asc = None
        while i + 7 <= len(data):
            if data[i] != 0xFF or (data[i + 1] & 0xF0) != 0xF0:
                i += 1
                continue
            protection_absent = data[i + 1] & 1
            hdr_len = 7 if protection_absent else 9
            frame_len = ((data[i + 3] & 3) << 11) | (data[i + 4] << 3) | ((data[i + 5] >> 5) & 7)
            if frame_len < hdr_len or i + frame_len > len(data):
                break
            if asc is None:
                profile = (data[i + 2] >> 6) & 3
                freq_idx = (data[i + 2] >> 2) & 0xF
                chan_cfg = ((data[i + 2] & 1) << 2) | ((data[i + 3] >> 6) & 3)
                obj = profile + 1
                val = (obj << 11) | (freq_idx << 7) | (chan_cfg << 3)
                asc = struct.pack(">H", val)
            frames.append(data[i + hdr_len:i + frame_len])
            i += frame_len
        if not frames:
            log("audio: не удалось получить AAC-кадры")
            return False
        self.frames = frames
        self.asc = asc or b"\x11\x88"
        return True

    def stop(self):
        self.stop_evt.set()
        if self.is_alive():
            self.join(timeout=1.5)

    def run(self):
        if not self._prepare():
            return
        # AUDIO_CONFIG: [u8 codec=1][u8 channels=1][u32 sampleRate][u16 extraLen][extradata]
        cfg = struct.pack("<BBIH", 1, 1, 48000, len(self.asc)) + self.asc
        self.conn.send(MSG_AUDIO_CONFIG, cfg)
        self.started_ok = True
        samples_per_frame = 1024
        t0 = time.monotonic()
        next_t = t0
        idx = 0
        total = len(self.frames)
        while not self.stop_evt.is_set() and not self.conn.closed:
            frame = self.frames[idx % total]
            pts_us = idx * samples_per_frame * 1_000_000 // 48000
            self.conn.send(MSG_AUDIO, bytes([0]) + struct.pack("<q", pts_us) + frame)
            idx += 1
            next_t += samples_per_frame / 48000.0
            delay = next_t - time.monotonic()
            if delay > 0:
                if self.stop_evt.wait(delay):
                    break
            elif delay < -0.5:
                next_t = time.monotonic()
        log("audio: отправка остановлена")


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
        self.closed = False
        self.codec = "h264"
        self.streaming = False
        self.paused = False
        self.t0 = getattr(args, "start_time", None) or time.monotonic()
        # Звук
        self.audio_worker = None
        self.audio_requested = False
        self.audio_source = "mic"
        # Шифрование потока (AES-256-GCM после парольного рукопожатия)
        self.encrypted = False
        self.send_cipher = None
        self.recv_cipher = None
        self.send_seq = 0
        self.recv_seq = 0
        # Питание/температура (для проверки «Экономии батареи»)
        self.battery = args.battery
        self.charging = args.charging
        self.temp = args.temp
        self.thermal = args.thermal
        # Эмуляция возможностей камеры (зум, фонарик, фокус/экспозиция)
        self.zoom_cur = 1.0
        self.zoom_min = 0.5
        self.zoom_max = 8.0
        self.torch = False
        self.exposure = 0.0
        self.exposure_min = -2.0
        self.exposure_max = 2.0
        self.exposure_step = 0.1

    def mark_streaming(self):
        self.streaming = True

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
        streaming = state == "streaming"
        elapsed = time.monotonic() - self.t0
        batt = int(self.battery)
        if getattr(self.args, "battery_recover_sec", 0) and elapsed >= self.args.battery_recover_sec:
            batt = max(batt, 80)
        temp = float(self.temp)
        if getattr(self.args, "temp_recover_sec", 0) and elapsed >= self.args.temp_recover_sec:
            temp = min(temp, 30.0)
        thermal = self.thermal
        if getattr(self.args, "thermal_recover_sec", 0) and elapsed >= self.args.thermal_recover_sec:
            thermal = "none"
        actual_source = "mic_system" if (self.audio_source == "mic_system" and not self.args.no_system_audio) else "mic"
        audio_running = bool(self.audio_worker is not None and self.audio_worker.started_ok and not self.paused)
        obj = {
            "state": state, "camera": camera, "width": w, "height": h, "rotation": rotation,
            "zoom": round(self.zoom_cur, 2), "zoomMin": self.zoom_min, "zoomMax": self.zoom_max,
            "torchAvailable": bool(streaming and camera == "back"),
            "torch": bool(streaming and camera == "back" and self.torch),
            "focusSupported": streaming,
            "exposure": round(self.exposure, 3) if streaming else 0.0,
            "exposureMin": self.exposure_min if streaming else 0.0,
            "exposureMax": self.exposure_max if streaming else 0.0,
            "exposureStep": self.exposure_step if streaming else 0.0,
            "paused": bool(self.paused),
            "battery": batt,
            "charging": bool(self.charging),
            "batteryTemp": round(temp, 1),
            "thermal": thermal,
            "audioActive": audio_running,
            "audioSource": actual_source,
            "audioSupported": not getattr(self.args, "no_audio", False),
        }
        if getattr(self.args, "no_audio", False):
            obj["audioNote"] = "звук отключён в симуляторе"
        if error:
            obj["error"] = error
        self.send(MSG_STATUS, json.dumps(obj, ensure_ascii=False).encode("utf-8"))

    def send_streaming(self):
        self.send_status("streaming", self.camera, self.width, self.height, 0)

    def send_current_status(self):
        if self.paused:
            self.send_status("paused", self.camera, 0, 0, 0)
        elif self.streaming:
            self.send_streaming()

    def periodic_loop(self):
        while not self.closed:
            time.sleep(1.0)
            if self.closed:
                break
            try:
                if self.paused or self.streaming:
                    self.send_current_status()
            except Exception:
                break

    def stop_worker(self):
        self.streaming = False
        w = self.worker
        self.worker = None
        if w is not None:
            w.stop()

    def start_worker(self):
        self.stop_worker()
        w = StreamWorker(self, self.camera, self.width, self.height, self.fps, self.bitrate,
                         self.args.ffmpeg, self.codec, getattr(self.args, "actual_fps", 0))
        self.worker = w
        w.start()

    def stop_audio(self):
        w = self.audio_worker
        self.audio_worker = None
        if w is not None:
            w.stop()

    def start_audio(self):
        self.stop_audio()
        if getattr(self.args, "no_audio", False):
            return
        w = AudioWorker(self, self.args.ffmpeg, self.args.audio_freq)
        self.audio_worker = w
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
            self.width = 1280 if int(hello.get("width", 1920)) == 1280 else 1920
            self.height = 720 if self.width == 1280 else 1080
            self.fps = max(15, min(60, int(hello.get("fps", 30))))
            self.bitrate = int(hello.get("bitrate", 6_000_000))
            self.codec = "hevc" if hello.get("codec") == "hevc" else "h264"
            log(f"HELLO: камера={self.camera}, {self.width}x{self.height}@{self.fps}, {self.bitrate // 1000} кбит/с, кодек={self.codec}")

            self.send_status("starting", self.camera, 0, 0, 0)
            self.start_worker()
            threading.Thread(target=self.periodic_loop, daemon=True).start()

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
                            if self.paused:
                                self.send_status("paused", cam, 0, 0, 0)
                            else:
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
                        b = int(cmd.get("bitrate", 0))
                        if b > 0:
                            self.bitrate = b
                            log(f"команда: битрейт -> {b // 1000} кбит/с")
                            self.send_streaming()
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
                    elif name == "set_paused":
                        new_paused = bool(cmd.get("paused", False))
                        if new_paused != self.paused:
                            self.paused = new_paused
                            if self.paused:
                                log("команда: пауза -> вкл (камера и микрофон остановлены)")
                                self.stop_worker()
                                self.stop_audio()
                                self.send_status("paused", self.camera, 0, 0, 0)
                            else:
                                log("команда: пауза -> выкл (возобновление)")
                                self.send_status("starting", self.camera, 0, 0, 0)
                                self.start_worker()
                                if self.audio_requested:
                                    self.start_audio()
                        else:
                            self.send_current_status()
                    elif name == "set_audio":
                        enabled = bool(cmd.get("enabled", False))
                        src = "mic_system" if cmd.get("source") == "mic_system" else "mic"
                        self.audio_requested = enabled
                        self.audio_source = src
                        log(f"команда: звук -> {'вкл' if enabled else 'выкл'}, источник={src}")
                        if enabled and not self.paused:
                            self.start_audio()
                        else:
                            self.stop_audio()
                        self.send_current_status()
        except OSError:
            pass
        finally:
            self.closed = True
            self.stop_audio()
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
    ap.add_argument("--actual-fps", type=int, default=0, help="тест: реально генерировать N к/с (эмуляция просадки Wi-Fi)")
    ap.add_argument("--bitrate", type=int, default=6_000_000)
    ap.add_argument("--battery", type=int, default=87, help="заряд телефона, %")
    ap.add_argument("--charging", action="store_true", help="телефон на зарядке")
    ap.add_argument("--temp", type=float, default=32.0, help="температура батареи, °C")
    ap.add_argument("--thermal", default="none", help="тепловой статус: none|light|moderate|severe|critical|emergency|shutdown")
    ap.add_argument("--battery-recover-sec", type=int, default=0, help="через N секунд заряд станет 80% (проверка восстановления)")
    ap.add_argument("--temp-recover-sec", type=int, default=0, help="через N секунд температура станет 30 °C")
    ap.add_argument("--thermal-recover-sec", type=int, default=0, help="через N секунд тепловой статус станет none")
    ap.add_argument("--audio-freq", type=int, default=440, help="частота тестового тона звука, Гц")
    ap.add_argument("--password", default="", help="пароль доступа: телефон требует шифрование AES-256-GCM (как в Android-приложении)")
    ap.add_argument("--no-audio", action="store_true", help="не поддерживать звук (audioSupported=false)")
    ap.add_argument("--no-system-audio", action="store_true", help="источник mic_system деградирует до mic")
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    default_ffmpeg = os.path.join(root, "third_party", "ffmpeg", "bin", "ffmpeg.exe")
    ap.add_argument("--ffmpeg", default=default_ffmpeg if os.path.exists(default_ffmpeg) else "ffmpeg")
    args = ap.parse_args()
    args.start_time = time.monotonic()

    udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    udp.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    udp.bind(("0.0.0.0", DISCOVERY_PORT))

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
    srv.bind(("0.0.0.0", VIDEO_PORT))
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
