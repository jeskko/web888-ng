# SPDX-License-Identifier: GPL-3.0-or-later
"""The workstation CW decoder ("teacher"): a bigger CTC network than the
browser's (common.py), for decoding recordings offline on a GPU, with a
confidence for each character. Its output labels real recordings for
training the browser's skimmer; it never runs on the receiver.

    python3 teacher.py train --steps 60000 --out RUN       # synthetic CW (synth.py)
    python3 teacher.py eval RUN/best.pt                    # validation sets
    python3 teacher.py calib RUN/best.pt                   # confidence vs. being right
    python3 teacher.py run RUN/best.pt --events EV --out OUT REC.sigmf-meta...
                                                           # words of recordings, OUT/<rec>.jsonl

Input as the browser's model: a channel, complex baseband at 500 S/s with
the carrier near 0 Hz (channels.py cuts them out of recordings). Features:
the same 16-point STFT every 2 samples, but 9 bins (±125 Hz, so the
network sees its neighbours), the same normalisation. Model: three 1-D
convolutions (the last two stride 2), a 3-layer bidirectional GRU of 256,
a linear layer to the classes; trained on 24 s windows.

Confidence: per emitted character, the highest posterior of that
character over the frames of its CTC run (greedy path). A word's is its
lowest character's. No language model, no callsign list: nothing here
changes what was heard (a list may later choose which words to trust).
"""
import argparse
import math
import os
import random
import time

import numpy as np
import torch
import torch.nn as nn
import torch.nn.functional as F

from common import CLASSES, FS, HOP, NFFT
from synth import batch

BINS = tuple(range(-4, 5))
NFEAT = len(BINS)
WINDOW = 24.0
SPACE = CLASSES.index(" ")


