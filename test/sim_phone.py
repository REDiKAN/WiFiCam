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

Использование:  python sim_phone.py [--name "SimPhone (тест)"] [--id sim-phone]
"""
import argparse
import json
import os
import re
import socket
import struct
import subprocess
import sys
import threading
import time

DISCOVERY_PORT = 45890
VIDEO_PORT = 45891
DISCOVER_REQUEST = b"WIFICAM_DISCOVER_V1"
MSG_HELLO, MSG_CONTROL, MSG_STATUS, MSG_VIDEO, MSG_CONFIG, MSG_ERROR = 0x01, 0x02, 0x03, 0x10, 0x11, 0x7F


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

ENCODERS = {
    "h265": ["-c:v", "libx265", "-preset", "ultrafast", "-tune", "zerolatency",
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

    def run_other(self):
        source = "testsrc2" if self.camera == "front" else "testsrc"
        cmd = [self.ffmpeg, "-hide_banner", "-loglevel", "error", "-re", "-f", "lavfi",
               "-i", f"{source}=size={self.width}x{self.height}:rate={self.fps}", "-pix_fmt", "yuv420p",
               "-g", str(self.fps), "-b:v", str(self.bitrate)] + ENCODERS[self.codec] + ["-flush_packets", "1", "pipe:1"]
        self.proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        parser = HevcParser() if self.codec == "h265" else IvfParser()
        n = 0
        while not self.stop_evt.is_set():
            chunk = self.proc.stdout.read1(65536)
            if not chunk:
                break
            for frame in parser.feed(chunk):
                cfg, data, key = frame if self.codec == "h265" else (b"", frame, n % self.fps == 0)
                if n == 0:
                    if cfg:
                        self.conn.send(MSG_CONFIG, cfg)
                    self.conn.send_status("streaming", self.camera, self.width, self.height, 0)
                    log(f"[{self.camera}] поток {self.codec}: {self.width}x{self.height}@{self.fps}")
                self.conn.send(MSG_VIDEO, bytes([1 if key else 0]) + struct.pack("<q", n * 1_000_000 // self.fps) + data)
                n += 1

    def run_h264(self):
        source = "testsrc2" if self.camera == "front" else "testsrc"
        cmd = [
            self.ffmpeg, "-hide_banner", "-loglevel", "error", "-re",
            "-f", "lavfi", "-i", f"{source}=size={self.width}x{self.height}:rate={self.fps}",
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
        # Эмуляция возможностей камеры (зум, фонарик, фокус/экспозиция)
        self.zoom_cur = 1.0
        self.zoom_min = 0.5
        self.zoom_max = 8.0
        self.torch = False
        self.exposure = 0.0
        self.exposure_min = -2.0
        self.exposure_max = 2.0
        self.exposure_step = 0.1

    def send(self, t, payload):
        data = pack_frame(t, payload)
        with self.send_lock:
            if self.closed:
                return
            try:
                self.sock.sendall(data)
            except OSError:
                self.closed = True

    def send_status(self, state, camera, w, h, rotation, error=None):
        streaming = state == "streaming"
        obj = {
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
        if error:
            obj["error"] = error
        self.send(MSG_STATUS, json.dumps(obj, ensure_ascii=False).encode("utf-8"))

    def send_streaming(self):
        self.send_status("streaming", self.camera, self.width, self.height, 0)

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
            fr = self.reader.read_frame()
            if fr is None or fr[0] != MSG_HELLO:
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

            while not self.closed:
                fr = self.reader.read_frame()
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
                        self.bitrate = max(1_000_000, min(50_000_000, int(cmd.get("bitrate", self.bitrate))))
                        log(f"команда: битрейт -> {self.bitrate / 1e6:.1f} Мбит/с")
                        self.start_worker()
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
        except OSError:
            pass
        finally:
            self.closed = True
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
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    default_ffmpeg = os.path.join(root, "third_party", "ffmpeg", "bin", "ffmpeg.exe")
    ap.add_argument("--ffmpeg", default=default_ffmpeg if os.path.exists(default_ffmpeg) else "ffmpeg")
    args = ap.parse_args()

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
