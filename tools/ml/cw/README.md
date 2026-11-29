# Neural CW decoder: training

The neural CW decoder in `crates/cw/src/net.rs` (M8 item 7,
`doc/m8-browser-decoders.md` §5) is trained here, on synthetic CW made on
the fly. Nothing here is shipped; the trained weights are, as
`crates/cw/model/cwnet.bin` (f16, embedded in `cw.wasm`).

| file | what |
|---|---|
| `common.py` | alphabet, features, model (must match `net.rs` exactly) |
| `synth.py` | training data: text, keying (pauses between phrases as spaces), channel (QSB or auroral flutter from ionochannel, interference or a pile-up of close callers, impulse noise, white noise) |
| `train.py` | CTC training with a fixed validation set at four SNR bands, a pile-up set and a flutter set; `--eval` scores a checkpoint |
| `export.py` | `cwnet.bin` and `cwnet-ref.bin` (a reference input and output for `net.rs`'s test) |

Needs PyTorch (Arch: `python-pytorch-cuda`) and a GPU (CPU works, slowly). The channel (fading, multipath) comes from
[ionochannel](https://github.com/jeskko/ionochannel) at the commit pinned
in the workspace `Cargo.toml`: installed (`pip install
"ionochannel @ git+https://github.com/jeskko/ionochannel@<rev>"`) or a
checkout beside this repository (or at `IONOCHANNEL`).

```sh
cd tools/ml/cw
python3 train.py --steps 30000 --lr 1e-3 --out /tmp/cwrun   # ~40 min on an RTX 5070
# the weights shipped: run 2 (30k from scratch), then fine-tunes from it:
# --resume best.pt --steps 10000 --lr 5e-4 (pauses), --steps 20000 --lr 1e-3 (pile-ups),
# --steps 20000 --lr 1e-3 (auroral flutter)
python3 export.py /tmp/cwrun/best.pt ../../../crates/cw/model
cargo test -p web888-cw --release net                      # the Rust inference matches PyTorch
cargo run --release -p web888-cw --example cer             # classical vs neural
cargo run --release -p web888-cw --example spaces          # word spaces
cargo run --release -p web888-cw --example replay IQFILE   # a captured bin (words run together)
cargo run --release -p web888-cw --example pileup          # callers' calls read in pile-ups
cargo run --release -p web888-cw --example flutter         # fading and auroral flutter
```

The training synthesiser is independent of the Rust one
(`crates/cw/src/synth.rs`) that the comparison uses, so the network is
not scored on the generator it learnt from.

## Workstation decoder (teacher)

A bigger network (`teacher.py`: 3 M parameters, a bidirectional GRU, 9
STFT bins, 24 s windows) for decoding recordings offline on a GPU, with
a confidence for each word (its least certain character). It labels
real recordings; it never runs on the receiver.

| file | what |
|---|---|
| `teacher.py` | `train`, `eval`, `calib` (share of words right at each confidence), `run` (decode recordings) |
| `hmmlabel.py` | the same `run` with the classical HMM decoder (`crates/cw/src/hmm.rs`, the `hmmrun` example) on the same channels, the same output |
| `channels.py` | cuts every signal the browser's skimmer found (`replay` with `EVENTS=1`) out of a bin capture in one pass (block FFT channelizer, 500 S/s, carrier re-found and moved to 0 Hz) |

```sh
python3 teacher.py train --steps 30000 --out /tmp/teacher   # ~6 h on an RTX 5070 (CPU-bound synthesis)
python3 teacher.py calib /tmp/teacher/best.pt
python3 teacher.py run /tmp/teacher/best.pt --events EVENTS_DIR --out OUT CAPTURE.sigmf-meta ...
```

`run` writes one JSON line per word: signal id, RF kHz, UTC time, the
word, its confidence and the per-character confidences. An hour-long
60 kS/s capture (300-500 signals) takes ~3.5 min on the GPU.
