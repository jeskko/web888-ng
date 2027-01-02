# M2 web UI: implementation plan

Status: **done** (2026-10-22, released in v0.1.0; decisions in §10). M3
then replaced this plan's per-session audio and waterfall threads with a
shared DSP worker pool, and protocol version 1 (§4) with version 2
(`m3-multi-user.md` §4, §8); what follows is the M2 design as built.
Scope from `design.md` §11 M2:
web UI MVP in a browser for one user, with an exclusive waterfall,
SSB/AM/CW audio and tuning. Design decisions already made in `design.md` §7
(axum, separate `ui/` package in TypeScript, JSON control plus binary
frames, WebGL waterfall, AudioWorklet, PCM16 first) are not reopened here.

Done when: on the workstation, `web888d serve --backend iq` with the HackRF
(or a recording) gives a usable receiver in Chrome and Firefox: the
waterfall pans and zooms, click to tune, USB/LSB/CW/AM audio without
dropouts, an S-meter, and HPSDR keeps working at the same time. The same
binary and UI run in the image in the emulator (sim/model signals).

---

## 1. Process and threads

```mermaid
flowchart LR
  radio["Radio"] --> hw["hw thread"]
  hpsdr["hpsdr thread"] -- "HwCmd (mpsc)<br/>from its Control" --> hw
  sess["web session (tokio)"] -- "HwCmd (mpsc)" --> hw
  hw -- "Arc#lt;RxBlock#gt;<br/>bounded, try_send" --> hpsdr
  hw -- "Arc#lt;RxBlock#gt;" --> audio["audio thread"]
  hw -- "Arc#lt;WfBlock#gt;" --> wf["wf thread"]
  audio -- "AudioFrame" --> ws["ws task"]
  wf -- "WfFrame" --> ws
```

The frames go over tokio mpsc channels with `try_send`; drops are
counted. The tokio runtime (2 workers) runs axum HTTP(S), the static
files, the `/ws` sessions and `/api/status`.

* **hw thread** (existing `hw.rs`, extended). It stays the only owner of
  the `Radio`. Changes:
  * The command enum is now `HwCmd { Tune{ch,hz}, Atten{db}, WfStart{slot,hz,decim},
    WfStop{slot} }`. HPSDR's `Control` is translated at its sender, so the
    hpsdr crate does not depend on web888d.
  * RX fan-out: a list of subscribers (`SyncSender<Arc<RxBlock>>`), each
    fed with `try_send`, so a slow consumer loses blocks (counted per
    subscriber) and never stalls the others. `RxBlock { first_frame: u64,
    nch, iq: Vec<Iq32>, overload }` moves to `web888-radio`. `first_frame`
    lets consumers see gaps. The hpsdr crate switches to `Arc<RxBlock>`
    (a small change, and it drops a per-block copy).
  * WF: while a slot is active (continuous mode), `read_wf` runs in the same
    loop. Samples go out as `Arc<WfBlock { slot, gen, contiguous, iq: Vec<Iq16> }>`.
    `gen` increments on every `WfStart`, so the wf thread drops stale
    samples after a retune. `contiguous = false` marks a gap: always at the
    block boundaries on the stock driver (back-to-back one-shots), and after
    a drop. FFTs never span a gap.
  * PPS retune covers the active WF slot too (restart with the new NCO word).
* **audio thread**: one per web session in M2 (a pool comes with M3
  leases). DSP in §3.1.
* **wf thread**: one, serving slot 0. DSP in §3.2.
* **tokio**: `multi_thread` with 2 workers, below the DSP threads in
  priority. No sample processing happens on the runtime.

Channel assignment for M2: the web user gets **the last RX channel**
(`--web-rx` default `rx_channels - 1`, i.e. 11 on HF). HPSDR keeps
`0..max_rx` with `max_rx = min(7, rx_channels - 1)`. The hardware rate
stays at 48 kS/s, which HPSDR needs. The 24 kS/s default question
(`design.md` §13.1) waits for M3, when leases make the rate a policy.

Single user: a second `/ws` connection gets `{"type":"busy"}` and is
closed with code 1013. Taking over from the existing user is an M3
feature (it needs auth).

## 2. Radio API additions

`Caps` gains:

* `rf_range: RangeInclusive<f64>`: tunable range. HF is 0..=61.44 MHz, VHF
  depends on the variant, and iq is `centre ± 0.45·rate`. The UI's full view
  is this range.
* `wf_decim_min: u16`: 1 on hardware and sim, the input divisor on iq (16 at
  7.68 MS/s). Today iq refuses smaller values, but nothing advertises the
  limit.

## 3. DSP (new code in `crates/dsp`, unit-tested there)

### 3.1 Audio chain (48 kS/s → 12 kS/s)

```mermaid
flowchart TD
  rx["RxBlock: pick the channel,<br/>rx_to_c32"] --> dec["decimate ×4<br/>FIR, flat to ±5.5 kHz"]
  dec --> filt["channel filter at 12 kS/s<br/>OLS, design() with Droop::Rx,<br/>per mode"]
  filt --> dem["CW: shift by +pitch<br/>demod: SSB real part / AM"]
  dem --> agc["AGC, volume, to i16"]
  agc --> out["20 ms frames<br/>(240 samples) + RSSI"]
```

* The pre-decimation filter comes first: the sharp channel filter at 12 k
  needs about 4× fewer taps (and runs on 4× fewer samples) than at 48 k.
  `Droop::Rx` depends only on f, so `design()` works at 12 k unchanged.
* Modes and default passbands: USB 300..2700, LSB −2700..−300, CW ±250
  around the carrier with the pitch shift (default 700 Hz), AM ±5000. The
  UI sends `lo/hi`; edges are clamped to ±5 kHz (the pre-decimation filter
  is flat to 5.3 kHz, 160 taps). The channel filter's overlap-save FFT is
  sized for about 60 ms blocks (latency) rather than the default 150 ms.
  On a filter change, the new taps are designed on the audio thread
  (a few ms) and swapped in between blocks.
* Tuning: the hardware NCO is set to the dial frequency (the carrier). CW
  shifts in software only, as in `design.md` §5.1.
* **AGC** (an M2 minimum, refined in M3): a peak follower with
  1 ms attack, a hang time (SSB/CW 300 ms, AM 0) and then a 20 dB/s decay.
  It has a max gain and an "off + manual gain" setting. The RSSI is the
  channel power (dBFS) before AGC, averaged over the frame.
* Gaps: a jump in `first_frame` sets the next audio frame's gap flag
  (the UI counts these). The audio is not patched over.

### 3.2 Waterfall engine (Welch, as in `design.md` §5.2)

* Input: WF slot 0 continuous, `fs_wf = adc/decim`, span = `fs_wf`
  (complex).
* FFT size `N = max(1024, next_pow2(2·bins))`, ≤ 8192. Window:
  4-term Blackman-Harris. Hop: N/2.
