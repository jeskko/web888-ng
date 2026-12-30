# Development

## Building and testing

```sh
cargo test --workspace
```

The web UI (`ui/`: TypeScript and Preact, built with esbuild) needs Node 24 and
pnpm:

```sh
scripts/build-wasm.sh                    # the browser decoders (Rust's wasm32 target, or podman)
scripts/build-xaac.sh                    # optional: DRM's sound (libxaac, in podman or docker; NOTICE-libxaac.md)
cd ui && pnpm install && pnpm build      # -> ui/dist (pnpm dev: rebuild on change)
```

* **For the Web-888**, CI builds a static `armv7-unknown-linux-musleabihf`
  binary. Benches and tools for it without a local toolchain:
  `scripts/cross-armv7.sh`.
* **UI checks** in headless Chromium, muted (receiver, login, admin pages, idle
  limit, layout): [`ui/tools/cdp/`](../ui/tools/cdp/README.md).
* **Load test:**
  `cargo run --release -p web888-web --example webload -- ws://HOST:8073/ws`.

The listener protocol is version 3, and version 2 clients are still served
([api.md](api.md)).

## Running without a Web-888

### Real signals: a HackRF or a recording

`--backend iq` feeds web888d from a wideband IQ stream instead of the
Web-888's ADC: the same channel structure as the FPGA (NCO, CIC chains, rates,
levels, overrun accounting), but only within the input's band.

```sh
# live (needs libSoapySDR): 40 m + 30 m around 8.6 MHz
cargo run --release -p web888d --features soapy -- serve --backend iq \
  --iq soapy:driver=hackrf --iq-freq 8.6e6 --iq-bw 7e6 \
  --iq-gain LNA=16 --iq-gain VGA=20 --iq-gain AMP=0 \
  --ui-dir ui/dist --state-dir /tmp/web888d

# record, then replay (looping) without the device
hackrf_transfer -r hf.cs8 -f 8600000 -s 7680000 -b 7000000 -l 16 -g 20 -a 0 -n 230400000
cargo run --release -p web888d -- serve --backend iq --iq file:hf.cs8 --iq-freq 8.6e6 --iq-loop \
  --ui-dir ui/dist --state-dir /tmp/web888d
```

Then open `https://localhost:8073` (or `http://localhost:8073`). The same in
the configuration file:

```toml
[radio]
backend = "iq"
[radio.iq]
source = "soapy:driver=hackrf"
freq = 8.6e6
gains = { LNA = 16, VGA = 20, AMP = 0 }
[web]
tls = "off"
```

* **Input rate:** 122.88 MHz / 8, 16, ... 7.68 MS/s gives channels within
  ±3.46 MHz of the centre; 15.36 MS/s covers 40 to 20 m at twice the CPU.
* **Formats:** `.cs8` (hackrf_transfer), `.cs16`, `.cf32`.
* **Overload:** on an HF antenna keep the HackRF's amplifier off. Input samples
  at full scale count as ADC overflows (HPSDR's overload bit, `hw_stats`).
* **CPU:** about 6 % of one core per active channel at 7.68 MS/s
  (`cargo run --release -p web888-iq --example bench 7`).

### A simulated radio

One channel of a made-up RF scene, to the speakers:

```sh
cargo run --release -p web888d -- sim --tone 7.0755e6:-40 --noise --tune 7.074e6 --mode usb \
  | aplay -t raw -f FLOAT_LE -r 24000 -c 1
```

### The virtual Web-888

web888-ng-hw's QEMU model (`emu/`) runs the stock firmware against an FPGA
model. Boot it, fetch the binary in the guest from an HTTP server on the host
(`wget http://10.0.2.2:PORT/web888d`), run `web888d serve`, and probe
`127.0.0.1:1024` (UDP forwarded). Tones arrive at the model's levels, and
web888d reads the full 48 kS/s.

### Checking a running server

`p1probe` is a small HPSDR client: it tunes receivers, streams for a few
seconds and prints rate, sequence gaps and the strongest tones per receiver.

```sh
cargo run --release -p web888-hpsdr --example p1probe -- UNIT:1024 --secs 5 7074000 14074000
```

## The crates

The daemon and the radio:

| crate | content |
|---|---|
| `web888d` | the daemon: `serve` (radio, HPSDR, web UI), `sim` (one channel to stdout), `passwd` |
| `config` | the configuration file: every option, defaults, validation |
| `radio` | `Radio` trait, sample types, channel math (NCO words, rates, CIC response) |
| `zynqsdr` | backend for the Web-888's kernel driver (`/dev/zynqsdr`), bitstream loading |
| `iq` | backend fed by real signals: wideband IQ from an SDR (SoapySDR, e.g. HackRF) or a recording, channelized like the FPGA |
| `sim` | simulated Web-888: RF scene and a real channel model (NCO quantisation, clock error, CIC response, aliasing, noise), real-time or free-running, ring overrun and PPS |
| `hw` | the hardware thread: owns the radio, fans RX and waterfall blocks out to HPSDR and web sessions, time-shares waterfall slots |
| `core` | what clients share: RX channel leases, the DSP pool, the waterfall scheduler |
| `dsp`, `fft` | filters (Kaiser FIR, droop-compensated channel design, overlap-save), shifter, demodulators; FFTs |
| `clock` | the decoders' `Instant`, also in WebAssembly |

Clients and services:

| crate | content |
|---|---|
| `web` | HTTPS/HTTP on one port, WebSocket sessions (audio and waterfall), the KiwiSDR protocol (`src/kiwi/`, feature `kiwi`) |
| `hpsdr` | OpenHPSDR Protocol 1 receive server (discovery, up to 7 receivers, 48 kS/s) |
| `skim` | skimmers: band jobs, decoder threads, the spot bus, PSKReporter, WSPRnet, syslog, MQTT |
| `markers` | frequency labels and band plans |
| `prop` | HF propagation forecasts (hfcast, VOACAP) |
| `gps` | the board's GPS: NMEA, PPS, time samples to chrony |
| `tdoa` | TDoA engine: GPS-timed IQ of several receivers onto one grid, pair correlations, peaks, a map and fixes with their extents |

Decoders. Those the browser runs have a `-wasm` crate beside them
(`digi-wasm`: FT8, FT4, FT2, LQ8 and WSPR):

| crate | content |
|---|---|
| `ftx` | FT8, FT4, FT2 and LQ8 |
| `wspr` | WSPR-2 (a port of wsprd) |
| `jtty` | JTTY, a 4-GFSK keyboard mode (a port of jtty-cuf, MIT) |
| `js8`, `cw`, `psk`, `fsk`, `hfdl`, `ale`, `vara`, `ax25`, `pactor`, `dgps`, `timecode`, `rade` | JS8, CW, PSK, RTTY/NAVTEX/DSC, HFDL, ALE, VARA and packet stations, PACTOR calls, DGPS beacons, time stations, FreeDV (RADE V2) |
| `img` | HF fax and SSTV |
| `sigid`, `nr` | the signal identifier; neural noise reduction (small networks, trained in `tools/ml`) |

`ui/` is the web UI: a WebGL2 waterfall, audio in an AudioWorklet, decoders in
Web Workers.
