# M6 channelizer: server side

Status: **steps 1-6 done** (2026-10-29): web888d serves the web UI,
the skimmers and HPSDR from the bins, and draws the waterfall from them,
on the iq backend and on the unit's channelizer bitstream. The bitstream
side is `hw/docs/channelizer.md` in web888-ng-hw. Since then the per-user
tuner (32 receivers, 64 since hw v0.7.0) and the zoom engine moved most of
this work into the FPGA: §6 has the measurements in order, each true for
its date. The newest: 61 listeners at once without a gap in the audio
(2026-12-24, server v0.25.0).

Done when:

* web888d on the iq backend in bins mode serves the web UI, HPSDR and the
  skimmers from bins, with the same audio quality as today (the float
  model's comparison, `hw/docs/channelizer.md` §3.1, §3.3).
* More users than RX channels today: the limit is CPU, the 64 bins a
  frame the hardware sends, and two users in one bin cost one bin.
* The waterfall needs no WF slots: the full band from the power line,
  zoomed views from the bins they cover.

---

## 1. Picture

```mermaid
flowchart TD
  src["bin source<br/>(hardware: DMA rings; iq backend: PfbComplex)"]
  src -->|"selected bins, 60 kS/s each"| fan["bin fan-out<br/>(hw thread)"]
  src -->|"power line, 2048 bins"| wf["full-band waterfall"]
  fan --> u1["user: PfbChannel<br/>shift, AudioChain at 60 kS/s"]
  fan --> sk["skimmer: PfbChannel"]
  fan --> hp["HPSDR: shift, 60 → 48 kS/s"]
  fan --> zf["zoom view: per-bin FFTs,<br/>the middle 30 kHz of each, side by side"]
  leases["bin leases<br/>(refcounts; the mask)"] -.-> src
```

## 2. The bin source

The hardware and the iq backend both give, per 60 kS/s frame, the
selected bins in ascending order, and, every N frames, the power of all
bins (`hw/docs/channelizer.md` §3.7). One trait, in `web888-radio`:

* `caps()`: bin spacing (30 kHz), frame rate (60 kHz), bin count, the
  frequency of bin 0, the most bins a frame (64).
* `set_bins(&[usize]) -> gen`: the selection, taking effect at a frame
  boundary; frames carry the gen they used.
* `read(&mut frames)`: the frames since the last call (gen, frame count,
  `Iq32` per selected bin, scaled like RX samples: a full-scale sine
  reads `RX_SINE_FULL_SCALE`).
* `set_power(frames_per_line)`, `read_power(&mut line) -> Option<u32>`:
  a power line (f32 per bin, |X|² summed), its line number.

The iq backend's bank: `PfbComplex` with M = rate / 30 kHz (256 at 7.68
MS/s), so bins are 30 kHz apart at 60 kS/s as on the hardware; bin k is
`center + k·30 kHz` (k ≥ M/2: below the centre). Its power line covers
the input's band instead of 0–61 MHz.

## 3. Users, skimmers, HPSDR on bins

**First step taken (2026-10-29): bins behind the `Radio` trait.**
`web888_dsp::binrx::BinRx` wraps any `BinRadio` as a radio with N
*virtual* RX channels (`[radio] bins = N`, `--bins N`; automatic with the
channelizer bitstream, 32 then). A tuned channel takes the bin its
frequency falls in (refcounted: the selection is the bins in use), is
shifted from the bin centre to 0 Hz and resampled from 60 kS/s to the RX
rate (8/r2: 4/5 at r2 10, polyphase, 70 dB, one phase schedule for all
channels so RX frames stay whole). The hw thread, the lease manager, the
web sessions, the skimmers and HPSDR run unchanged; the channel count is
a setting, not the bitstream's. Against an RX channel on the same
recording (`crates/iq/examples/binscompare.rs`): coherence 1.00000, the
residual −74.5 dB within ±3 kHz (−66 dB within ±12 kHz), the level
within 0.15 dB.

**At 60 kS/s (2026-10-29).** web888d runs bins mode with the RX rate
equal to the bins' frame rate (r2 8: 60 kS/s), where `BinRx` passes the
shifted bin through without a resampler: the plan below, the
`AudioChain` straight at 60 kS/s, decimating by 5. HPSDR resamples its
receivers to 48 kS/s (`web888_dsp::resample`, 4/5, the same polyphase
filter). The chain's decimator is now sized for the passband (edge +
300 Hz in 500 Hz steps: SSB and CW a quarter of the taps; AM as
before), and bins mode corrects no CIC droop (there is none). On the
A9, a USB listener costs 3.2 % of a core instead of 5.4 % (`BinRx` 0.98
% per channel, marginal, instead of 2.35 %; the chain 2.2 % at 60 kS/s
instead of 3.0 % at 48), and stock mode's USB chain halves (1.5 %).

