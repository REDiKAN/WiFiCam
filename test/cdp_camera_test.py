#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Проверка, видит ли Chromium (Edge) виртуальную камеру WiFiCam и может ли с неё захватить кадр.
Запускает Edge с удалённой отладкой (CDP), опрашивает enumerateDevices() и getUserMedia().
"""
import base64
import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import urllib.request
from urllib.parse import urlparse

HERE = os.path.dirname(os.path.abspath(__file__))
BROWSER_CANDIDATES = [
    r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
]
PORT = 9334
URL = "file:///" + os.path.join(HERE, "camera_test", "index.html").replace("\\", "/")


def ws_connect(url):
    u = urlparse(url)
    s = socket.create_connection((u.hostname, u.port), timeout=15)
    key = base64.b64encode(os.urandom(16)).decode()
    path = u.path + (("?" + u.query) if u.query else "")
    req = (
        f"GET {path} HTTP/1.1\r\nHost: {u.hostname}:{u.port}\r\nUpgrade: websocket\r\n"
        f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
    )
    s.sendall(req.encode())
    resp = b""
    while b"\r\n\r\n" not in resp:
        chunk = s.recv(4096)
        if not chunk:
            raise RuntimeError("ws handshake failed")
        resp += chunk
    if b" 101 " not in resp.split(b"\r\n")[0]:
        raise RuntimeError("ws handshake: " + resp[:200].decode("latin1"))
    return s


def _send_raw(s, opcode, payload: bytes):
    header = bytearray([0x80 | opcode])
    n = len(payload)
    if n < 126:
        header.append(0x80 | n)
    elif n < 65536:
        header.append(0x80 | 126)
        header += struct.pack(">H", n)
    else:
        header.append(0x80 | 127)
        header += struct.pack(">Q", n)
    mask = os.urandom(4)
    header += mask
    s.sendall(bytes(header) + bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))


def ws_send(s, text):
    _send_raw(s, 0x1, text.encode("utf-8"))


def ws_recv(s):
    def recvn(n):
        buf = b""
        while len(buf) < n:
            chunk = s.recv(n - len(buf))
            if not chunk:
                raise EOFError("ws closed")
            buf += chunk
        return buf

    while True:
        h = recvn(2)
        op = h[0] & 0x0F
        ln = h[1] & 0x7F
        if ln == 126:
            ln = struct.unpack(">H", recvn(2))[0]
        elif ln == 127:
            ln = struct.unpack(">Q", recvn(8))[0]
        mask = recvn(4) if (h[1] & 0x80) else None
        payload = recvn(ln)
        if mask:
            payload = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        if op == 0x1:
            return payload.decode("utf-8", "replace")
        if op == 0x9:  # ping
            _send_raw(s, 0xA, payload)
        elif op == 0x8:
            raise EOFError("ws close frame")


class Cdp:
    def __init__(self, ws):
        self.ws = ws
        self.mid = 0

    def call(self, method, params=None):
        self.mid += 1
        ws_send(self.ws, json.dumps({"id": self.mid, "method": method, "params": params or {}}))
        while True:
            msg = json.loads(ws_recv(self.ws))
            if msg.get("id") == self.mid:
                return msg

    def eval(self, expr, timeout_note=""):
        r = self.call("Runtime.evaluate", {
            "expression": expr, "awaitPromise": True, "returnByValue": True,
            "userGesture": True,
        })
        res = r.get("result", {})
        if "exceptionDetails" in res:
            return {"jsError": res["exceptionDetails"]}
        return res.get("result", {}).get("value")


ENUM_JS = """
(async () => {
  const devs = await navigator.mediaDevices.enumerateDevices();
  return JSON.stringify(devs.filter(d => d.kind === 'videoinput').map(d => ({label: d.label, id: d.deviceId.slice(0, 12)})));
})()
"""

CAPTURE_JS = """
(async () => {
  const devs = await navigator.mediaDevices.enumerateDevices();
  const cam = devs.find(d => d.kind === 'videoinput' && d.label.includes('WiFiCam'));
  if (!cam) return JSON.stringify({error: 'not found'});
  try {
    const stream = await navigator.mediaDevices.getUserMedia({video: {deviceId: {exact: cam.deviceId}, width: 1920, height: 1080}});
    const track = stream.getVideoTracks()[0];
    const v = document.createElement('video'); v.srcObject = stream; v.muted = true; v.playsInline = true;
    await v.play();
    await new Promise(r => setTimeout(r, 2000));
    const s = track.getSettings();
    const c = document.createElement('canvas'); c.width = 160; c.height = 90;
    const ctx = c.getContext('2d'); ctx.drawImage(v, 0, 0, 160, 90);
    const d = ctx.getImageData(0, 0, 160, 90).data;
    let sum = 0; for (let i = 0; i < d.length; i += 4) sum += d[i] + d[i+1] + d[i+2];
    const avg = sum / (d.length / 4 * 3);
    track.stop();
    return JSON.stringify({ok: true, label: track.label, settings: {width: s.width, height: s.height, frameRate: s.frameRate}, avgBrightness: Math.round(avg)});
  } catch (e) { return JSON.stringify({error: String(e)}); }
})()
"""


def main():
    browser = next((p for p in BROWSER_CANDIDATES if os.path.exists(p)), None)
    if not browser:
        print("ERROR: Edge/Chrome не найден")
        return 1
    profile = tempfile.mkdtemp(prefix="wificam_edge_")
    log_path = os.environ.get("EDGE_CAMERA_LOG", os.path.join(HERE, "edge_camera.log"))
    log_file = open(log_path, "wb")
    proc = subprocess.Popen([
        browser, f"--remote-debugging-port={PORT}", f"--user-data-dir={profile}",
        "--no-first-run", "--no-default-browser-check", "--disable-features=msEdgeFirstRunExperience",
        "--use-fake-ui-for-media-stream", "--window-size=480,320", "--new-window", URL,
        "--enable-logging=stderr", "--v=1", "--vmodule=video_capture*=3,*camera*=2,*dshow*=3",
    ], stdout=subprocess.DEVNULL, stderr=log_file)
    try:
        targets = None
        for _ in range(60):
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{PORT}/json", timeout=2) as r:
                    targets = json.load(r)
                if any("index.html" in t.get("url", "") for t in targets):
                    break
            except Exception:
                pass
            time.sleep(0.5)
        if not targets:
            print("ERROR: Edge CDP not available")
            return 1
        page = next((t for t in targets if t.get("type") == "page" and "index.html" in t.get("url", "")), None)
        if not page:
            page = next((t for t in targets if t.get("type") == "page"), None)
        if not page:
            print("ERROR: no page target:", [t.get("type") + ":" + t.get("url", "") for t in targets])
            return 1

        ws = ws_connect(page["webSocketDebuggerUrl"])
        cdp = Cdp(ws)
        cdp.call("Runtime.enable")
        time.sleep(1.0)

        devices = cdp.eval(ENUM_JS)
        print("DEVICES:", devices)
        capture = cdp.eval(CAPTURE_JS)
        print("CAPTURE:", capture)
        try:
            cdp.call("Browser.close")
        except Exception:
            pass
        return 0
    finally:
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.terminate()
        try:
            log_file.close()
        except Exception:
            pass
        time.sleep(0.5)
        shutil.rmtree(profile, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
