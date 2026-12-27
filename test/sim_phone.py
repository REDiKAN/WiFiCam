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
        w = StreamWorker(self, self.camera, self.width, self.height, self.fps, self.bitrate,
                         self.args.ffmpeg, self.codec, getattr(self.args, "actual_fps", 0))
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
            self.width = 1280 if int(hello.get("width", 1920)) == 1280 else 1920
            self.height = 720 if self.width == 1280 else 1080
            self.fps = max(15, min(60, int(hello.get("fps", 30))))
            self.bitrate = int(hello.get("bitrate", 6_000_000))
            self.codec = "hevc" if hello.get("codec") == "hevc" else "h264"
            log(f"HELLO: камера={self.camera}, {self.width}x{self.height}@{self.fps}, {self.bitrate // 1000} кбит/с, кодек={self.codec}")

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
    ap.add_argument("--actual-fps", type=int, default=0, help="тест: реально генерировать N к/с (эмуляция просадки Wi-Fi)")
    ap.add_argument("--bitrate", type=int, default=6_000_000)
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
