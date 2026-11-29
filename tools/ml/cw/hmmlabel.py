# SPDX-License-Identifier: GPL-3.0-or-later
"""Decode recordings with the classical HMM decoder (crates/cw `hmmrun`)
on the same channels as `teacher.py run`, and write the same output:
OUT/<recording>.jsonl, one word per line with the signal id, RF kHz,
UTC time, the word and its confidences.

    python3 hmmlabel.py --events EV --out OUT [--tmp DIR] [--hmmrun BIN] REC.sigmf-meta...

Each recording's channels go to a temporary folder as cf32_le files
(500 S/s, carrier at 0 Hz), are decoded in parallel by hmmrun and then
removed. Build hmmrun first:
`cargo build --release -p web888-cw --example hmmrun`.
"""
import argparse
import json
import os
import shutil
import subprocess
import time

from channels import POST, PRE, channels, recentre, recording, signals

HERE = os.path.dirname(os.path.abspath(__file__))
HMMRUN = os.path.join(HERE, "../../../target/release/examples/hmmrun")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--events", required=True, help="the skimmer's EVENTS=1 outputs, <recording>.txt")
    ap.add_argument("--out", required=True)
    ap.add_argument("--tmp", default="", help="for the channel files (default: OUT/tmp)")
    ap.add_argument("--hmmrun", default=HMMRUN)
    ap.add_argument("recordings", nargs="+", help=".sigmf-meta files")
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    for meta in a.recordings:
        name = os.path.basename(meta)[: -len(".sigmf-meta")]
        t_start = time.time()
        x, fs, centre, t0 = recording(meta)
        sigs = signals(os.path.join(a.events, name + ".txt"))
        chans = channels(x, fs, {k: (rf - centre, ta - PRE, tb + POST) for k, (rf, ta, tb) in sigs.items()})
        tmp = os.path.join(a.tmp or os.path.join(a.out, "tmp"), name)
        os.makedirs(tmp, exist_ok=True)
        files = {}
        for i, (sid, (rf, _, _)) in enumerate(sigs.items()):
            y, ta = chans[sid]
            y, df = recentre(y)
            path = os.path.join(tmp, f"{i}.cf32")
            y.astype("<c8").tofile(path)
            files[path] = (sid, (rf + df) / 1e3, t0 + ta)
        r = subprocess.run([a.hmmrun, *files], capture_output=True, text=True, check=True)
        nw = 0
        with open(os.path.join(a.out, name + ".jsonl"), "w") as out:
            for line in r.stdout.splitlines():
                w = json.loads(line)
                sid, khz, ts = files[w["file"]]
                out.write(json.dumps({"id": sid, "khz": round(khz, 3), "t": round(ts + w["t0"], 2),
                                      "word": w["word"], "conf": w["conf"], "cc": w["cc"]}) + "\n")
                nw += 1
        shutil.rmtree(tmp)
        print(f"{name}: {len(sigs)} signals, {nw} words, {time.time() - t_start:.0f} s", flush=True)


if __name__ == "__main__":
    main()