* Per frame interval (1/fps): sum |X|² over all FFTs that fit, capped by a
  **budget** (FFTs per frame, `--wf-budget`, adaptive later). The engine
  streams with bounded memory: an FFT every `stride` samples, stride =
  max(N/2, samples in the previous line / budget), so above the budget the
  FFTs spread evenly over the interval instead of taking only the start.
* Narrow spans (fewer than N/2 new samples per interval): the hop shrinks
  so that each frame still has ≥ 1 FFT over the newest N samples (a
  sliding window). Frames never wait longer than 1/fps.
* Then: normalise (a full-scale sine reads 0 dBFS in any bin size), correct
  the WF CIC droop per bin (`wf_chain_mag`, precomputed per decim),
  fftshift, then merge to `bins` by **averaging power** (peak view is a
  UI option later), and quantise to u8 dB (§4.3).
* Test: the impulsive-noise criterion from `design.md` §5.2 (line-to-line
  spread within 0.3 dB of stationary noise). This is a dsp test with a
  synthetic 100 Hz-gated noise burst, not the `web888-pl` scene.
* Cost on the A9 (estimated here at 0.25 ms per 2048-point FFT) was
  measured in M3 at 0.41 ms, ~0.6 ms with window and accumulation: 20 fps
  × 30 FFTs is ~35 % of a core, so the default budget is 6 on 32-bit ARM
  (30 elsewhere). Samples between the budgeted FFTs are skipped
  unconverted. See `doc/m3-multi-user.md` §4.

## 4. WebSocket protocol (`/ws`, version 1)

Text frames carry JSON control (both directions); binary frames carry data
(server → client only). All binary fields are little endian. The Rust types
live in one module (`crates/web/src/proto.rs`) and the TypeScript mirror is
in `ui/src/proto.ts`. A round-trip test checks the JSON against fixtures in
`crates/web/tests/proto/` that both sides use.

### 4.1 Client → server

| type | fields | notes |
|---|---|---|
| `hello` | `proto: 1`, `codecs: ["pcm16"]` | first message |
| `tune` | `hz` | dial frequency; clamped to `rf_range` |
| `mode` | `mode: usb\|lsb\|cw\|am`, `lo?`, `hi?`, `pitch?` | passband relative to the dial |
| `audio` | `agc: {on, max_gain_db?}`, `gain_db?`, `mute?` | |
| `wf` | `center_hz`, `decim`, `bins`, `fps` | the server clamps and echoes the values it used |
| `ping` | `t` | the server answers `pong` (latency shown in the status bar) |

### 4.2 Server → client

| type | fields |
|---|---|
| `hello` | `proto`, `server` (version), `codec` (chosen), `audio_rate` (default), `audio_rates` (choosable), `radio: {backend, variant, adc_hz, rx_rate, rf_lo, rf_hi, wf_decim_min, wf_decim_max}`, `limits: {bins_max, fps_max}` |
| `state` | the full authoritative state after any change: `hz`, `mode`, `lo`, `hi`, `pitch`, `agc`, `gain_db`, `wf {center_hz, decim, bins, fps}` |
| `status` | 1 Hz: `adc_overloads`, `clock_ppm`, `audio_drops`, `wf_drops`, `hw_rate_ok` |
| `busy`, `error` | `msg` |

### 4.3 Binary frames

Audio (`kind = 1`), every 20 ms:

| off | type | field |
|---|---|---|
| 0 | u8 | kind = 1 |
| 1 | u8 | flags: bit0 ADC overload, bit1 gap before this frame |
| 2 | u16 | n samples |
| 4 | u32 | seq |
| 8 | u32 | sample rate |
| 12 | f32 | RSSI, dBFS |
| 16 | i16 × n | PCM16 mono |

Waterfall (`kind = 2`), one line:

| off | type | field |
|---|---|---|
| 0 | u8 | kind = 2 |
| 1 | u8 | flags: bit0 ADC overload, bit1 new `gen` (retune/zoom), bit2 stale (no new samples since the previous line; M3) |
| 2 | u16 | bins |
| 4 | u32 | seq |
| 8 | f64 | frequency of the first bin's centre (Hz) |
| 16 | f64 | bin width (Hz) |
| 24 | f32 | dB of value 0 (dBFS) |
| 28 | f32 | dB per step (160/255: −160..0 dBFS) |
| 32 | f64 | time, Unix ms (of the end of the interval) |
| 40 | u8 × bins | levels |

Every line carries its own frequency mapping, so the UI keeps history
aligned while panning and zooming (§5.2), and the UI colour range
(contrast) is applied client-side.

Bandwidth: audio 24 kB/s, WF 1024 bins × 20 fps ≈ 21 kB/s.

## 5. UI (`ui/`, TypeScript, GPL-3.0+)

### 5.1 Tooling

* `pnpm`: dev dependencies `typescript` and `esbuild`; the only runtime
  dependency is **Preact** (MIT, §10.2) for the controls (and, in M3, the
  admin/config pages). The waterfall, spectrum and worklet stay plain
  TypeScript. `pnpm build`
  runs `tsc --noEmit` and esbuild into `ui/dist/` (index.html, app.js,
  worklet.js, style.css; hashed names not needed). `pnpm dev` is esbuild
  watch.
* Tests: `node --test` on the pure modules (protocol parsing against the
  shared fixtures, frequency formatting/stepping, resampler).

### 5.2 Structure

```
ui/src/
  main.ts              boot, start overlay (AudioContext needs a click), layout
  proto.ts             message types, binary frame parsers
  net.ts               WebSocket, reconnect with backoff, ping
  state.ts             small observable store: radio, tuning, view
  view/waterfall.ts    WebGL2: R8 history texture (ring of lines × bins),
                       per-line (f0, df) in a float texture, colormap LUT,
                       contrast uniforms; scroll = ring offset
  view/spectrum.ts     Canvas 2D: latest line + slow average, peak hold
  view/scale.ts        frequency axis, passband overlay, tuning marker
  ctl/*.tsx are Preact components; view/ and audio/ are plain TS.
  ctl/freq.tsx         frequency display: per-digit wheel/keys, typed entry
  ctl/panel.tsx        mode, bandwidth, AGC/gain, volume/mute, zoom, contrast
  ctl/smeter.tsx       RSSI bar + dBFS readout, overload lamp
  audio/player.ts      AudioContext, worklet node, volume
  audio/worklet.ts     ring buffer + adaptive resampler 12k → context rate
```

Behaviour:

* The waterfall shader maps each screen pixel's frequency through **that
  line's** (f0, df). Old lines therefore stay in place when the view pans
  or zooms (they show blank outside their own span) instead of being
  smeared or cleared.
* Wheel on the waterfall: zoom around the cursor (power-of-two decimation
  steps, `wf_decim_min..max`). Drag: pan (WF NCO retune). Click: tune
  (snapped to 10 Hz, or 1 kHz in AM). Shift+wheel: tune step. Keyboard:
  arrows step, `u/l/c/a` select the mode.
