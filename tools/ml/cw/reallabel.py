# SPDX-License-Identifier: GPL-3.0-or-later
"""Real training windows for the browser's network (train.py --real),
labelled by the workstation decoder (teacher.py).

    python3 reallabel.py TEACHER.pt --events EV --out OUT.npz [--conf 0.9]
                         [--per-rec N] REC.sigmf-meta...

For every signal the browser's skimmer found (EV/<recording>.txt, as
teacher.py run), the teacher reads the channel (channels.py) and gives
each character a time and a confidence. A window ends where the text
pauses between two words (at least GAP s between the characters the
teacher placed on either side): it holds whole words only, up to WINDOW
s, and the rest of the WINDOW s is filled with noise at the channel's
own level (the median power of its quietest fifth). Every word in it
must have the teacher's confidence CONF or more.

Then the teacher reads each finished window on its own; a window is kept
only if that reading is the label exactly, every character at CONF or
more (a word cut at an edge or a bad fill reads differently). Nothing is
guessed: what the teacher wasn't sure of never becomes a label.

Each recording's windows go to OUT.parts/<recording>.npz first (a run
that gave the GPU back, gpuyield.py, skips the recordings done); OUT.npz
joins them: x (N, WINDOW*FS) complex64, labels (the text of each), and the
recording, signal and start (UTC s) of each window.
"""
import argparse
import os
import random
import time

import numpy as np
import torch

import gpuyield

from channels import FS_OUT, POST, PRE, channels, recentre, recording, signals
from common import CLASSES, FS
from synth import WINDOW
from teacher import FRAME_S, SPACE, decode, features, load

assert FS == FS_OUT
GAP = 1.5            # s between the characters on either side of a cut
CUT_AT = 0.4         # where in that gap the window ends
MIN_LEN = 4.0        # s of text at least
TW, TH = 24.0, 16.0  # teacher windows: 24 s every 16 s, the middle kept


def read_chars(model, y, dev, batch=64):
    """The teacher's characters over a whole channel: [(class, conf, t s)],
    t at the middle of the character's CTC run."""
    W, H = int(TW * FS), int(TH * FS)
    edge = (W - H) // 2
    starts = list(range(0, max(1, len(y) - W + H), H))
    out = []
    for i in range(0, len(starts), batch):
        part = starts[i:i + batch]
        xb = np.stack([np.pad(y[s:s + W], (0, max(0, W - len(y[s:s + W])))) for s in part])
        with torch.no_grad(), torch.autocast(dev, dtype=torch.bfloat16, enabled=dev == "cuda"):
            lp = model(features(torch.tensor(xb, device=dev))).float()
        for j, (s, l) in enumerate(zip(part, lp)):
            k = i + j
            lo = 0 if k == 0 else edge
            hi = W if k == len(starts) - 1 else edge + H
            for c, q, a, b in decode(l):
                t = (a + b + 1) / 2 * FRAME_S
                if lo <= t * FS < hi:
                    out.append((c, q, s / FS + t))
    return out


def word_list(chars):
    """[(text, min conf, first t, last t)] from read_chars()."""
    res, cur = [], []
    for c, q, t in chars + [(SPACE, 1.0, 0.0)]:
        if c == SPACE:
            if cur:
                res.append(("".join(CLASSES[k] for k, _, _ in cur), min(x for _, x, _ in cur), cur[0][2], cur[-1][2]))
            cur = []
        else:
            cur.append((c, q, t))
    return res


def segments(words, conf, n_y):
    """Runs of confident whole words between cuts, each at most WINDOW s:
    [(start s, end s, text)]."""
    cuts = []                                   # (t, index of the next word)
    prev_t = -1e9
    for i, (_, _, a, b) in enumerate(words):
        if a - prev_t >= GAP:
            cuts.append((prev_t + CUT_AT * (a - prev_t) if prev_t > -1e8 else max(0.0, a - GAP * CUT_AT), i))
        prev_t = b
    cuts.append((min(n_y / FS, prev_t + GAP * (1 - CUT_AT)), len(words)))
    out = []
    i = 0
    while i < len(cuts) - 1:
        t0, w0 = cuts[i]
        j = i + 1
        best = None
        while j < len(cuts) and cuts[j][0] - t0 <= WINDOW:
            best = j
            j += 1
        if best is None:
            i += 1
            continue
        t1, w1 = cuts[best]
        ws = words[w0:w1]
        if ws and all(q >= conf for _, q, _, _ in ws) and t1 - t0 >= MIN_LEN:
            out.append((t0, t1, " ".join(w for w, _, _, _ in ws)))
        i = best
    return out


