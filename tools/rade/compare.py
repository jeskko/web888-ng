#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Compares this receiver with rade_c on the same 8 kHz recordings:

    compare.py DIR NAME...

DIR has, for each NAME, what `rade_rx_wav --v2 -f c_NAME.feat --write_state
c_NAME.sync --write_delta_hat c_NAME.timing --write_freq_offset
c_NAME.offset --write_snr_est c_NAME.snr NAME.wav c_NAME.wav` wrote, and
`rade_wav --ref NAME.wav r_NAME.wav r_NAME`."""

import sys

import numpy as np


def f32(p):
    return np.fromfile(p, "<f4")


def pcm(p):
    return np.frombuffer(open(p, "rb").read()[44:], "<i2") / 32768


def logspec(x):
    """Log power in 32 bands, every 10 ms."""
    n = max(len(x) // 160 - 2, 0)
    f = np.lib.stride_tricks.sliding_window_view(x, 320)[::160][:n] * np.hanning(320)
    p = np.abs(np.fft.rfft(f)) ** 2
    return 10 * np.log10(p[:, :160].reshape(len(p), 32, 5).sum(2) + 1e-6)


print(f"{'':10} symbols  sync differs  frames C/Rust  "
      "| worst: SNR dB, offset Hz, timing | features rms / of their spread | speech, dB rms")
d = sys.argv[1]
for n in sys.argv[2:]:
    cs, rs = np.fromfile(f"{d}/c_{n}.sync", "<i2"), f32(f"{d}/r_{n}.sync.f32")
    m = min(len(cs), len(rs))
    both = (cs[:m] == 1) & (rs[:m] == 1)
    worst = [np.abs(f32(f"{d}/c_{n}.{k}")[:m] - f32(f"{d}/r_{n}.{k}.f32")[:m])[both].max(initial=0)
             for k in ("snr", "offset", "timing")]
    a = f32(f"{d}/c_{n}.feat").reshape(-1, 36)[:, :20]
    b = f32(f"{d}/r_{n}.features.f32").reshape(-1, 20)
    line = (f"{n:10} {len(cs):6}/{len(rs)} {np.sum(cs[:m] != rs[:m]):6} {len(a):8}/{len(b):<6}"
            f" | {worst[0]:.4f} {worst[1]:.4f} {worst[2]:.4f}")
    if len(a) and len(a) == len(b):
        e = a - b
        line += f" | {np.sqrt(np.mean(e**2)):.4f} / {np.sqrt(np.mean((e / a.std(0))**2)):.4f}"
        x, y = logspec(pcm(f"{d}/c_{n}.wav")), logspec(pcm(f"{d}/r_{n}.wav"))
        loud = x.max(1) > -20
        line += f" | {np.sqrt(np.mean((x - y)[loud]**2)):.2f}"
    print(line)
