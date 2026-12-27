#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Анализ WAV (проверка виртуального микрофона): длительность, RMS/пик в dBFS, оценка частоты по переходам через ноль."""
import math
import struct
import sys
import wave


def main():
    if len(sys.argv) < 2:
        print("usage: analyze_wav.py file.wav")
        return 2
    path = sys.argv[1]
    w = wave.open(path, "rb")
    rate = w.getframerate()
    ch = w.getnchannels()
    width = w.getsampwidth()
    n = w.getnframes()
    raw = w.readframes(n)
    w.close()
    if width != 2:
        print(f"unsupported sample width: {width}")
        return 1
    cnt = len(raw) // 2
    vals = struct.unpack("<%dh" % cnt, raw)
    mono = [sum(vals[i:i + ch]) / ch for i in range(0, cnt, ch)]
    m = len(mono)
    if m == 0:
        print("empty")
        return 1
    mean = sum(mono) / m
    sq = sum((x - mean) ** 2 for x in mono) / m
    rms = math.sqrt(sq)
    peak = max(abs(x) for x in mono)
    rms_db = 20 * math.log10(rms / 32768.0) if rms > 0 else -999.0
    peak_db = 20 * math.log10(peak / 32768.0) if peak > 0 else -999.0
    # средняя частота по числу переходов через среднее значение
    crossings = 0
    prev = mono[0] - mean
    for x in mono[1:]:
        cur = x - mean
        if (prev < 0 <= cur) or (prev >= 0 > cur):
            crossings += 1
        prev = cur
    dur = m / rate
    freq = crossings / 2.0 / dur if dur > 0 else 0.0
    print(f"duration={dur:.3f}s rate={rate} ch={ch} samples={m}")
    print(f"rms={rms_db:.1f} dBFS peak={peak_db:.1f} dBFS zero_cross_freq≈{freq:.1f} Hz")
    return 0


if __name__ == "__main__":
    sys.exit(main())