* **Leases**: a receiver is a dial and a passband; it needs the bin its
  passband sits in (the nearest centre: the channel is within ±15 kHz of
  it, flat to ±21 kHz). Bins are refcounted; the selection is the bins
  with a count. The 64-bin limit replaces the RX channel count; the
  queue and listen-along stay as they are (`m3-multi-user.md` §2.3).
* **Per user**: `PfbChannel` (shift by the offset from the bin centre,
  `AudioChain` at 60 kS/s, decimating by 5). On the DSP pool, as today.
* **HPSDR**: its receivers want 48 kS/s: shift, then a 4/5 resampler
  (polyphase, 80 dB).
* **Skimmers**: an FT8 band is 3 kHz: one bin, shared with any user in
  it.

## 4. Waterfall

* **Full band**: the power line, 2048 bins of 30 kHz (iq backend: its
  band), any line rate. Views wider than 64 bins (1.92 MHz) use it,
  resampled to the view's pixels.
* **Zoomed views** (up to 64 bins): each bin's stream through an FFT,
  the middle 30 kHz of each (the bins overlap 2×, so the middles tile
  the band), side by side. The view's bins are leased like a user's,
  at a lower priority (a view gives its bins up to receivers; it then
  falls back to the power line).
* The WF scheduler's slots and time-sharing go away for this backend;
  the stock-driver backend keeps them.

**Done (2026-10-29)** as above: `crates/web/src/binview.rs`
(`BinViewJob`, one per shared view, on the DSP pool) through `BinRx`'s
tap (`BinTap`: frames and power lines handed to other threads by
`Arc`, no copy and no FFT on the hw thread). Zoom up to 33 bins (960
kHz); a view's bins are selected after the RX channels' as far as the
frame has room, and a bin left out shows the power line's level. Each
bin's FFT is sized so its bins are no wider than the display's, and its
budget is the view's (the sum of the per-bin FFT lengths equals one
full view's FFT). In bins mode even views inside a session's channel
come from the bins: the channel is clean only within ±21 kHz of its
bin's centre. Checked in headless Chromium on the iq backend: spans
3.84 MHz to 15 kHz, no seam at the bin edges; unit tests: a tone on a
bin edge at its level once, a missing bin at the power line's level, the
power line averaged.

**Dragging and wide views (2026-10-29).** A view whose only session
drags or zooms it moves with the session instead of starting over: it
keeps the FFTs of the bins it still covers and runs one bin more on
each side (`TAP_BINS` 19), so a bin coming into view has its spectrum
at hand; while bins new to it fill, it holds its lines (at most 250 ms)
rather than draw the power line's flat level there. The UI's spectrum
average follows a moved view instead of restarting. Wide views (more
than 17 bins: 960 kHz and up) still have only the power line's 30 kHz:
the UI draws bins wider than 3 pixels interpolated between their
centres (spectrum and waterfall shader) instead of as blocks. That is
smoother, not finer; finer needs more bins read or bins read in turns.

**960 kHz zooms (2026-10-30).** Measured on the unit: each bin read costs
the hw thread 1.05 % of a core (0.63 % in the driver's cache invalidate
and copy, 0.46 % parsing), memory-bound: the A9 copies about 230 MB/s
(`memcpy`), 150 MB/s element-wise, and a bin's 480 kB/s goes through
about five passes. A view's FFTs fed from the frames cost about 9 %
whatever its span (`examples/bench` with `ZOOM_FRAMES`: 19 bins of
128 points 9.0 %, 35 of 64 9.2 %). So views up to 33 bins (960 kHz) are
zoomed (`ZOOM_BINS`) and the tap may add 40 bins (`TAP_BINS`: one 960
kHz view, or two 480 kHz); a view's bins are wanted from its centre
out, and a bin left out shows the power line interpolated towards its
neighbours' (the detail in the middle, smooth edges).

