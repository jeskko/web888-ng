# SPDX-License-Identifier: GPL-3.0-or-later
"""Train the neural CW decoder (CTC) on synthetic data made on the fly,
optionally with real windows labelled by the workstation decoder
(reallabel.py) mixed in.

    python3 train.py --steps 30000 --out run1
    python3 train.py --init-bin ../../../crates/cw/model/cwnet.bin --real train.npz \
        --real-val val.npz --real-share 0.5 --steps 10000 --lr 5e-4 --out ft1

Checkpoints (best validation character error rate) go to OUT/best.pt; the
log to OUT/log.txt. export.py writes the weights crates/cw embeds.
"""
import argparse
import os
import random
import re
import struct
import time

import numpy as np

import torch
import torch.nn.functional as F

import gpuyield
from common import CLASSES, INDEX, CwNet, features, greedy, out_len
from synth import batch


def cer(ref: str, hyp: str) -> float:
    a, b = ref.replace(" ", ""), hyp.replace(" ", "")
    d = list(range(len(b) + 1))
    for i, ca in enumerate(a, 1):
        prev, d[0] = d[:], i
        for j, cb in enumerate(b, 1):
            d[j] = min(prev[j] + 1, d[j - 1] + 1, prev[j - 1] + (ca != cb))
    return d[-1] / max(1, len(a))


def val_set(device, n=256):
    """Fixed validation batches at SNR bands (2500 Hz)."""
    out = []
    for lo, hi in ((10, 20), (0, 10), (-6, 0), (-12, -6)):
        r = random.Random(1000 + lo)
        x, lab = batch(n, r, device, snr=(lo, hi), pileup=0.0, flutter=0.0)
        out.append((f"{lo:+d}..{hi:+d} dB", features(x), lab))
    # pile-ups: close neighbours at similar level
    r = random.Random(999)
    x, lab = batch(n, r, device, snr=(0, 20), pileup=1.0, flutter=0.0)
    out.append(("pile-up", features(x), lab))
    # auroral flutter
    r = random.Random(998)
    x, lab = batch(n, r, device, snr=(0, 20), pileup=0.0, flutter=1.0)
    out.append(("flutter", features(x), lab))
    return out


TOKEN = re.compile(r"<[A-Z]{2}>|.")


def encode(text: str) -> list[int]:
    return [INDEX[t] for t in TOKEN.findall(text)]


def load_real(path):
    """reallabel.py's windows: (complex64 array, [class lists])."""
    d = np.load(path)
    return d["x"], [encode(str(t)) for t in d["labels"]]


def load_bin(model, path):
    """The weights crates/cw embeds (export.py's cwnet.bin: batch norm
    folded into the convolutions) into a model without batch norm."""
    model.n1 = model.n2 = model.n3 = torch.nn.Identity()
    b = open(path, "rb").read()
    assert b[:8] == b"W8CWNET1"
    (n,), o, sd = struct.unpack_from("<I", b, 8), 12, {}
    for _ in range(n):
        (ln,) = struct.unpack_from("<H", b, o)
        name = b[o + 2:o + 2 + ln].decode()
        o += 2 + ln
        (nd,) = struct.unpack_from("<B", b, o)
        dims = struct.unpack_from(f"<{nd}I", b, o + 1)
        o += 1 + 4 * nd
        k = int(np.prod(dims))
        sd[name] = torch.tensor(np.frombuffer(b, "<f2", k, o).astype(np.float32).reshape(dims))
        o += 2 * k
    model.load_state_dict(sd)


def real_batch(X, labs, k, r: random.Random, device):
    """k real windows, each at a random carrier offset (±15 Hz)."""
    idx = [r.randrange(len(labs)) for _ in range(k)]
    x = torch.tensor(X[idx], device=device)
    f0 = torch.tensor([r.uniform(-15.0, 15.0) for _ in idx], device=device)
    t = torch.arange(x.shape[1], device=device) / 500.0
    x = x * torch.exp(2j * torch.pi * f0[:, None] * t[None, :]).to(x.dtype)
    return x, [labs[i] for i in idx]