def features(x: torch.Tensor) -> torch.Tensor:
    """(B, N) complex -> (B, NFEAT, T), T = (N - NFFT) // HOP + 1."""
    n = torch.arange(NFFT, device=x.device)
    win = 0.5 - 0.5 * torch.cos(2 * torch.pi * n / NFFT)
    fr = x.unfold(-1, NFFT, HOP) * win
    k = torch.tensor(BINS, device=x.device)
    basis = torch.exp(-2j * torch.pi * k[:, None] * n[None, :] / NFFT).to(fr.dtype)
    X = fr @ basis.T
    lp = torch.log(X.real ** 2 + X.imag ** 2 + 1e-12)
    floor = torch.quantile(lp[:, :, NFEAT // 2], 0.2, dim=1, interpolation="linear")
    f = ((lp - floor[:, None, None]) / 4.0).clamp(-2.0, 8.0)
    return f.transpose(1, 2).float()


class TeacherNet(nn.Module):
    def __init__(self, ch=64, ch2=128, hid=256, layers=3):
        super().__init__()
        self.conv = nn.Sequential(
            nn.Conv1d(NFEAT, ch, 5, padding=2), nn.BatchNorm1d(ch), nn.ReLU(),
            nn.Conv1d(ch, ch2, 5, stride=2, padding=2), nn.BatchNorm1d(ch2), nn.ReLU(),
            nn.Conv1d(ch2, ch2, 5, stride=2, padding=2), nn.BatchNorm1d(ch2), nn.ReLU(),
        )
        self.gru = nn.GRU(ch2, hid, num_layers=layers, bidirectional=True, batch_first=True, dropout=0.1)
        self.fc = nn.Linear(2 * hid, len(CLASSES))

    def forward(self, f):                      # (B, NFEAT, T) -> (B, ~T/4, C) log-probs
        h = self.conv(f)
        h, _ = self.gru(h.transpose(1, 2))
        return F.log_softmax(self.fc(h), dim=-1)


FRAME_S = 4 * HOP / FS                         # one model frame: 16 ms


def decode(lp: torch.Tensor):
    """(T, C) log-probs -> [(class index, confidence, first frame, last frame)]
    along the greedy path (spaces included)."""
    p = lp.exp()
    conf, best = p.max(-1)
    best, conf = best.cpu().tolist(), conf.cpu().tolist()
    out, prev = [], 0
    for i, c in enumerate(best):
        if c != 0 and c == prev:
            k, q, a, _ = out[-1]
            out[-1] = (k, max(q, conf[i]), a, i)
        elif c != 0:
            out.append((c, conf[i], i, i))
        prev = c
    return out


def words(chars, t0=0.0):
    """Characters from decode() -> [(word, confidence, start s, end s,
    [per-character confidences])]."""
    res, cur = [], []
    for c, q, a, b in chars + [(SPACE, 1.0, 0, 0)]:
        if c == SPACE:
            if cur:
                res.append(("".join(CLASSES[k] for k, _, _, _ in cur), min(x for _, x, _, _ in cur),
                            t0 + cur[0][2] * FRAME_S, t0 + (cur[-1][3] + 1) * FRAME_S, [round(x, 3) for _, x, _, _ in cur]))
            cur = []
        else:
            cur.append((c, q, a, b))
    return res


def load(path, dev):
    m = TeacherNet().to(dev)
    m.load_state_dict(torch.load(path, map_location=dev))
    m.eval()
    return m


# ------------------------------------------------------------- training

def cer(ref: str, hyp: str) -> float:
    a, b = ref.replace(" ", ""), hyp.replace(" ", "")
    d = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        prev, d[0] = d[:], i
        for j, cb in enumerate(b, 1):
            d[j] = min(prev[j] + 1, d[j - 1] + 1, prev[j - 1] + (ca != cb))
    return d[-1] / max(1, len(a))


def val_set(dev, n=192, window=WINDOW):
    out = []
    N = int(window * FS)
    for lo, hi in ((10, 20), (0, 10), (-6, 0), (-12, -6)):
        x, lab = batch(n, random.Random(1000 + lo), dev, n=N, snr=(lo, hi), pileup=0.0, flutter=0.0)
        out.append((f"{lo:+d}..{hi:+d} dB", x, lab))
    x, lab = batch(n, random.Random(999), dev, n=N, snr=(0, 20), pileup=1.0, flutter=0.0)
    out.append(("pile-up", x, lab))
    x, lab = batch(n, random.Random(998), dev, n=N, snr=(0, 20), pileup=0.0, flutter=1.0)
    out.append(("flutter", x, lab))
    return out


def text_of(chars):
    return "".join(CLASSES[c] for c, _, _, _ in chars).strip()


@torch.no_grad()
def evaluate(model, vs):
    model.eval()
    res = {}
    for name, x, lab in vs:
        hyp = []
        for i in range(0, x.shape[0], 64):
            lp = model(features(x[i:i + 64]))
            hyp += [text_of(decode(l)) for l in lp]
        refs = ["".join(CLASSES[c] for c in l) for l in lab]
        res[name] = sum(cer(r, h) for r, h in zip(refs, hyp)) / len(refs)
    model.train()
    return res


def train(a):
    os.makedirs(a.out, exist_ok=True)
    dev = "cuda"
    torch.manual_seed(a.seed)
    model = TeacherNet().to(dev)
    if a.resume:
        model.load_state_dict(torch.load(a.resume, map_location=dev))
    opt = torch.optim.AdamW(model.parameters(), lr=a.lr, weight_decay=1e-4)
    sched = torch.optim.lr_scheduler.OneCycleLR(opt, max_lr=a.lr, total_steps=a.steps, pct_start=0.05)
    # made on the CPU: making them on the GPU leaves gigabytes in the
    # allocator's cache, and cuBLAS (outside it) then can't get memory
    vs = [(name, x.to(dev), lab) for name, x, lab in val_set("cpu")]
    torch.cuda.empty_cache()
    r = random.Random(a.seed)
    best = 1e9
    log = open(os.path.join(a.out, "log.txt"), "a")
    t0 = time.time()
    N = int(WINDOW * FS)
    print(f"{sum(p.numel() for p in model.parameters())} parameters", flush=True)

    # the next batches made on a thread while the GPU trains
    import queue
    import threading
    q = queue.Queue(maxsize=3)

    made = [0]
    lock = threading.Lock()

    def make(seed):
        # on the CPU: the GPU's memory is for the model (and the desktop)
        rw = random.Random(seed)
        while True:
            with lock:
                made[0] += 1
                step = made[0]
            k = 1.0 if a.resume else min(1.0, step / (0.3 * a.steps))
            q.put(batch(a.batch, rw, "cpu", n=N, snr=(10.0 - 24.0 * k, 20.0), pileup=a.pileup, flutter=a.flutter))

    for w in range(a.workers):
        threading.Thread(target=make, args=(r.randrange(1 << 30),), daemon=True).start()
    for step in range(1, a.steps + 1):
        x, lab = q.get()
        x = x.to(dev, non_blocking=True)
        with torch.autocast("cuda", dtype=torch.bfloat16):
            lp = model(features(x))
        lp = lp.float()
        T = lp.shape[1]
        tgt = torch.tensor([c for l in lab for c in l], dtype=torch.long)
        tl = torch.tensor([len(l) for l in lab], dtype=torch.long)
        il = torch.full((len(lab),), T, dtype=torch.long)
        loss = F.ctc_loss(lp.transpose(0, 1), tgt, il, tl, blank=0, zero_infinity=True)
        opt.zero_grad()
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        opt.step()
        sched.step()
        if step % 1000 == 0 or step == a.steps:
            res = evaluate(model, vs)
            mean = sum(res.values()) / len(res)
            line = (f"step {step} loss {loss.item():.3f} lr {sched.get_last_lr()[0]:.2e} {time.time() - t0:.0f}s "
                    + " ".join(f"[{k}] {100 * v:.1f}%" for k, v in res.items()) + f" mean {100 * mean:.1f}%")
            print(line, flush=True)
            log.write(line + "\n")
            log.flush()
            if mean < best:
                best = mean
                torch.save(model.state_dict(), os.path.join(a.out, "best.pt"))
            torch.save(model.state_dict(), os.path.join(a.out, "last.pt"))


@torch.no_grad()
def calib(a):
    """Confidence against being right, on synthetic words: of the words
    decoded with confidence >= q, how many are exactly a word of the
    reference (aligned by time is not needed: a word is right when the
    reference line has it)."""
    dev = "cuda"
    model = load(a.ckpt, dev)
    rows = []
    for name, x, lab in val_set(dev, n=256):
        for i in range(0, x.shape[0], 64):
            lp = model(features(x[i:i + 64]))
            for l, ref in zip(lp, lab[i:i + 64]):
                rw = set("".join(CLASSES[c] for c in ref).split())
                for w, q, _, _, _ in words(decode(l)):
                    rows.append((q, w in rw, len(w)))
    print(f"{len(rows)} words")
    for q in (0.0, 0.5, 0.7, 0.8, 0.9, 0.95, 0.98, 0.99):
        sel = [ok for c, ok, n in rows if c >= q]
        long = [ok for c, ok, n in rows if c >= q and n >= 4]
        print(f"conf >= {q:4.2f}: {len(sel):6} words, {100 * sum(sel) / max(1, len(sel)):5.1f} % right; "
              f"4+ characters {len(long):6}, {100 * sum(long) / max(1, len(long)):5.1f} % right")


@torch.no_grad()
def run(a):
    """Decode recordings: for each SigMF recording, the browser skimmer's
    events (DIR/<name>.txt) say where the signals are; each signal's
    channel is decoded in 24 s windows every 16 s (the middle 16 s of
    each kept). Writes OUT/<name>.jsonl: one word per line with its RF
    kHz, UTC time and confidences."""
    import json
    from channels import FS_OUT, POST, PRE, channels, recentre, recording, signals
    dev = a.device
    model = load(a.ckpt, dev)
    os.makedirs(a.out, exist_ok=True)
    W, H = int(WINDOW * FS_OUT), int(16.0 * FS_OUT)
    edge = (W - H) // 2
    for meta in a.recordings:
        name = os.path.basename(meta)[: -len(".sigmf-meta")]
        x, fs, centre, t0 = recording(meta)
        sigs = signals(os.path.join(a.events, name + ".txt"))
        if a.limit:
            sigs = dict(sorted(sigs.items(), key=lambda kv: kv[1][1] - kv[1][2])[: a.limit])
        t_start = time.time()
        jobs = []                                    # (signal, khz, window start s, samples)
        chans = channels(x, fs, {k: (rf - centre, ta - PRE, tb + POST) for k, (rf, ta, tb) in sigs.items()})
        for sid, (rf, ta, tb) in sigs.items():
            y, ta_used = chans[sid]
            y, df = recentre(y)
            khz = (rf + df) / 1e3
            starts = list(range(0, max(1, len(y) - W + H), H))
            for i, s0 in enumerate(starts):
                w = y[s0:s0 + W]
                if len(w) < W:
                    w = np.pad(w, (0, W - len(w)))
                # the middle H, but the first window from its start and the last to its end
                lo = 0 if i == 0 else edge
                hi = W if i == len(starts) - 1 else edge + H
                jobs.append((sid, khz, ta_used + s0 / FS_OUT, lo / FS_OUT, hi / FS_OUT, w))
        out = open(os.path.join(a.out, name + ".jsonl"), "w")
        nw = 0
        for i in range(0, len(jobs), a.batch):
            part = jobs[i:i + a.batch]
            xb = torch.tensor(np.stack([j[5] for j in part]), device=dev)
            with torch.autocast(dev, dtype=torch.bfloat16, enabled=dev == "cuda"):
                lp = model(features(xb)).float()
            for (sid, khz, ws, lo, hi, _), l in zip(part, lp):
                for w, q, s, e, cc in words(decode(l)):
                    mid = (s + e) / 2
                    if lo <= mid < hi:
                        out.write(json.dumps({"id": sid, "khz": round(khz, 3), "t": round(t0 + ws + s, 2),
                                              "word": w, "conf": round(q, 3), "cc": cc}) + "\n")
                        nw += 1
        out.close()
        print(f"{name}: {len(sigs)} signals, {len(jobs)} windows, {nw} words, {time.time() - t_start:.0f} s", flush=True)


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    t = sub.add_parser("train")
    t.add_argument("--steps", type=int, default=60000)
    t.add_argument("--batch", type=int, default=96)
    t.add_argument("--lr", type=float, default=1e-3)
    t.add_argument("--out", default="teacher-run")
    t.add_argument("--resume", default="")
    t.add_argument("--seed", type=int, default=1)
    t.add_argument("--pileup", type=float, default=0.3)
    t.add_argument("--flutter", type=float, default=0.15)
    t.add_argument("--workers", type=int, default=3, help="threads making batches")
    e = sub.add_parser("eval")
    e.add_argument("ckpt")
    c = sub.add_parser("calib")
    c.add_argument("ckpt")
    u = sub.add_parser("run")
    u.add_argument("ckpt")
    u.add_argument("--events", required=True, help="the skimmer's EVENTS=1 outputs, <recording>.txt")
    u.add_argument("--out", required=True)
    u.add_argument("--batch", type=int, default=64)
    u.add_argument("--device", default="cuda")
    u.add_argument("--limit", type=int, default=0, help="only the N longest-lived signals (tests)")
    u.add_argument("recordings", nargs="+", help=".sigmf-meta files")
    a = ap.parse_args()
    if a.cmd == "run":
        run(a)
        return
    if a.cmd == "train":
        train(a)
    elif a.cmd == "eval":
        m = load(a.ckpt, "cuda")
        res = evaluate(m, val_set("cuda"))
        print(" ".join(f"[{k}] {100 * v:.1f}%" for k, v in res.items()))
    else:
        calib(a)


if __name__ == "__main__":
    main()