def fill(seg, noise_p, n, r):
    """seg at a random place in n samples of complex noise of power noise_p,
    a 20 ms fade at the joins."""
    x = (r.standard_normal(n) + 1j * r.standard_normal(n)) * np.sqrt(noise_p / 2)
    off = r.integers(0, n - len(seg) + 1)
    k = min(10, len(seg) // 4)
    w = np.ones(len(seg))
    if k:
        ramp = np.linspace(0, 1, k)
        w[:k], w[-k:] = ramp, ramp[::-1]
    x[off:off + len(seg)] = x[off:off + len(seg)] * (1 - w) + seg * w
    return x.astype(np.complex64)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("ckpt")
    ap.add_argument("--events", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--conf", type=float, default=0.9)
    ap.add_argument("--per-rec", type=int, default=0, help="at most N windows from each recording (random)")
    ap.add_argument("--device", default="cuda")
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("recordings", nargs="+")
    a = ap.parse_args()
    gpuyield.setup()
    dev = a.device
    model = load(a.ckpt, dev)
    parts = a.out + ".parts"
    os.makedirs(parts, exist_ok=True)
    r = np.random.default_rng(a.seed)
    n = int(WINDOW * FS)
    for meta in a.recordings:
        name = os.path.basename(meta)[: -len(".sigmf-meta")]
        part = os.path.join(parts, name + ".npz")
        if os.path.exists(part):
            continue
        if gpuyield.yield_wanted(0):
            print("GPU wanted elsewhere: stopping before", name, flush=True)
            raise SystemExit(gpuyield.YIELD_EXIT)
        X, LAB, REC, SIG, T = [], [], [], [], []
        t_start = time.time()
        x, fs, centre, t0 = recording(meta)
        sigs = signals(os.path.join(a.events, name + ".txt"))
        chans = channels(x, fs, {k: (rf - centre, ta - PRE, tb + POST) for k, (rf, ta, tb) in sigs.items()})
        cand = []
        for sid in sigs:
            if gpuyield.yield_wanted():
                print("GPU wanted elsewhere: stopping in", name, flush=True)
                raise SystemExit(gpuyield.YIELD_EXIT)
            y, ta = chans[sid]
            y, _ = recentre(y)
            if len(y) < n:
                continue
            p = np.abs(y) ** 2
            noise_p = float(np.median(np.sort(p)[: max(1, len(p) // 5)]))
            for s0, s1, text in segments(word_list(read_chars(model, y, dev)), a.conf, len(y)):
                seg = y[int(s0 * FS):int(s1 * FS)]
                cand.append((fill(seg, noise_p, n, r), text, sid, t0 + ta + s0))
        # the teacher on each window alone must read the label, all confident
        kept = []
        for i in range(0, len(cand), 128):
            part = cand[i:i + 128]
            with torch.no_grad(), torch.autocast(dev, dtype=torch.bfloat16, enabled=dev == "cuda"):
                lp = model(features(torch.tensor(np.stack([c[0] for c in part]), device=dev))).float()
            for c, l in zip(part, lp):
                d = decode(l)
                text = " ".join("".join(CLASSES[k] for k, _, _, _ in d).split())
                if text == c[1] and all(q >= a.conf for k, q, _, _ in d if k != SPACE):
                    kept.append(c)
        if a.per_rec and len(kept) > a.per_rec:
            kept = [kept[i] for i in sorted(r.choice(len(kept), a.per_rec, replace=False))]
        for xw, text, sid, ts in kept:
            X.append(xw)
            LAB.append(text)
            REC.append(name)
            SIG.append(sid)
            T.append(ts)
        np.savez(part, x=np.stack(X) if X else np.zeros((0, n), np.complex64), labels=np.array(LAB, dtype=str),
                 rec=np.array(REC, dtype=str), sig=np.array(SIG, dtype=str), t=np.array(T, dtype=float))
        print(f"{name}: {len(sigs)} signals, {len(cand)} windows, {len(kept)} kept, {time.time() - t_start:.0f} s", flush=True)
    ds = [np.load(os.path.join(parts, os.path.basename(m)[: -len(".sigmf-meta")] + ".npz")) for m in a.recordings]
    np.savez(a.out, **{k: np.concatenate([d[k] for d in ds]) for k in ("x", "labels", "rec", "sig", "t")})
    print(f"{a.out}: {sum(len(d['labels']) for d in ds)} windows")


if __name__ == "__main__":
    random.seed(0)
    main()