@torch.no_grad()
def evaluate(model, vs):
    model.eval()
    res = {}
    for name, f, lab in vs:
        hyp = []
        for i in range(0, f.shape[0], 128):
            hyp += greedy(model(f[i:i + 128]))
        refs = ["".join(CLASSES[c] for c in l) for l in lab]
        res[name] = sum(cer(r, h) for r, h in zip(refs, hyp)) / len(refs)
    model.train()
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--steps", type=int, default=30000)
    ap.add_argument("--batch", type=int, default=128)
    ap.add_argument("--lr", type=float, default=3e-3)
    ap.add_argument("--out", default="run")
    ap.add_argument("--resume", default="")
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--pileup", type=float, default=0.3, help="share of pile-up examples")
    ap.add_argument("--flutter", type=float, default=0.15, help="share of auroral flutter examples")
    ap.add_argument("--eval", action="store_true", help="evaluate --resume (or --init-bin) and exit")
    ap.add_argument("--init-bin", default="", help="start from export.py's cwnet.bin (no batch norm)")
    ap.add_argument("--real", default="", help="reallabel.py windows to train on")
    ap.add_argument("--real-share", type=float, default=0.5, help="share of each batch from --real")
    ap.add_argument("--real-val", default="", help="reallabel.py windows to validate on (held-out recordings)")
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    gpuyield.setup()
    dev = "cuda" if torch.cuda.is_available() else "cpu"
    torch.manual_seed(a.seed)
    model = CwNet().to(dev)
    if a.init_bin:
        load_bin(model, a.init_bin)
        model.to(dev)
    if a.resume:
        sd = torch.load(a.resume, map_location=dev)
        if "n1.weight" not in sd:                # a fine-tune of cwnet.bin: no batch norm
            model.n1 = model.n2 = model.n3 = torch.nn.Identity()
        model.load_state_dict(sd)
    opt = torch.optim.AdamW(model.parameters(), lr=a.lr, weight_decay=1e-4)
    sched = torch.optim.lr_scheduler.OneCycleLR(opt, max_lr=a.lr, total_steps=a.steps, pct_start=0.05)
    vs = val_set(dev)
    if a.real_val:
        Xv, Lv = load_real(a.real_val)
        vs.append(("real", features(torch.tensor(Xv[:2048], device=dev)), Lv[:2048]))
    Xr, Lr = load_real(a.real) if a.real else (None, None)
    if a.eval:
        res = evaluate(model, vs)
        print(" ".join(f"[{k}] {100 * v:.1f}%" for k, v in res.items()))
        return
    # a run that gave the GPU back (gpuyield) carries on from its state
    state_path, step0, best = os.path.join(a.out, "state.pt"), 0, 1e9
    if os.path.exists(state_path):
        st = torch.load(state_path, map_location=dev)
        model.load_state_dict(st["model"])
        opt.load_state_dict(st["opt"])
        sched.load_state_dict(st["sched"])
        step0, best = st["step"], st["best"]
        print(f"carrying on from step {step0}", flush=True)
    r = random.Random(a.seed + step0)
    log = open(os.path.join(a.out, "log.txt"), "a")
    t0 = time.time()
    stop = []                                 # SIGTERM: save and stop at the next step
    import signal
    signal.signal(signal.SIGTERM, lambda *_: stop.append(1))
    for step in range(step0 + 1, a.steps + 1):
        if stop or (step % 50 == 0 and gpuyield.yield_wanted()):
            torch.save({"model": model.state_dict(), "opt": opt.state_dict(), "sched": sched.state_dict(),
                        "step": step - 1, "best": best}, state_path)
            print(f"{'stopped' if stop else 'GPU wanted elsewhere'}: saved at step {step - 1}", flush=True)
            raise SystemExit(gpuyield.YIELD_EXIT)
        # curriculum: clean signals first, the full SNR range by 30 %
        k = 1.0 if (a.init_bin or a.resume) else min(1.0, step / (0.3 * a.steps))
        nr = int(round(a.real_share * a.batch)) if Xr is not None else 0
        x, lab = batch(a.batch - nr, r, dev, snr=(10.0 - 22.0 * k, 20.0), pileup=a.pileup, flutter=a.flutter)
        if nr:
            xr, lr = real_batch(Xr, Lr, nr, r, dev)
            x, lab = torch.cat([x, xr]), lab + lr
        f = features(x)
        lp = model(f)                                        # (B, T, C)
        T = lp.shape[1]
        assert T == out_len(f.shape[-1])
        tgt = torch.tensor([c for l in lab for c in l], dtype=torch.long)
        tl = torch.tensor([len(l) for l in lab], dtype=torch.long)
        il = torch.full((len(lab),), T, dtype=torch.long)
        loss = F.ctc_loss(lp.transpose(0, 1), tgt, il, tl, blank=0, zero_infinity=True)
        opt.zero_grad()
        loss.backward()
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        opt.step()
        sched.step()
        if step % 500 == 0 or step == a.steps:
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


if __name__ == "__main__":
    main()
