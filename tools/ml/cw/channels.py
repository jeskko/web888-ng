# SPDX-License-Identifier: GPL-3.0-or-later
"""Cut CW channels out of a recording, for the workstation decoder
(teacher.py run): where the browser's skimmer (crates/cw `replay`
example, EVENTS=1) found a signal, its channel over the whole time it
was active, as the networks take it: complex baseband at 500 S/s with
the carrier near 0 Hz.

A recording is a channelizer bin capture (SigMF: cf32_le, 60 kS/s, its
RF centre in core:frequency). The skimmer's events give each signal's
RF frequency (kHz, to 1 Hz) and the times its text came; the channel
runs from PRE s before the first event to POST s after the last.

All channels come from one pass over the recording: blocks of ~65 s
(overlapping 2 s at each end) each get one FFT, and each channel active
in a block is its ±250 Hz of bins (flat to ±200 Hz, a cosine taper
beyond) brought back to 500 S/s with a small inverse FFT, its phase
kept continuous from block to block. The carrier is then found again in
each channel (the strongest line within ±SEARCH Hz of where the skimmer
had it) and moved to 0 Hz.
"""
import json
import re
from collections import defaultdict

import numpy as np

FS_OUT = 500
PRE, POST = 12.0, 15.0
SEARCH = 15.0
EV = re.compile(r"^T +(\S+) +(\S+) +(\S+) +(\S+) +(\S+) (.*)$")


def recording(meta_path: str):
    """(memory-mapped complex64 samples, sample rate, RF centre Hz, start UTC s)."""
    from datetime import datetime
    m = json.load(open(meta_path))
    assert m["global"]["core:datatype"] == "cf32_le", m["global"]["core:datatype"]
    cap = m["captures"][0]
    t0 = datetime.fromisoformat(cap["core:datetime"].replace("Z", "+00:00")).timestamp()
    x = np.memmap(meta_path.replace(".sigmf-meta", ".sigmf-data"), dtype=np.complex64, mode="r")
    return x, float(m["global"]["core:sample_rate"]), float(cap["core:frequency"]), t0


def signals(events_path: str):
    """The skimmer's signals: {id: (RF Hz (median), first t, last t)}."""
    sig = defaultdict(list)
    for line in open(events_path):
        m = EV.match(line.rstrip("\n"))
        if m:
            sig[m[3]].append((float(m[1]), float(m[2]) * 1e3))
    out = {}
    for k, v in sig.items():
        ts = [t for t, _ in v]
        out[k] = (float(np.median([f for _, f in v])), min(ts), max(ts))
    return out


def _taper(M: int, df: float) -> np.ndarray:
    """Weights of the M bins (FFT order, centre 0): 1 to ±200 Hz, a cosine to 0 at ±250 Hz."""
    f = np.abs(np.fft.fftfreq(M, 1.0 / (M * df)))
    w = np.ones(M)
    edge = (f > 200.0)
    w[edge] = 0.5 + 0.5 * np.cos(np.pi * np.clip((f[edge] - 200.0) / 50.0, 0, 1))
    return w.astype(np.complex64)


def channels(x, fs: float, specs: dict, blocks_of: int = 32768, overlap: int = 1024):
    """specs {id: (offset Hz from the centre, ta s, tb s)} -> {id: (complex64
    at FS_OUT from ta, ta)}. One FFT per block of blocks_of output samples."""
    D = int(round(fs / FS_OUT))
    assert abs(D * FS_OUT - fs) < 1e-6, "the rate must be a multiple of 500 S/s"
    M, O = blocks_of, overlap
    L = M * D                                   # input samples per block
    hop = (M - 2 * O) * D
    df = fs / L
    taper = _taper(M, df)
    n_out = len(x) // D
    out = {k: np.zeros(max(0, min(n_out, int(tb * FS_OUT)) - max(0, int(ta * FS_OUT))), np.complex64)
           for k, (_, ta, tb) in specs.items()}
    start = {k: max(0, int(ta * FS_OUT)) for k, (_, ta, _) in specs.items()}
    s = -O * D                                  # the first block starts before 0 (zeros)
    while s + O * D < len(x):
        a, b = max(0, s), min(len(x), s + L)
        blk = np.zeros(L, np.complex64)
        blk[a - s:b - s] = x[a:b]
        # output samples this block keeps: [s/D + O, s/D + M - O)
        k0_out, k1_out = s // D + O, s // D + M - O
        live = [k for k, (_, ta, tb) in specs.items()
                if start[k] < k1_out and start[k] + len(out[k]) > k0_out]
        if live:
            X = np.fft.fft(blk)
            for k in live:
                off = specs[k][0]
                c = int(round(off / df))
                idx = (c + np.fft.fftfreq(M, 1.0 / M).astype(int)) % L
                y = np.fft.ifft(X[idx] * taper).astype(np.complex64)
                # phase continuous across blocks: the shift by c bins from sample 0
                y *= np.exp(-2j * np.pi * c * (s % L) / L)
                # residual offset of the bin from `off` (< df / 2) taken out too
                res = off - c * df
                n = s // D + np.arange(M)
                y *= np.exp(-2j * np.pi * res * n / FS_OUT).astype(np.complex64)
                lo, hi = max(k0_out, start[k]), min(k1_out, start[k] + len(out[k]))
                out[k][lo - start[k]:hi - start[k]] = y[lo - s // D:hi - s // D]
        s += hop
    return {k: (out[k], start[k] / FS_OUT) for k in specs}


def recentre(y: np.ndarray):
    """The channel with its strongest line within ±SEARCH Hz (1 Hz
    smoothing) moved to 0 Hz, and that line's offset (Hz)."""
    if len(y) < 64:
        return y, 0.0
    nf = 1 << int(np.ceil(np.log2(max(len(y), 4096))))
    p = np.abs(np.fft.fft(y, nf)) ** 2
    f = np.fft.fftfreq(nf, 1 / FS_OUT)
    k = max(1, int(round(1.0 / (FS_OUT / nf))))
    ps = np.convolve(p, np.ones(2 * k + 1), mode="same")
    near = np.abs(f) <= SEARCH
    df = float(f[near][np.argmax(ps[near])])
    return (y * np.exp(-2j * np.pi * df * np.arange(len(y)) / FS_OUT)).astype(np.complex64), df