* The URL hash keeps the frequency, mode and zoom (`#f=7074.0&m=usb&z=6`),
  so links reopen the same view.
* Audio: the worklet keeps a jitter buffer with a target of 150 ms. The
  resampling ratio is trimmed by a slow loop on the buffer fill (sound card
  vs. ADC clock drift). Underrun gives silence and a counter, never a
  replay. Linear interpolation first; a polyphase filter later if it is
  audible.
* Dark theme. The layout works down to a phone width, with the controls
  under the waterfall.

## 6. HTTP server (`crates/web`, crate `web888-web`)

* axum: `GET /` static from `--ui-dir` (default `/usr/share/web888d/ui`,
  `tower-http` ServeDir, gzip), `GET /ws`, `GET /api/status` (JSON, the
  same content as `status`).
* Listen: `--http 0.0.0.0:8073` (the stock server's port, so existing
  bookmarks and reverse proxies keep working). TLS on the same port
  (§10.1): the first bytes of a connection tell a TLS ClientHello from
  plain HTTP, so one port serves both. The certificate comes from
  `--tls-cert/--tls-key`, else a self-signed one generated on first start
  (rcgen, SANs: hostname, `localhost`, the interface addresses) and kept in
  `--state-dir` (default `/var/lib/web888d`). `--no-tls` serves plain only.
* Session: the tokio task holds the WS. Control goes from JSON to `HwCmd`
  (to the hw thread) or to a `SessionCmd` (to the audio and wf threads,
  over crossbeam channels). Data comes back through tokio mpsc.
* web888d wiring: `serve` starts hw, hpsdr, web (`--no-web` and
  `--no-hpsdr` to switch either off).
* Dependencies (all MIT/Apache, GPL-3.0-compatible): axum, tokio,
  tower-http, serde, serde_json, crossbeam-channel, tokio-rustls (ring
  provider; aws-lc-rs not needed) and rcgen.

## 7. Packaging

* web888d itself: new crates → regenerate `web888d-crates.inc` in the os
  recipe (as now).
* `ui/dist` into the image (question 3). Recommended: the server CI
  builds `web888d-ui-<version>.tar.gz` on `v*` tags (release + SHA256SUMS,
  like the hw bitstreams). A new os recipe `web888d-ui` fetches it by
  checksum into `/usr/share/web888d/ui`. Yocto then needs no Node, and dev
  images between tags can use a locally built tarball via
  `SRC_URI:append` in `local.conf`.

## 8. Development and test

* Workstation:
  `pnpm -C ui dev` plus `cargo run --release -p web888d --features soapy --
  serve --backend iq --iq soapy:driver=hackrf --iq-freq 8.6e6 ... --ui-dir ui/dist`,
  then `http://localhost:8073` (localhost counts as a secure context, so
  AudioWorklet works).
* The 3 s recording loops too often for UI work. Record about 60 s
  (≈ 920 MB cs8) with the same settings into `/data/iq`.
* Rust integration test (`crates/web/tests/session.rs`): sim backend
  (tone 7.0755 MHz at −40 dBFS) and a tokio-tungstenite client. Checks:
  `hello`, then tune 7.074 MHz USB → the audio's dominant tone is
  1500 ± 20 Hz, a WF line has its peak in the bin of 7.0755 MHz, and a
  second client gets `busy`. Runs in `cargo test --workspace`.
* Emulator: the image boots into web888d. Forward 8073 and check that the
  UI loads and the model's carriers appear in the waterfall (the model
  supports WF).

## 9. Steps (each ends in a commit)

| # | content | done when |
|---|---|---|
| 1 | hw loop: `HwCmd`, `RxBlock` fan-out, WF reading, `Caps` additions; hpsdr on `Arc<RxBlock>` | existing tests + p1probe against sim and iq unchanged |
| 2 | dsp: decimator, AGC, CW shift, Welch WF engine | unit tests incl. impulsive-noise criterion |
| 3 | `crates/web`: axum, proto, session, audio + wf threads; wiring in `serve` | session integration test passes |
| 4 | `ui/`: tooling, net/proto, waterfall + spectrum + scale, tuning | waterfall live from HackRF, pan/zoom/click |
| 5 | audio: worklet, modes/BW, AGC/gain, S-meter, URL state | listen to FT8/SSB/AM on 40 m with no dropouts over 10 min |
| 6 | TLS (per question 1), CI UI tarball, os recipe, README/design updates | image in the emulator serves the UI |

## 10. Decisions (reviewed 2026-10-22)

1. **TLS:** built-in, self-signed certificate for now (generated on first
   start, one browser warning per client); configured certificates and
   plain HTTP for a TLS-terminating proxy also work (§6).
2. **UI framework:** Preact, for the controls now and the admin/config
   pages in M3.
3. **Packaging:** CI tarball on `v*` tags + os recipe `web888d-ui` (§7).
4. **Port:** 8073 by default.

## 11. Listener tools (2026-11-17)

The receiver-parity items from `doc/feature-gap.md` §2.1-2.3 that live
in the page. All settings and memories are kept in the browser
(`localStorage`); nothing here costs the unit anything except the
custom AGC speed and the converter offset, which are server settings.

* **Palettes** (`ui/src/view/colormap.ts`): Default, Viridis, Heat,
  Phosphor, Grey, beside the waterfall's floor and top. Switching
  uploads a new 256-entry table to the shader; the history stays (it
  holds levels, not colours).
* **Peak hold** (`view/spectrum.ts`): the highest level each bin reached,
  drawn pink over the spectrum; ↺ clears it. It follows a pan like the
  average does, and starts afresh when the view's bin width changes.
* **Time marks** (`view/wfticks.ts`): UTC marks down the waterfall's left
  edge at round times (1 s to 6 h, chosen so marks stay ~40 px apart at
  the current line rate), from each line's server time.
* **PNG**: the spectrum and waterfall as they are, with the time marks
  and a caption (dial, mode, view, UTC, server), saved as
  `2026-11-17_091024_7066k_web888.png`.
* **Memories** (`ui/src/memories.ts`, the **Mem** button, key m): the
  dial with its mode and passband under an optional name; one per
  frequency and mode, sorted by frequency, at most 500. A click tunes
  (mode and passband in one request), ✕ forgets. Export/import as JSON
  (`{"web888_memories": 1, "memories": [...]}`); imports are checked
  entry by entry. On the phone: in More.
* **VFO A/B** (beside the dial, key v): A/B swaps the dial with the
  other VFO (frequency, mode, passband; the first swap copies), A=B
  copies the dial there.
* **Audio recording** (`ui/src/audiorec.ts`, **Rec**): the audio as it
  arrives (after the server's AGC, before the page's volume and
  pseudo-stereo) as a 16-bit WAV at the audio rate, 1 min to 1 h. *Skip
  silence* leaves out frames under -80 dBFS (squelch closed), so a long
  watch keeps only what was heard. A change of audio rate or to a
  stereo mode ends the file. The IQ recording (the bin's IQ,
  `doc/m8-browser-decoders.md` §7) is the other choice in the same
  **Rec** box (§22).