**Cheaper bins (plan, 2026-10-30).** A bin's samples pass the CPU about
five times: the driver's cache invalidate and `copy_to_user` from the
ring, the parser reading that copy and writing frame runs, the
consumers reading the runs. Two steps:

1. **Views read their bins in bursts** (done, below): a view needs
   `n x (budget + 1) / 2` frames a line (its FFTs at half overlap), not
   every frame: at 20 lines/s with the A9's budget of 6, a 480 kHz view
   768 frames of 3000 (26 %), a 960 kHz view 384 (13 %). After each line
   it asks the tap for its bins for that many frames (`TapHandle::burst`);
   `BinRx` selects them on its next read (every 5 ms), counts the frames
   read with them and drops them when done. Frames before the selection
   takes effect don't carry the bins and cost nothing; a burst overshoots
   by at most one read (300 frames). Channels' bins stay selected. This
   also makes wider detailed views possible later (bins in turns past
   the 64 a frame). **On the unit** (cadd14d, 2026-10-30, per-thread CPU
   over 20 s, one headless view): a 960 kHz view +6.6 % of a core on the
   hw thread and +10.2 % on the pool, a 480 kHz view +5.1 % and +10.8 %;
   before the bursts a 480 kHz view took +19.3 % and about +21 %.
   **Bins in turns** (2026-10-30): a burst wider than the frames' room
   goes in groups (`TAP_BINS` at a time after the channels', a group
   after the other); a burst still going when the view asks again goes
   on (a wide view's groups all get their turn). Views up to 257 bins
   (7.68 MHz) are zoomed, with FFTs down to 8 points (7.5 kHz, a 1024-pixel
   7.68 MHz view's own bins); while the pool sheds load only views up to
   33 bins (960 kHz) are, the wider ones draw the power line. Each group
   is read for at least one hw read (300 frames), so a wide view costs
   about 0.1 % of a core a bin on the hw thread.

**Load test on the unit (2026-10-30, 6c3c8fd).** `webload --views
distinct --zoom 512`: N sessions, each its own USB receiver (dials 25
kHz apart on 40 m) and its own 240 kHz view, the ten FT8 skimmers
running, the owner listening as one more session:

| sessions | audio S/s | gaps a session | wf lines/s | hw / pool / web / skim (% of a core) |
|---|---|---|---|---|
| 8 | 11 981-12 038 | 0-1 | 20 | 29 / 88 / 26 / 55 |
| 10 | 12 096-12 154 | 5-8 | 20 | 28 / 90 / 27 / 22 |
| 12 (60 s) | 11 984-12 044 | 0-8 | 16-19 | 24 / 81 / 32 / 64 |
| 16 (60 s) | 11 948-12 068 | 7-8 | 11-14 | 22 / 82 / 31 / 66 |

The gaps don't grow with the run (16 sessions: 7-8 in 25 s and in 60 s):
they come as the sessions connect at once; the owner heard a gap only
then, and steady audio at 17 sessions. From 12 sessions the pool sheds
the views' rate (16: 11-14 lines/s) and the audio stays whole. The cost
is the skimmers' (SCHED_IDLE): 60-130 FT8 decodes a slot before, 20-104
during the runs and six of about 25 slots with none.

Again with the skimmers shedding bands (fd24d3b, `doc/m4-skimmers.md`
§4), 16 clients for 3 minutes: audio 11 980-12 021 S/s, 10-14 gaps a
client, views 10-11 lines/s; the decoders shed 14, 18, 21 and 24.9 MHz
and kept the six busy bands (about 65 % of a core). (The pool shedding
by its workers' CPU time instead of wall time, tried in a5f872d: views
at 20 lines/s, the box saturated, 35-120 gaps a client: reverted.)
32 clients for a minute: 31 got a receiver (the skimmers yielded theirs,
`skimmers_yield`), audio 11 600-11 750 S/s with 13-21 gaps, views
1.8-4.6 lines/s, the CPU 152 % of 200 % (web thread 45 %): the service
stayed up.

**Profile at 32 clients (0b37894, 2026-10-30).** No sampling profiler on
the unit (perf would need a foreign binary); measured from `/proc` and
the metrics instead:

* **Steady state is fine.** With the first 15 s left out (`webload
  --warmup 15`): the 31 clients with a receiver 11 988-12 000 S/s, no
  gaps. The workers lose RX blocks only at the start (in one run 30 in
  the first 20 s, none after): 32 sessions set up their jobs on two
  workers at once, and some wait for a receiver until the skimmers
  yield theirs. The "audio drops" `webload` shows are mostly these (the
  session counts its worker's lost blocks).
* **Not the network:** the unit's TCP send queues stay at most 1500
  bytes a connection; RTT 17 ms.
* **Not CPU, not locks:** the system is 65 % of 200 % idle (user 90,
  sys 28, softirq 9); each worker waits only on its own queue's futex;
  unpinned workers (`WEB888_POOL_PIN=0`) did the same as pinned.
* **The views' rate is the pool's shedding:** a worker's busy wall time
  (preemption included) passes 70 % although it uses about 40 % of a
  core, so the views drop to 2-3 lines/s. Shedding by CPU time instead
  saturated the box at 16 clients (a5f872d). So the pool now sheds by
  how far a worker is behind (RX blocks waiting: more than 32, half the
  queue, about 160 ms, or a block lost raises the level at most every
  250 ms; a second with never more than 16 waiting, 2 s after the last
  raise, 10 s after a lost block, lowers it; 8 and 2 kept the views at 4 lines/s with 16
  clients: a round drawing many views' lines leaves 10 or so waiting;
  metric `pool_backlog_blocks`), a worker admits one new job a round,
  and FFT plans are shared process-wide (`dsp::fft_plan`), so a crowd of
  new sessions costs less and doesn't stall a worker.
  On the unit (123aec4, 240 kHz views, the skimmers on): 16 clients
  11 972-11 990 S/s, 1.1 gaps a client in a minute, views 17.5 lines/s
  (by wall time: 10-11); 32 clients, all with a receiver, steady state
  11 982-12 002 S/s, no gaps, views 5.9 lines/s (2.5); counting the start,
  7.6 gaps a client, as the 32 connect. Shedding at 8/2 blocks kept the
  views at 4.3 lines/s with 16 clients; without the 10 s hold after a
  lost block, 32 clients lost blocks in steady state.
2. **The ring mapped into web888d** (driver): `mmap` of the bins ring
   (cached, read-only) and an ioctl that invalidates the new part and
   returns the write position, and one that releases what was parsed
   (lap detection as now). The parser reads the ring in place (a frame
   across the end copied) and the `copy_to_user` pass goes: for every
   bin, the channels' and skimmers' too, an estimated 0.2-0.3 % of a
   core each. The old ioctls stay (an old web888d on a new driver works);
   the unit needs the module reloaded (service stopped).

## 5. Steps (each ends in a commit)

| # | content | done when |
|---|---|---|
| 1 | the bin-source trait; the iq backend's bank behind it | unit tests: a tone in the right bin at the right level, selection switching by gen, the power line equal to the bins' summed power |
| 2 | the iq backend in bins mode (`--backend iq --bins`): the hw thread reads frames and fans them out | a bench: frames per second, CPU, on a recording. **Bank side done**: `IqConfig::bins`, `BinRadio for IqRadio`; `examples/binsbench`: 4.0x real time at 7.68 MS/s on the workstation (0 bins), 3.2x with 64 selected and power lines (one core; the bank's branch sums dominate) |
| 3 | bin leases; users and skimmers on `PfbChannel` | the M3 load test (13 sessions) on bins; skimmer decodes on a recording as many as on RX channels. **First form done** (§3: `BinRx`, virtual RX channels from bins; the bins channel equals the RX channel to −74.5 dB within ±3 kHz). Load test on the workstation (iq backend, `bins = 32`, the 60 s recording looped): **24 sessions, each its own receiver** (dials 25 kHz apart over 21 bins, mixed views): 12 012 S/s audio each, no gaps or drops, waterfalls 20 lines/s; 66 % of a core with the software bank. **On the unit** (2026-10-29, the channelizer bitstream, `bins = 16`): RX 47 976 frames/s (48 000 due); FT8 on bins 211 spots in the first 4 slots (40 m + 20 m, as the RX-channel receiver that morning); 14 web sessions + the 2 skimmers on all 16 channels: 12 000 S/s each, no gaps or drops, no FT8 slot dropped (416 spots in 8), both cores busy. `BinRx` cost 3.1 % of an A9 core per tuned channel (`examples/binrxbench`), so 16 channels was the hw thread's practical limit; since §3's 60 kS/s path, 0.98 % (marginal), and a USB listener 3.2 % in all instead of 5.4 %. (A first run lost 15 % of the frames: idle channels were filtered too; fixed.) |
| 4 | waterfall from the power line and per-bin zoom | browser check; zoomed view seamless across bin edges. **Done** (§4): spans 3.84 MHz to 15 kHz in headless Chromium, no seams; webload 14 sessions (mixed views; and 14 distinct 480 kHz zooms): audio 12 000 S/s each, no gaps, 20 fresh lines/s |
| 5 | HPSDR at 48 kS/s from bins | `p1probe` against the server. **Done**: 48 kS/s, no sequence gaps, the in-band tones as on RX channels (within 0.2 dB); since the 60 kS/s change, resampled in the HPSDR server (test `two_receivers_from_60k_blocks`: tones within 0.02 dB). The band edges differ: §6 |
| 6 | the channelizer bitstream's driver (`/dev/mem` + a reserved DMA window, or a small kernel module) | on the test unit (`hw/docs/channelizer.md` §5). **Driver side done** (2026-10-29): the open `web888-sdr` driver's `ZSDR_PFB_*` ioctls (the units now run it under web888-ng-os, so the driver allocates the rings itself), `BinRadio` for `ZynqsdrRadio` with the channelizer signature (`crates/zynqsdr/src/pfb.rs`: the ring parsers; tests against a fake driver). Not yet on hardware |

## 6. Open

* **HPSDR's 48 kHz from one bin**: the bin is flat to ±21 kHz around
  its centre and the dial may be 15 kHz off it, so of the 48 kHz a
  receiver sends, only what is within both ±18 kHz of the dial and ±21
  kHz of the bin's centre is clean; the rest of one edge is folded
  (p1probe on the recording: components at ±21-23 kHz up to 14 dB
  above the RX channel's). Decoding and listening are unaffected; a
  panadapter shows it. A clean 48 kHz would take the two or three bins
  the window covers, crossed over (2-3x the per-channel work).
* **The frames' cost per frame**: a `BinFrame` (and a `Vec`) per 60 kHz
  frame on the hw thread; binrxbench's fixed part is ~11-14 % of an A9
  core. A block of frames in one allocation would save most of it.
* **The unit at `bins = 32` (2026-10-29, 6f1082b): no capacity gain
  yet.** Idle it works (RX 60k frames/s, FT8 as before, full-band
  waterfall 0-61 MHz from the power line, zooms seamless), but under
  load it holds fewer sessions than the 10:11 run (r2 10, no
  waterfall): 14 mixed-view sessions already starve the hw thread (RX
  25-52k frames/s); 14 on one shared full view are clean at 0 % idle.
  Per thread at 14 mixed: hw thread 63 % (30 % idle with 32 channels
  configured), pool 108 %, web 20 %, 19 % system time. The causes, in
  likely order: the zoom views' bins fill the selection to 64 (the
  driver's PFB_READ copy alone was 31 % of a core at 64 bins), the
  per-frame `BinFrame` allocation and parse, the RX blocks carrying all
  32 channels at 60 kS/s, and the zooms' FFTs on the pool.
  **Then (5f36186):** frames in runs (`BinFrames`, one allocation per
  run) and the ring parsed in place: the parser on the A9 25 % -> 10 %
  of a core at 16 bins, 66 % -> 37 % at 64 (`zynqsdr/examples/pfbbench`);
  views' bins capped at 17 in total. RX blocks' width hardly matters (16
  jobs: 5.9 % of 32 channels, 5.5 % of 16), left as is. On the unit: hw
  thread idle 21 % (30), **10 mixed-view sessions + 2 skimmers clean**,
  14 nearly (11 200 S/s of 12 000; RX 54-57k frames/s). The A9's two
  cores are full there: hw thread 65 %, pool 81 %, web 23 %, FT8 decode
  38 %. More users in bins mode need work off the CPU: the per-user
  fine tuner in the FPGA (bin, shift, decimate to 12 kS/s for up to 64
  users: 1-2 DSP48, ~2 BRAM36; removes `BinRx` and the chain's
  decimator, and most of the bins read), then zoom spectra in the FPGA.
* **The bins tuner (2026-10-29): done, on the unit.** The FPGA's
  `pfb_tune` (`hw/docs/channelizer.md` §3.8) turns and decimates 32
  users' bins to 12 kS/s and hands them to the stock RX ring; web888d
  takes its users as the RX channels (`BinRx::tap_only`: the bins only
  for the waterfall). On the unit: the hw thread 12 % idle (21 % with the
  bins on the CPU); **20 mixed-view sessions + 2 FT8 skimmers clean**
  (10 before), 30 on one shared view clean, 30 mixed nearly (the cores
  full: the pool's audio and waterfalls, 93 %, and the web threads, 43
  %). Next limits: the waterfall's FFTs (the zooms) and the web tasks.
  Measured on the A9 at 12 kS/s (`examples/bench`, `R2=40`): a zoom view
  (17 bins, 128-point FFTs at 20 fps) 0.74 % of a core, a USB chain 1.35
  % (3.4 % with NB, NR and squelch). Zoom spectra in the FPGA would save
  at most ~22 % of one core at 30 zoomed sessions, and the device has no
  room left for them (LUT 87.5 %, BRAM 56.5/60): not pursued. The web
  threads (43 % at 30 sessions) are the larger share. HPSDR from the tuner
  is 12 kS/s resampled to 48 (±6 kHz of content). The bitstream run met
  timing only against the real clock (+0.22 ns); since hw c9401b0 it
  meets the build's 0.4 ns guardband too (WNS +0.058 ns, as the stock
  HF build), not yet run on the unit.

* **What a distinct zoomed view costs (2026-11-11, the unit, v0.8.0,
  hw a6e1f68).** `webload`, 8 sessions for 75 s, each its own USB
  receiver (dials 25 kHz apart on 40 m), the ten FT8 skimmers running
  (SCHED_IDLE; they shed bands under the load); CPU per thread over 60 s,
  % of a core; audio 11 994-12 003 S/s, no gaps, 20 fresh lines/s in
  all three:

  | views | pool | hw thread | web |
  |---|---|---|---|
  | none (no sessions) | 11.1 | 12.9 | 0.1 |
  | the shared full view | 35.1 | 21.1 | 17.0 |
  | 480 kHz each (`--zoom 256`) | 88.4 | 31.4 | 21.1 |
  | 240 kHz each (`--zoom 512`) | 104.3 | 25.7 | 21.1 |

  A session with the shared view costs about 3 % on the pool, 1 % on the
  hw thread and 2 % on the web threads; **its own zoomed view adds 7-9 %
  on the pool**, 0.6-1.3 % on the hw thread and 0.5 % on the web
  threads: two to three times the session's audio. (These views overlap,
  the dials being 25 kHz apart, so they share bins; views on separate
  bands cost the hw thread more: +5 to 7 % measured for one on
  2026-10-30.) The earlier estimate for spectra in the FPGA (about 22 %
  of a core at 30 zoomed sessions, from the bench's 0.74 % a view) was
  low by an order of magnitude: at 16 distinct views the pool alone
  spends over a core on them. The device now has the room (hw
  `docs/channelizer.md` §3.8: LUT 65 %, BRAM 54.5 of 60, 15 DSP free).
  **Designed** (hw `docs/channelizer.md` §3.9, not built): the PL takes
  jobs (bins, FFT length) and returns each job's power spectrum on the
  power ring; a view sums its jobs' spectra instead of running FFTs on
  bursts of bins. This side's part is its step 2: the job interface, the
  iq backend's software engine, views on jobs, the scheduler, and a
  bench of what a view then costs.
  **This side done (2026-11-11)**, against a software engine:
  * the job interface on `BinRadio` (`zoom_caps`, `submit_zoom`,
    `read_zoom`; `ZoomJob`, `ZoomResult` in `web888-radio`); a result is
    the windowed FFT's power with the window's peak 1 and a full-scale
    sine 1, so dividing by (Σw)² gives `WfEngine`'s levels (tests: equal
    within 0.1 dB on a tone and on noise);
  * the iq backend's engine (`crates/iq/src/zoom.rs`) with the PL's
    limits: a 16-deep queue, 4096 samples in two contexts, a job n
    frames from a frame's start;
  * `BinTap` hands out the 64 tags, queues the views' jobs, submits them
    on the hw thread as the source has room and passes each result to
    its view (no FFT, no copy there);
  * a zoomed view with n ≤ 2048 on an engine plans jobs instead of
    bursts (`dsp::zoom`: runs of bins, two jobs a spectrum above 4096
    samples or 256 bins), sums a line's spectra, takes dB and rebins as
    before; a moved view just plans again. Shift 3, 4 for a bin the
    power line shows above −6 dBFS, one more after a saturated result;
  * the scheduler shares 48 000 RAM-frames a second (80 % of the work
    RAM's time): 480 kHz views at 1024 points and 20 lines/s get 4
    spectra a line at 4 views, 2 at 8, 1 at 16; 32 views take n one step
    lower (64) with 2;
  * the power ring's parser assembles type 3 chunks into results (a job
    with a lost chunk dropped, the power line untouched);
  * the zynqsdr backend offers the engine where `ZSDR_PFB_ZOOM_INFO`
    reports a queue (an older driver: bursts as before), submits through
    `ZSDR_PFB_ZOOM` and keeps the power stream on once it has had jobs
    (2026-11-11; tested against a fake driver, not yet run on hardware);
  * `[radio] zoom_engine` (default on), `--no-zoom-engine`.

  **What a view then costs.** On the A9 (the unit, `examples/bench`,
  `ZOOM_FRAMES=1`): a 480 kHz view on jobs, 3 spectra a line at 20
  lines/s, **0.83 % of a core**, against 8.3 % for the same view's FFTs
  fed by frames (19 bins of 128 points, budget 6) and 8.9 % for a 960
  kHz one. On the workstation (iq backend, 8 sessions with distinct 480
  kHz views, audio 12 008 S/s, no gaps, 20 lines/s either way): the
  pool 4.3 % of a core with the engine, 11.8 % without (the software
  engine's own FFTs run on the hw thread there).

  **On the unit with the PL's engine (2026-11-11, af628da, hw CI
  43068822343).** The table above again, the views from jobs; the ten
  FT8 skimmers running, 75 s each, CPU per thread over 60 s (% of a
  core); audio 11 994-12 002 S/s, no gaps, 20 fresh lines/s in every
  run:

  | sessions, views | pool | hw thread | web | before (CPU FFTs) |
  |---|---|---|---|---|
  | 8, 480 kHz each | 36.7 | 17.1 | 17.8 | 88.4 / 31.4 / 21.1 |
  | 8, 240 kHz each | 35.4 | 15.6 | 18.0 | 104.3 / 25.7 / 21.1 |
  | 16, 480 kHz each | 59.7 | 17.7 | 34.3 | 99.1 / 33.8 / 33.5, views shed to 16.7 lines/s, 15 gaps |

  Eight sessions with their own zoomed views now cost what eight on the
  shared full view do (35.1 / 21.1 / 17.0), and the skimmers kept their
  bands. The view itself is right: a 480 kHz view's lines averaged over
  20 s (`webload` with `WEBLOAD_DUMP`), engine against CPU FFTs
  (`--no-zoom-engine`): median difference 0.04-0.18 dB, the floor −97.1
  against −97.2 dB, the same carriers at the same points.

  **Wider views on the engine (2026-11-11, 763999b).** Tried: views of
  up to 1025 bins (15.36 and 30.72 MHz) on jobs of 8-point FFTs (three
  and five jobs a spectrum; 7.5 kHz points) instead of the power line.
  Eight sessions, each its own view around 20 MHz, as above:

  | views | pool | hw thread | web | floor's line-to-line sd |
  |---|---|---|---|---|
  | 15.36 MHz, power line (af628da) | 36.2 | 15.7 | 21.8 | 0.25 dB |
  | 15.36 MHz, engine, 6 spectra a line | 78.8 | 25.6 | 21.0 | 1.9 dB |
  | 15.36 MHz, engine, 4 a line | 61.0 | 22.6 | 19.6 | 2.3 dB |
  | 30.72 MHz, power line (af628da) | 41.6 | 15.3 | 21.6 | 0.27 dB |
  | 30.72 MHz, engine, 6 a line | 118.8 | 28.8 | 19.6 | 1.8 dB; 21 audio gaps, 17.8 lines/s |
  | 30.72 MHz, engine, 2 a line | 80.1 | 21.7 | 19.6 | 3.0 dB |

  (sd: the median over a view's display bins of each one's standard
  deviation over 20 s of lines, `webload`'s dump.) The engine has the
  time (a spectrum is 8 frames), the CPU pays: such a view costs the
  pool 3 to 5 % of a core and the hw thread 1 %, where one on the power
  line costs next to nothing, and it is grainy: a spectrum is 8 frames
  of the 3000 a line has, and the power line averages them all. What it
  gains is 15 kHz display bins at 15.36 MHz (the power line: 30 kHz
  stretched). Kept, with a line's sum capped at 8400 points (four
  spectra a line at 15.36 MHz, two at 30.72) and only for a display
  finer than the bins: 15.36 MHz, and 30.72 MHz on 2048 points; 30.72
  MHz on 1024 points stays on the power line. Whether the sharper,
  grainier wide view is the better one is a matter of taste: `ZOOM_BINS`
  as the limit again (`ENGINE_BINS` = 257) turns it off.

* The 64-bin limit against zoomed views: a 1.92 MHz view takes all 64.
  Views may need a cap (say 16 bins: 480 kHz) or to use the power line
  sooner.
* The driver for step 6: settled by running our own OS and driver (the
  stock module's buffers couldn't serve another layout).

## 7. VHF (2026-11-12; airband, APRS and a 2 m repeater received 2026-12-03)

The VHF input by undersampling, with the channelizer built for it
(web888-ng-hw `docs/channelizer.md` §3.10: `websdr_pfb_vhf.bit`, a
98.304 MHz ADC clock, 24 kHz bins at 48 kS/s, the tuner ÷4 to 12 kS/s).

* **Configuration**: `[radio] band = "vhf"` (or `--band vhf`). web888d
  programs the Si5351 to 98.304 MHz (unless `si5351_adc` says another
  clock) before the bitstream loads, keeps the RF switch on the VHF path
  (`MODE_SET`, whatever the front end asks), and tunes 98.304..147.456
  MHz. `bitstream = "channelizer"` takes the image's channelizer for the
  band, `standard` its tuned bitstream (`websdr_vhf.bit`, 13 RX: the
  same mapping works there, RX at 48 kS/s), `auto` (the default) the
  channelizer when the image has it (from server v0.13.0; before, `auto`
  meant `standard`).
* **Back to HF**: U-Boot sets 122.88 MHz only at boot. web888d notes the
  clock it programmed in `/run/web888/adc-clock`; an HF start finding
  another clock there programs 122.88 MHz again. An HF start without the
  note leaves the clock alone, as before.
* **Mapping** (`ZynqConfig::nyquist_zone`, even zones only: an odd one is
  mirrored): RF = zone/2 · fs + baseband, with the PPS-corrected fs, in
  the RX and WF NCO words, the tuner's words and `BinCaps::first_hz`.
  `Caps::rf_range` is the zone, so the web UI, Kiwi's `freq_offset` and
  HPSDR see RF frequencies.
* **Checks**: the channelizer's signature carries its clock plan
  (`channelizer_clock`); web888d refuses a channelizer whose clock isn't
  the one programmed (the tuner's rate would not be 12 kS/s). Skimmer
  bands outside the range aren't run (logged once): on VHF an HF dial
  would be another frequency, and its spots would be wrong.
* **NBFM** (`demod::Fm`, mode `nbfm`, Kiwi's `nbfm`): a quadrature
  discriminator, 5 kHz deviation reads 0.5, a DC blocker, 300 Hz
  de-emphasis (unity at 1 kHz); no AGC of its own (the UI's AGC switch
  works as for SSB), the squelch for the gaps. ±5 kHz
  at 12 kS/s, as a KiwiSDR does: 5 kHz deviation's peaks (Carson ±8
  kHz) are clipped, 2.5 kHz (12.5 kHz channels) fits. UI: an FM button
  (key f), steps of 12.5 kHz; the band picker offers the bands in the
  radio's range (Air 118-137 MHz in AM, 2 m in FM).
* **End to end** (a synthetic recording, the iq backend at 145.4 MHz in
  bins mode, a WebSocket client): NBFM at 145.5 MHz (1 kHz, 2.5 kHz
  deviation) gives the tone with its 2nd harmonic 62 dB down; AM at
  145.3 MHz its 400 Hz tone.
* **On the unit** (2026-11-12, `--band vhf`, VHF connector open; hw
  `docs/channelizer.md` §3.10): the clock, the bitstream and the RF
  switch as planned, RX 12 035 frames/s, the HF skimmers not run, channels
  at -107 dBFS of noise, the zoom engine on 24 kHz bins; back to HF by a
  service restart (122.88 MHz again). A first try failed cleanly: the
  driver takes only `RX_START` 40 for the tuner, so web888d sends 40 at
  either clock.
* **Open**: real VHF signals; the VHF input's filter and level; whether 25 kHz
  channels' NBFM needs a wider audio chain (24 kS/s) to be clean.
