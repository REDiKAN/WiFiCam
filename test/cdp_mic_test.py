#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Проверка, видит ли Chromium (Edge) виртуальный микрофон WiFiCam: enumerateDevices() для audioinput
и (если найден) getUserMedia({audio: ...}) с выводом параметров дорожки.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import cdp_camera_test as c  # noqa: E402

ENUM_JS = """
(async () => {
  const devs = await navigator.mediaDevices.enumerateDevices();
  return JSON.stringify(devs.filter(d => d.kind === 'audioinput').map(d => ({label: d.label, id: d.deviceId.slice(0, 12)})));
})()
"""

CAPTURE_JS = """
(async () => {
  const devs = await navigator.mediaDevices.enumerateDevices();
  const mic = devs.find(d => d.kind === 'audioinput' && d.label.includes('WiFiCam'));
  if (!mic) return JSON.stringify({error: 'not found in enumerateDevices'});
  try {
    const stream = await navigator.mediaDevices.getUserMedia({audio: {deviceId: {exact: mic.deviceId}}});
    const track = stream.getAudioTracks()[0];
    const s = track.getSettings();
    await new Promise(r => setTimeout(r, 600));
    track.stop();
    return JSON.stringify({ok: true, label: track.label, settings: s});
  } catch (e) { return JSON.stringify({error: String(e)}); }
})()
"""


def main():
    browser = next((p for p in c.BROWSER_CANDIDATES if os.path.exists(p)), None)
    if not browser:
        print("ERROR: Edge/Chrome не найден")
        return 1
    profile = tempfile.mkdtemp(prefix="wificam_edge_mic_")
    log_path = os.environ.get("EDGE_MIC_LOG", os.path.join(HERE, "edge_mic.log"))
    log_file = open(log_path, "wb")
    proc = subprocess.Popen([
        browser, f"--remote-debugging-port={c.PORT}", f"--user-data-dir={profile}",
        "--no-first-run", "--no-default-browser-check", "--disable-features=msEdgeFirstRunExperience",
        "--use-fake-ui-for-media-stream", "--window-size=480,320", "--new-window", c.URL,
        "--enable-logging=stderr", "--v=1",
    ], stdout=subprocess.DEVNULL, stderr=log_file)
    try:
        targets = None
        for _ in range(60):
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{c.PORT}/json", timeout=2) as r:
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
            print("ERROR: no page target")
            return 1
        ws = c.ws_connect(page["webSocketDebuggerUrl"])
        cdp = c.Cdp(ws)
        cdp.call("Runtime.enable")
        time.sleep(1.0)
        print("AUDIO DEVICES:", cdp.eval(ENUM_JS))
        print("CAPTURE:", cdp.eval(CAPTURE_JS))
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