* **Key help** (key ?, or *keys* in the status bar): the keys and the
  mouse and touch gestures.
* **Custom AGC speed** (**C** beside F/M/S): the hang time (0-2 s on the
  slider, the protocol takes 0-5 s) and the decay (2-100 dB/s on a log
  slider, the protocol 1-200). Server: `agc_speed: "custom"` with
  `agc_hang_ms`, `agc_decay_db_s` in `audio` and `state`
  (`doc/m3-multi-user.md` §8). Kiwi clients keep their mapping of the
  decay time onto F/M/S. With the max gain (the Kiwi "threshold") this
  covers Kiwi's AGC controls but its slope.
* **Converter offset** (`[radio] freq_offset_hz`, a restart): every
  frequency the page shows is the receiver's own plus this (the dial, the
  scale, typed frequencies, lists, decoder panels, the title). The
  server sends it in `hello`'s `radio.freq_offset_hz` and adds it to the
  skimmers' spots, so PSKReporter, WSPRnet, MQTT, syslog and the map get
  frequencies on air; the page takes it off again to place spots on the
  scale. The URL's `#f=` stays the receiver's own. The frequency labels,
  the band ribbon and the phone's band picker are hidden while it is set
  (they are for frequencies on air). Kiwi and HPSDR clients see the
  receiver's own frequencies.

Checked with `ui/tools/cdp/listener.mjs` on the sim backend (every item
above; the offset with `freq_offset_hz = 116000000`: the dial and scale
at 144 MHz, 144300 typed tunes 28.3 MHz) and the phone layout
(`phone.mjs`).

## 12. The rest of receiver parity, access and the info page (2026-11-17)

* **IQ mode** (the **IQ** button, key i): the channel itself as stereo
  audio, I left and Q right, ±5 kHz around the dial (±10 kHz at
  24 kS/s). The protocol had the mode for Kiwi clients; the page now
  offers it. With the codec on Opus it comes as PCM (Opus and μ-law
  would bend I and Q apart; the button reads "Opus (PCM)"). **Rec** then
  saves an I/Q WAV (two channels) that SDR programs open. The
  pseudo-stereo is off in IQ.
* **Audio spectrum** (`ui/src/view/afspec.ts`, **AF** beside PNG): a side
  panel with the audio's spectrum (averaged) over its waterfall, in the
  waterfall's palette, the passband shaded; 512-point Hann blocks, half
  overlapping (~23 Hz a point, ~47 lines a second at 12 kS/s). Mono
  modes: 0 to half the rate; IQ: both sides of the dial. Lines are
  queued and drawn once an animation frame from a ring of pixel rows
  (drawing each line at once cost the page's thread so much that a fetch
  took 15 s in headless Chromium).
* **Doppler** (`ui/src/doppler.ts`, `ui/src/ctl/doppler.tsx`, in the
  Panels list where the receiver has wide IQ): one carrier's spectrum
  within ±50, ±20 or ±5 Hz against time, for what moves: the ionosphere's
  layers (fractions of a hertz), aircraft (slanting lines up to some tens
  of hertz away), an aurora's scatter (a cloud tens of hertz wide). The
  strongest steady line of the passband (4 x 32768 points averaged, 15 dB
  over the range's median) is mixed to 0 Hz out of the shared wide IQ and
  brought to ~117 S/s by two FIR stages (-70 dB outside), an hour of which
  is kept: span and time a line (1, 5, 15 s) change after the fact. Lines
  are averaged Blackman-Harris spectra of 256, 512 or 2048 samples. Below:
  the carrier to ~0.01 Hz (17 s), and the levels 5-40 Hz above and below it
  over the last minute with how far they mirror each other: AM's sound is
  alike on both sides (coherence near 1), scatter isn't. On a recording of
  the 19 m band (2026-11-15) that told a scatter cloud on 15310 kHz from
  sound on 15105 kHz. A wide stream is one an address, and costs ~1 Mbit/s;
  listening goes on in any mode.
* **ADC dither and PGA** (admin Status card, beside the attenuator;
  `[radio] adc_dither`, `adc_pga`, applied at once through the hw
  thread's `HwCmd::Adc`; the GPIO word's bits 6 and 7, driven by every
  bitstream). PGA: 1.5 V full scale instead of 2.25 V, ~3.5 dB more level
  (and overloads that much sooner).
* **Access** (`[limits]`, apply at once):
  * `blocked`: addresses or networks refused (web and Kiwi); the admin
    Sessions page's **Ban** adds the session's address and ends its
    sessions. Admins still get in.
  * `daily_minutes`: listening time per address and UTC day; when used
    up, new sessions are refused and a running one ends with a minute's
    notice (close code 4003, no reconnect). Ended sessions count; admins
    and `trusted` addresses aren't limited.
  * `max_sessions` (default 100, 0: none): sessions in all, web and
    Kiwi, waiting ones included; beyond it new ones get `busy` (Kiwi:
    `badp=5`). Admins aren't refused.
  * Per address means per IPv6 /64 (`per_ip`, `daily_minutes`, the
    login limit): one subscriber usually has the whole /64.
  * `open_channels`: with a listener password, visitors without it may
    use this many receivers at once (a lease class `guest` below `web`
    with this quota: beyond it they queue); the page connects them
    without the form, shows *visitor: log in* in the status bar and
    **Log in** in the queue banner; a login replaces the session. Kiwi
    clients without a password get in as guests too (`chan_no_pwd`
    says how many). `/api/auth` adds `open_channels`.
* **Info page** (**Info** in the header, or the page with `#info`;
  `/api/info`, `crates/web/src/info.rs`): the name and location (`[kiwi]
  name`, `location`), the station's callsign, locator and antenna, the
  owner's `[info] description` and `contact`, a photo, and the limits a
  listener meets in sentences. The admin's **Info page** tab uploads or
  removes the photo (JPEG, PNG or WebP by their first bytes, at most
  3 MB, kept beside the configuration file as `info-photo.*`).
* A refusal now keeps the server's reason on the page (the "busy" message
  was replaced by the generic "The receiver is in use." when the
  connection closed).

Checked with `ui/tools/cdp/access.mjs` on the sim backend (IQ and its
WAV, the AF panel, the info page, the admin's ADC switch, photo and Ban;
`GUEST=1`: two visitors and one open receiver, the second queues, logs
in and gets a receiver), and the server tests (`blocked_addresses_and_the_daily_limit`,
`guests_get_the_open_receivers_and_the_info_page`,
`adc_ban_and_the_info_photo`).


## 13. HF propagation forecasts (2026-11-17)

**Prop** in the header (or the page with `#propagation`) opens a panel
with VOACAP forecasts from a few regions to this receiver
(`crates/prop`, `crates/web/src/prop.rs`, `ui/src/ctl/prop.tsx`).

* **The engine** is [hfcast](https://github.com/jonathanmcsweet/hfcast-engine),
  a Rust port of VOACAP checked value by value against the Fortran
  (Apache-2.0; we depend on our fork `jeskko/hfcast-engine`, pinned to
  a commit, with the coefficient maps compiled in; `NOTICE-hfcast.md`).
  We evaluated it on 2026-11-17: its own checks pass against a gfortran
  build of voacapl; of 3,000 random inputs 2,941 matched exactly, 46
  differed where the Fortran itself changes with its compiler flags,
  about 12 by one in the last digit, and one (a user-supplied electron
  density profile, which we never send) panicked. Each engine run is
  inside `catch_unwind`; a failure is that region's error.
* **What it computes**: per region, the month's median for each UTC
  hour: the MUF, and for each band the reliability (the share of days a
  signal gets through) for three kinds of signal, SSB (48 dB in 1 Hz),
  CW (27) and FT8 (13), and the median SNR. The transmitter is
  `power_w` (100 W) with isotropic antennas at both ends, less 20 dB
  (`SHORT_DB`, since v0.27.0): real signals are that much weaker, measured
  on two receivers at 65° N (`m8-browser-decoders.md` §2.11). Above the
  path's MUF the reliability is lowered too, to 0.4 of itself from 1.2 times
  the MUF on (`above_muf`, same section). The receiver's
  man-made noise is `noise_dbw` (-150 dBW at 3 MHz, rural). One engine
  run per region and mode: 7 regions take 3.8 s on the receiver, in the
  blocking pool, once when an input changes (the month, the sunspot
  number, the locator, the settings; with Truecast, the day).
* **Offline or online**: the smoothed sunspot number is `[propagation]
  ssn` if set; else NOAA SWPC's predicted solar cycle
  (`predicted-solar-cycle.json`, fetched daily when `fetch` is on and
  kept in `[web] state_dir` as `propagation-ssn.json`, so a receiver that
  loses its network keeps the last table); else the table built into
  hfcast (to 2030, held at its end after). The planetary K index is
  fetched every 30 minutes and shown; from Kp 5 the panel warns that the
  forecast is too optimistic (VOACAP knows only quiet days). With
  `fetch = false` the server makes no connections for this; the URLs can
  point at a local copy.
* **Engines**: `engine = "voacap"` (the month's median, default) or
  `"truecast"` (hfcast's day-conditioned form: the month's number plus
  its fitted correction for the day of the year; validated only by its
  author).
* **The panel**: *All regions, now*: regions by bands at the current
  UTC hour, the reliability in each cell (0-100) and the MUF; a region's
  name opens *the day*: bands by the 24 UTC hours, with the MUF row. The
  mode buttons switch SSB/CW/FT8. A band's name tunes to it. The
  receiver's location is `[station] locator` (the board GPS fix's with
  `[gps] locator`).
* `GET /api/propagation` (a login where `/ws` needs one): `enabled`,
  `problem` (why there is no forecast), `fetch_errors`, `kp`, and
  `forecast` (`ssn`, `ssn_source` {kind: config, noaa, builtin}, `modes`,
  `bands`, `paths` with `muf`, `fot`, `luf[mode]`, `rel[mode][band][hour]`,
  `snr[band][hour]`), and `space` (§13.1).

### 13.1 Space weather (2026-12-26)

Below the forecast, what may upset it now, from NOAA SWPC's public files
(`crates/prop/src/space.rs` reads them, `crates/web/src/spacewx.rs`
fetches). Only worldwide data, so it works wherever the receiver is; the
layout and several ideas come from the author's `jeskko/wx`.

| what | file at `[propagation] space_url` | newer after |
|---|---|---|
| R, S, G scales now, three days' chances | `products/noaa-scales.json` | 5 min |
| solar flux, planetary A | `text/wwv.txt` | 30 min |
| Kp, the last day and up to three to come | `products/noaa-planetary-k-index-forecast.json` | 30 min |
| solar wind speed, Bz | `products/summary/solar-wind-*.json` | 5 min |
| X-ray class, the latest flare | `json/goes/primary/xray-flares-latest.json` | 5 min |
| absorption (D-RAP): the highest frequency losing 1 dB | `text/drap_global_frequencies.txt` | 5 min |
| aurora (OVATION): the chance overhead | `json/ovation_aurora_latest.json` (0.9 MB, 0.16 MB as sent) | 15 min |
| the F2 layer now (GloTEC, 2026-12-27): the highest usable frequency | `products/glotec/geojson_2d_urt/glotec_icao_*.geojson` (2.5 MB, sent as it is) | 30 min |

* **Aurora and absorption are grids over the Earth**, looked up at the receiver and
  along the great circle from each region. A region is marked when its path
  meets aurora of 50 % or more (on a quiet evening paths in the north
  reach 30 %), or absorption at 5 MHz or higher; bands
  below that frequency are striped. The forecast's figures don't change.
  How well the marks agree with real reception isn't measured.
* **The highest usable frequency now** (`crates/prop/src/iono.rs`), under the
  forecast's MUF. The forecast is the month's median day, and
  the K index says little about the F2 layer, which stays thin for days
  after a storm. GloTEC is NOAA's model of the electrons over the Earth,
  fed with GNSS measurements, every 10 minutes and there 25 minutes later.
  Where the signal turns (the path's middle; over 4000 km, 2000 km from
  each end, as VOACAP does) the peak density gives the critical frequency
  (8.98·10⁻⁶ √NmF2), and the secant law with the height the MUF. Of the
  two ends the weaker decides.
  * **Only where it was measured.** A cell without observations
    (`quality_flag` 0, two of three) shows the model's climatology, so it
    is left out; a place needs 4 measured cells of the 9 around it, whose
    mean is taken (one cell is noisy at night). About one map in sixteen has a patch of
    absurd cells (a layer below the ground), mostly over Scandinavia on
    winter nights, which drags its neighbours along: no figure within two
    cells of one. Where only one end was
    measured the figure is a limit, "≤9.1", shown when it is below the
    forecast's MUF. Over the oceans there is often none.
  * **It is below the forecast on most days**: the median of 32 maps
    (December 2026), six receivers and their paths is 0.81 of it. A part is
    the sunspot number: with 50 instead of NOAA's predicted 81 it is 0.92.
    So the gap itself says little; it is orange, and a sentence says so,
    when the weaker end has under 70 % of its usual electrons (the median
    of 30 days).
  * Checked: the MUF for 3000 km from an ionosonde's own density and height
    is that ionosonde's within 1 % (the median of 20); GloTEC's critical
    frequency was within 0.4 MHz of nearly all of Europe's ionosondes at one
    moment, 1 MHz high in Alaska and New England. Over 15 nights the figure
    for Europe followed the number of FT8 signals on 30 m only loosely
    (rank correlation 0.45). And it is no hard limit: with a sunspot number fitted to GloTEC,
    26-31 % of the WSPR receptions on 20 m at three receivers in the north
    were above VOACAP's MUF (7-9 % with the predicted number), and the
    forecast of receptions didn't get better on 20 m by it. The forecast's
    figures and the traffic lights don't follow it.
* **Fetched only while somebody looks.** The status bar ("SFI 96 · A 14 ·
  Kp 1.3", with R, S or G when one is up; a click opens the panel) asks
  `GET /api/spaceweather` every 5 minutes and needs the first two files,
  ~1.5 kB; the panel needs all. A request gets what there is at once, with
  `pending` while newer is fetched. Nothing measured over 3 hours ago is
  shown. Off with `[propagation] fetch`.
* NOAA's planetary A is of the day before, and its K is the Kp shown.

Checked with NOAA's files of 2026-12-26 (quiet) and with made-up ones of a
storm (R3, S2, G3), at 65° N and in New England, on desktop and phone
sizes.

Checked with `ui/tools/cdp/prop.mjs` on the sim backend at desktop and
phone sizes, and on the unit.

## 14. Licences view, drop-downs, two fixes (2026-11-17)

* **Licences and credits** (a button at the foot of the info box):
  web888d's licence and the three source repositories; the code it was
  ported from or written against (Kiwi protocol, ft8_lib, wsprd and
  Phil Karn's Fano decoder, jtty-cuf, JS8Call, dumphfdl's station table,
  opus1/libopus, hfcast/VOACAP) with authors and licences; the data
  (VOACAP's coefficients and their CCIR origin, EiBi, Natural Earth, NOAA
  SWPC, Spothole, our own band plans); and every third-party library in
  the build. That list is `crates/web/src/third-party.json` (the Rust
  crates web888d builds with for the device, from `cargo metadata`, and
  the page's npm packages), written by `scripts/third-party.py` and
  served at `GET /api/info/licences`; CI fails when it is out of date
  (`scripts/third-party.py --check`, in the ui job).
* **Drop-downs** (`ui/src/ctl/drop.tsx`): the passband, the codec and the
  audio rate are one button each in the header (the current choice and
  ▾) instead of a row of buttons; the phone's More sheet keeps the
  buttons. `cdp/codec.mjs`, `cw.mjs` and `sigid.mjs` open the drop-downs.
* **Waterfall time marks flickered**: their interval was chosen afresh
  every frame from the measured line rate, and near a step (5 s or
  10 s, say) it flipped between the two, moving every mark. Now the
  interval holds while the marks on it stay 3/4 to 3 times the minimum
  spacing apart (`pickInterval`).
* **The AF spectrum on SSB was overdriven**: its range started from the
  quietest fifth of all points, which on SSB are mostly the filter's
  stopband, ~60 dB under the noise. Now from the points in the passband
  (`noiseFloor`).

## 15. ADC overload events (2026-11-17)

`crates/web/src/ovl.rs`: each ADC overload is logged with its time,
length and severity and, with the channelizer bitstream, its cause.

* **Detection**: the FPGA counts ADC clocks with the overflow pin high;
  the hw loop now keeps those clocks (`HwStatus::overflow_clocks`) beside
  the blocks that had any, and the FPGA's peak-sample register
  (`adc_peak`, the largest |sample| over 2^24 clocks). An event is a run
  of overflowing blocks, ended by 1.5 s without one (cut at 60 s).
* **Cause** (with a `BinTap`): the monitor takes the full-band power
  lines (2048 bins of 30 kHz, 10 a second) and keeps a ~10 s per-bin
  average outside events. An event's lines, each bin at its highest,
  give the strongest bins, their rise over the average and their share
  of the power: *carrier* (one bin ≥ half the power), *broadband* (the
  median bin rose ≥ 3 dB: an impulse), *several* (the strongest three
  ≥ 60 %), else *spread* (many signals adding up). The strongest bin's
  frequency is interpolated between bins (±1-2 kHz).
* **Exact carrier frequency**: for a carrier, 0.35 s into the event the
  monitor bursts that bin (32768 samples at 60 kS/s through the tap) and
  finds the carrier in a Hann-windowed FFT, interpolated: to a fraction
  of a hertz, if it is still on and 20 dB above the bin's median.
* **Where it goes**: stderr/journal and the skimmers' log bus as source
  `adc` (a new `[syslog]`/`[mqtt]` event kind, `adc`; MQTT topic
  `<topic>/adc`), metrics (`adc_overflow_clocks_total`, `adc_peak_dbfs`),
  `GET /api/admin/ovl` (the last 100 events, the peak now) and the admin
  Status page's **ADC overloads** card.
* Limits: a power line averages 100 ms, so a burst of a few ms is
  diluted in it (the counter itself has the block's resolution); the ADC
  clips on the sum of everything, so "spread" is a real answer. A short
  burst's shape needs the ADC's own samples:
* **Samples** (2026-12-24, `[overload] samples`, off by default; needs
  web888-ng-hw's raw ADC capture, `docs/channelizer.md` §3.11 there):
  the FPGA keeps every ADC sample in a 4 MB ring until the overflow pin
  goes high, then 8.5 ms more; the hw loop copies the ring out in pieces
  (`HwCmd::Capture`), and the monitor keeps it as a WAV file
  (122.88 MHz, 16 bits, mono) in memory, the newest `keep` of them (the
  unit's writable partition is 26 MB). The event says how many samples were at full scale and over
  how many microseconds; the Status page links the file
  (`GET /api/admin/ovl/samples/<file>`). One in 30 s at most.

## 16. Privacy, reception notice, AI note, SBOM (2026-11-17)

What EU rules ask of a public receiver, as the project read them (not
legal advice): GDPR makes the owner of a receiver open to the public a
controller who has to tell listeners what is processed (Art. 13); the AI
Act asks nothing of the browser decoders' small networks (no
interaction, no synthetic media, not high-risk; free software), and the
Cyber Resilience Act doesn't reach free software supplied outside a
commercial activity (sellers of hardware with it are another matter).

* **Privacy** (a section of the info box, `ui/src/privacy.ts`): what
  web888d keeps about listeners, in sentences built from the settings
  (`/api/info` `privacy`): the IP address while connected (and per
  address for `per_ip`, the daily minutes until 00:00 UTC, blocked
  addresses in the settings), failed logins briefly, the login cookie
  (12 h), names shown to others, settings in the browser; nothing on
  disk but the block list, no analytics; a proxy's own logs when
  `trusted_proxies` is set; the outside services the receiver talks to
  (NOAA SWPC, Spothole, PSKReporter, WSPRnet, GitHub, the owner's log
  servers, as enabled), none told anything about listeners; and who to
  ask (`[info] contact`). The owner adds their own words in `[info]
  privacy`.
* **Reception notice** (`[info] reception_notice`, on by default) under
  "For listeners": what isn't meant for the public may be heard but not
  passed on or used.
* **AI** (Licences and credits): the CW decoder and the signal
  identifier are small neural networks that can be wrong; much of the
  code and documentation was written with an AI coding assistant
  (Anthropic's Claude) at the author's direction.
* **SBOM**: each release gets `web888d-vX.Y.Z.cdx.json` (CycloneDX 1.5,
  every library with its version, purl and licence), from
  `crates/web/src/third-party.json` by `scripts/third-party.py --sbom`.

## 17. Info in the status bar; the key help fits its box (2026-11-17)

* On the desktop, Info moved from the header to the status bar's right
  end: `info · keys · admin` (the link opens and closes the info box,
  `#info` as before). The phone layout keeps its Info button in the
  sheet.
* The key help overflowed its box: the global `td { white-space:
  nowrap }` kept the descriptions on one line, and the pointer gestures
  sat in `<kbd>`. Now the cells wrap, the gestures are plain words, the
  tables take the box's width, and the box scrolls when the window is
  short. `ui/tools/cdp/keys.mjs` measures it: before, 171 px out to the
  right at 1400×900; now nothing sticks out at 1400×900 or 1024×640.

## 18. ADC overload log: first day on the unit, fixes (2026-11-17)

The remote unit logged 10 events in 3 hours, all a single block:
* broadband impulses (the whole band up 3-21 dB, 54-6424 clocks over);
* "no single cause" or "several signals" for the smallest (3-99 clocks
  over), which named the band's usual strongest stations.

They come in pairs 4.8 minutes apart, the pairs about every 29 minutes.
Prometheus shows the same before this week's software (6 days, 382
overload minutes; the commonest gaps between them 5 and 28-34 minutes):
something near the antenna or on the mains cycles on for about 5 minutes
every half hour, and its switching spikes overload the ADC. Not our Kp
fetch (every 30 min, new on 11-17).

Fixes from what the log showed:
* **Peak**: it was the peak register read when the event closed, 1.5 s
  later: the band's usual peak (-15 to -20 dBFS), not the overload. Now
  the highest reading while the event is open (the register holds each
  ~137 ms window's peak for the next window; the monitor reads it every
  50 ms).
* **Brief**: when the band as a whole didn't rise (median under 3 dB)
  and no bin came within 20 dB of full scale, nothing in the 0.1 s
  power lines could have clipped the ADC: the event is "brief, a click
  or switching spike" instead of naming the usual strongest station.
  (A first version asked for no bin to rise by 3 dB; on the unit a
  fading medium-wave station's highest over the event's lines was
  above its average by more than that, so the spikes still read "no
  single cause".) With the peak fixed, the unit's events showed
  -0.0 dBFS.
* **Several** listed one signal twice (its skirt in the next bin): the
  three strongest are now distinct signals, bins next to one already
  taken skipped.
* A single block reads "N clocks over in one block" instead of "0.0 s".

## 19. The listener's Config box (2026-11-17)

The listener's own settings moved out of the header and footer into one
box (`ui/src/ctl/config.tsx`): the header's **Config** button, `#config`,
Escape or a click outside closes it. Sections:

* **You**: callsign or nickname (was the header's text field), "Share
  my frequency" (was the Shared/Private button);
* **Data**: the data saver (was Saver beside the codec);
* **Waterfall**: the colours and the time marks (were in the footer);
* **Labels**: the label sources, the band ribbon and the region (was
  the header's Labels popup).

Peak, PNG and AF stay in the footer (actions, not settings); the codec
stays in the header. The phone's More sheet shows the same settings
under Configuration. Checked in headless Chromium with
`ui/tools/cdp/config.mjs` (each setting takes effect and is stored; the
phone sheet doesn't scroll sideways); `codec.mjs`, `listener.mjs` and
`features.mjs` now reach the moved controls through the box.

## 20. Languages (2026-11-17)

The web UI, receiver and admin pages, is translatable; Finnish, Swedish
and German are the first translations.

* **Format**: gettext PO files in `ui/po/` (`web888d-ui.pot` the
  template, `xx.po` per language), so translators can use Poedit,
  Weblate, Lokalize or a text editor. `ui/po/README.md` is the guide for
  translators and developers; `ui/po/GLOSSARY.md` fixes the technical
  terms in each language.
* **Code**: the English text is the key (`src/i18n.ts`): `t()`, `tc()`
  with a context for words with two senses, `tn()` for plurals (the
  PO header's Plural-Forms, evaluated in the page), `tx()` for sentences
  with elements in them, `N_()` to mark constants. A `// i18n:` comment
  before a call reaches translators as a note (111 notes on the radio
  terms).
* **Tooling** (`ui/scripts/i18n.mjs`, no dependencies): `extract` (from
  the source; aliased imports of `t` are refused, since the scan looks
  for `t(`), `update` (new messages into each language, removed ones
  kept as `#~`), `new xx "Name"`, `compile` (build.mjs: `dist/i18n/xx.json`
  and `index.json`), `check` (CI: the template is current, placeholders
  kept, the header complete).
* **Page**: the browser's language when there is a catalogue, else
  English; Config → Language to choose. The catalogue is fetched before
  the first render (a missing one leaves English); components re-render
  on a change because t() reads a signal.
* **Left in English**: what the server sends (refusal reasons, notices,
  the config form's field help from the schema, and its section/field
  titles made from key names), the decoder workers' error messages, and
  decoded content. Texts put into signals when an event happens (a
  recording done, the connection note) keep the language they were made
  in until the next event.

## 21. Accessibility (2026-11-18)

An evaluation (code review, headless Chromium's accessibility tree and
contrast, a colour-blindness simulation of every colour scale), then the
fixes. Helpers in `src/a11y.ts`; check script `ui/tools/cdp/a11y.mjs`.

* **Screen readers and keyboard**:
  * the dial is a button (key **g** or Enter types a frequency); list
    rows (spots, memories, users, skimmers, CW signals, map stations)
    take Tab and Enter (`rowAction`);
  * toggles say whether they are on (`aria-pressed`), popup openers
    whether they are open (`aria-expanded`), admin tabs which is
    current; symbol buttons (◀ ▶ − + ↺ ⌖ ✕ ...) have names; sliders a
    name and their value in words (`aria-valuetext`: dB, dB/s, %);
  * dialogs (Keys, Config, Info, Prop, the phone's sheets) are modal:
    the focus moves in, Tab stays in, Escape closes, the focus returns,
    the page's shortcuts are quiet meanwhile (`useDialog`); popovers take
    the focus too (`usePopFocus`); a drop-down's choices take the arrow
    keys;
  * live regions: the connection state, the queue banner, errors
    (session ended, receiver busy, audio, login, decoders, admin saves);
    `announce()` speaks through a polite region;
  * the canvases have text roles; **near the dial** lists the closest
    frequency labels and other listeners as buttons (hidden until the
    keyboard is in it); the map has a station table; the propagation
    table's cells carry their percentage;
  * Config → Accessibility → **Read out decoded text** (off by default):
    new CW, RTTY, PSK and JS8 text spoken every 4 s (`ctl/speak.ts`);
  * admin settings fields are named by their labels and errors tied to
    them (`aria-invalid`, `aria-describedby`); every input has a name.
* **Colour**: the default waterfall palette's orange comes after its
  yellow, so strong signals look darker than medium ones, worst with
  red-green colour blindness. The owner preferred its look, so it stays
  the default and **Even brightness** is the same colours lighter at
  every step; a test checks every other palette for normal, protan,
  deutan and tritan vision. It and Viridis are labelled colour-blind
  safe. The map's band colours were chosen for
  colour blindness (neighbouring bands at least CIEDE2000 25 apart for
  every vision type, any two at least 6; before: 3) with a legend that
  filters by band. Active buttons have an underline, the OVL lamp turns
  dark text on red with "!" (3.0:1 before, 6.9:1 now), the user being
  listened to has an outlined marker, not only a yellow one.
* **Display**: a focus ring on everything (`:focus-visible`); text sizes
  in rem of a 14 px base that follows the browser's text size;
  `prefers-reduced-motion`, `prefers-contrast: more` and forced colours
  honoured; decoded text can be selected on phones.
* Measured after (sim backend, 1400×900): no unnamed control (one
  before), 60 Tab stops all with a focus ring (51, one without), all text
  AA, 22 toggles with a state (0), dialogs keep the focus.
* Not done: the frequency labels' kind colours on the spectrum (the kind
  is also in the label's tooltip and the near-dial list's text); a
  screen-reader test with NVDA/JAWS/VoiceOver by a real user.

## 22. Fewer buttons in the bars (2026-11-25)

Controls that were a row of buttons each are one button that opens a box
(`ui/src/ctl/pop.tsx`: above the button in the footer, under it in the
header; a click elsewhere or Escape closes it, the arrow keys inside
move sliders, not the dial):

* **Noise** (footer): NB, NR, NN and the notch, one row each with its
  strength and value (a strength slider is greyed while its switch is
  off); under NN the model choice and **Gen** (voice). The button names
  what is on ("NR NN"), lit while anything is. SQL stays in the bar.
* **WF** (footer): the waterfall's colour range, Auto and the floor and
  top sliders with their values; the button shows "auto" or the range.
* **Rec** (header): audio or IQ (when the server has bins) in one box,
  the choice kept in the browser; a running recording shows its time
  beside the button, and the other kind can start meanwhile.
* **Stream** (header, "Opus · 12k"): the codec and the audio rate,
  each with its explanation, in one box (the two drop-downs of §14).
* **Panels** (header): everything that opens beside the waterfall,
  checkboxes in one list: Spots, Map, AF (the audio spectrum, from the
  footer) and, under a rule, the browser decoders (the Decoders list
  before), and Signal labels (every signal in the view named on the
  spectrum, `doc/m8-browser-decoders.md` §5.5). The button names what
  is open while that is 12 characters or fewer ("Map AF"), else how
  many ("Panels 3"). `cdp/lib.mjs`'s `decoder()` turns any of them
  on or off; `map.mjs` and `access.mjs` use it for the map and AF.
* The tuning step's automatic choice reads "auto" (the step it picks is
  in the tooltip), so the selector is narrower.
* The phone's More sheet lays the same controls out inline.
* **High-DPI screens** (2x and more): the header and footer at 86 %,
  the header's gaps 10 px and the S-meter's bar 96 px, so the header is
  one row on a 14" MacBook Pro (1512 px wide at its default scaling) in
  English, Finnish, Swedish and German (Finnish, the longest, needs
  ~1490 px); the waterfall and the panels keep their size, so clicks
  on them map as before. At 1x nothing changes (1400 px: two rows).

Fix: at close zoom, the passband shown under the pointer (the "ghost")
reached past the right edge of the waterfall and the view got a
horizontal scroll bar. The pane now clips it (`overflow: hidden`).

Fix: the FT8 panel showed a translator's note ("// i18n: Deep = ...")
as text: a `//` comment among JSX children is text; now `{/* */}`.

**Auto colour range damped** (`AutoRange` in `ui/src/view/range.ts`):
the floor came from each line's 20th percentile through a 0.1-a-line
average, so the colours wandered all the time (in a test with ±1.5 dB
jitter and 5 % outlier lines: over 3.7 dB at 2.5 dB/s). Now the median
of the last 2 s, smoothed over 4 s, and the colours hold until that is
3 dB off, then glide there: the same test holds still, a real 6 dB rise
is followed in ~6 s, a jump of over 10 dB (another band) in under 1 s,
and a zoom starts afresh. On the unit: one 1 dB change in 60 s.

Tests: `cdp/nn.mjs` opens the Noise box and prints the button's label
and whether the strength slider is enabled; `iqrec.mjs`, `listener.mjs`,
`access.mjs` and `codec.mjs` open the Rec and stream boxes.

## 23. Twin passband tuning (2026-11-26)

The passband button in the header is a popup now: the presets (**Width**),
and Icom-style twin PBT. **PBT 1** moves the passband's lower edge,
**PBT 2** its upper edge (in frequency, as on the waterfall: in LSB too),
**Shift** both together (IF shift); ±2 kHz in 10 Hz steps, the wheel
moves 50 Hz, a double-click puts one back to 0, **Clear** all. The
button shows the width as it is, lit while PBT is in use.

* The offsets sit on a base passband: the preset picked (a preset pick
  keeps them, as Icom's PBT stays across filter changes) or the passband
  in use at the first turn. A mode change, or a passband set exactly (a
  decoder's, a band plan's, `setPassband`), clears them. Edges are kept
  as the server keeps them (`fmt.ts` `pbtEdges`: within 5 kHz of the dial
  at 12 kS/s, at least 50 Hz wide).
* Browser only, no protocol change: the `mode` request's `lo`/`hi`. While
  a knob turns, a request goes at most every 80 ms; the last always goes.
* Server: a passband change used to build a new channel filter with an
  empty history (a gap and a click each time). The filter's length
  depends only on the mode's transition width, so within a mode
  `OverlapSave::set_taps` now keeps the history and fades from the old
  response to the new over one block (about 60 ms at 12 kS/s); another
  length (a mode with other transitions) still builds anew. Tests:
  `overlap_save_set_taps_keeps_history`, `overlap_save_set_taps_no_glitch`.
* Mobile: the presets and the sliders in More → Passband; the dock's
  width button cycles the presets with PBT kept.
* Checked on the unit (`ui/tools/cdp/pbt.mjs`): each knob, Shift, a fast
  sweep (the last value wins), a preset under PBT, Clear, a mode change;
  the header still fits in every language (fi 1464 of 1512 px).
