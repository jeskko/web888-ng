// SPDX-License-Identifier: GPL-3.0-or-later
//! The hardware thread: sole owner of the `Radio`. Applies control commands,
//! reads RX frames and waterfall samples and fans them out to subscribers,
//! and runs the PPS clock loop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::{Duration, Instant};
use web888_radio::clock::{AdcClock, ClockSource};
use web888_radio::*;

pub mod wf;
pub use wf::{Rotation, WfView};

/// Commands for the hw thread, from any consumer (HPSDR, web sessions).
pub enum HwCmd {
    Tune {
        ch: usize,
        hz: f64,
    },
    /// The same by the ADC clock's nominal rate: its error, corrected in
    /// the other channels, stays in this one (what measures the clock).
    TuneNominal {
        ch: usize,
        hz: f64,
    },
    /// Channel `ch` is free (`Radio::idle_rx`).
    IdleRx {
        ch: usize,
    },
    Atten {
        db: f32,
    },
    /// The ADC's dither and PGA (`FrontEnd::dither`, `pga`).
    Adc {
        dither: bool,
        pga: bool,
    },
    /// What WF slot `slot` captures: nothing, one view continuously, or
    /// several in turn as one-shot blocks (`wf::Rotation`). A view kept
    /// from the previous plan of a continuous slot isn't restarted.
    WfPlan {
        slot: usize,
        views: Vec<WfView>,
    },
    SubscribeRx(Subscriber<RxBlock>),
    SubscribeWf(Subscriber<WfBlock>),
    /// The ADC clock's error (ppm, + fast) by a reference other than the
    /// PPS (the time-code stations' carriers), or none: withdrawn
    /// (`AdcClock::reference`).
    ClockRef {
        ppm: Option<f64>,
    },
    /// The ADC's own samples around its next overflow, once, to this
    /// channel (`Radio::capture_arm`), which closes if there is no such
    /// thing; or none: the one armed called off.
    Capture(Option<std::sync::mpsc::SyncSender<RawCapture>>),
}

/// The ADC's samples around an overflow ([`HwCmd::Capture`]).
#[derive(Clone, Debug)]
pub struct RawCapture {
    /// In order, full scale ±32768, `rate` a second.
    pub samples: Vec<i16>,
    pub rate: f64,
    /// The sample that triggered: an index, and its UTC (s; by the system
    /// clock, a fraction of a millisecond off).
    pub trigger: usize,
    pub utc: f64,
}

/// Samples a capture keeps after its trigger: half its ring.
pub const CAPTURE_POST: usize = 1 << 20;
/// A finished capture is copied out in pieces of this many samples, one a
/// round of the loop (~0.5 ms each): the streams' rings don't wait.
const CAPTURE_PIECE: usize = 1 << 16;
const CAPTURE_POLL: Duration = Duration::from_millis(50);

/// The capture asked for.
struct Capturing {
    to: std::sync::mpsc::SyncSender<RawCapture>,
    polled: Instant,
    /// Done: what it says, and its samples so far.
    out: Option<(web888_radio::CaptureStatus, RawCapture)>,
}

impl Capturing {
    /// A round of the loop; false once it is over.
    fn step(&mut self, radio: &mut dyn Radio) -> Result<bool> {
        let Some((st, raw)) = &mut self.out else {
            if self.polled.elapsed() < CAPTURE_POLL {
                return Ok(true);
            }
            self.polled = Instant::now();
            let st = radio.capture_status()?;
            if !st.done {
                return Ok(true);
            }
            if st.broken || st.after >= st.len {
                radio.capture_arm(CAPTURE_POST)?;
                return Ok(true);
            }
            let rate = radio.adc_hz();
            let now = unix_now();
            let ago = radio.sample_counter().map_or(0, |c| {
                c.saturating_sub(st.end_sample - (st.after as u64).min(st.end_sample))
            });
            let raw = RawCapture {
                samples: Vec::with_capacity(st.len),
                rate,
                trigger: st.len - 1 - st.after,
                utc: now - ago as f64 / rate,
            };
            self.out = Some((st, raw));
            return Ok(true);
        };
        let have = raw.samples.len();
        let n = CAPTURE_PIECE.min(st.len - have);
        raw.samples.resize(have + n, 0);
        let got = radio.capture_read((st.start + have) % st.ring, &mut raw.samples[have..])?;
        raw.samples.truncate(have + got);
        if raw.samples.len() < st.len && got > 0 {
            return Ok(true);
        }
        radio.capture_off()?;
        if let Some((_, raw)) = self.out.take() {
            // a reader that isn't there or hasn't taken the last: dropped
            let _ = self.to.try_send(raw);
        }
        Ok(false)
    }
}

/// `HwStatus::clock_source`'s code for `s`.
fn source_code(s: ClockSource) -> u8 {
    match s {
        ClockSource::Nominal => 0,
        ClockSource::Pps => 1,
        ClockSource::Reference => 2,
    }
}

/// A consumer's end of the fan-out: a bounded queue that loses blocks
/// (counted) instead of stalling the hw thread. It is dropped from the
/// fan-out when its receiver goes away.
pub struct Subscriber<T> {
    tx: SyncSender<Arc<T>>,
    dropped: Arc<AtomicU64>,
    /// Blocks queued for it (its receiver counts what it took: the
    /// difference is how far behind it is).
    sent: Arc<AtomicU64>,
}

impl<T> Subscriber<T> {
    /// A subscriber queueing up to `depth` blocks, its receiver and its
    /// drop counter.
    pub fn new(depth: usize) -> (Self, Receiver<Arc<T>>, Arc<AtomicU64>) {
        let (tx, rx) = sync_channel(depth);
        let dropped = Arc::new(AtomicU64::new(0));
        (
            Subscriber {
                tx,
                dropped: dropped.clone(),
                sent: Arc::new(AtomicU64::new(0)),
            },
            rx,
            dropped,
        )
    }

    /// The count of blocks queued for this subscriber.
    pub fn sent(&self) -> Arc<AtomicU64> {
        self.sent.clone()
    }
}

/// Hands each block to every subscriber.
pub struct Fanout<T> {
    subs: Vec<Subscriber<T>>,
}

impl<T> Default for Fanout<T> {
    fn default() -> Self {
        Fanout { subs: Vec::new() }
    }
}

impl<T> Fanout<T> {
    pub fn add(&mut self, s: Subscriber<T>) {
        self.subs.push(s);
    }

    pub fn send(&mut self, block: T) {
        if self.subs.is_empty() {
            return;
        }
        let b = Arc::new(block);
        self.subs.retain(|s| match s.tx.try_send(b.clone()) {
            Ok(()) => {
                s.sent.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Full(_)) => {
                s.dropped.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(TrySendError::Disconnected(_)) => false,
        });
    }
}

/// Detects lost RX frames by comparing what arrived with the configured
/// rate over a window. The stock driver reports no ring overruns, so with
/// it a reader that falls behind (slow CPU, a stalled thread) only shows
/// up here; the open driver also counts them (`Radio::hw_stats`).
pub struct RateMonitor {
    window: Duration,
    start: Option<Instant>,
    r2: u16,
    frames: u64,
}

/// One finished window: frames per second seen and expected.
#[derive(Debug, PartialEq)]
pub struct RateReport {
    pub got: f64,
    pub want: f64,
}

impl RateReport {
    /// Missing share of the expected frames (0.0 = none lost).
    pub fn deficit(&self) -> f64 {
        1.0 - self.got / self.want
    }
}

impl RateMonitor {
    pub fn new(window: Duration) -> Self {
        RateMonitor {
            window,
            start: None,
            r2: 0,
            frames: 0,
        }
    }

    /// Account `frames` read at `now`; returns a report when a window ends.
    /// A rate change (`r2`) restarts the window.
    pub fn add(&mut self, now: Instant, frames: u64, r2: u16, adc_hz: f64) -> Option<RateReport> {
        let start = match self.start {
            Some(t) if r2 == self.r2 => t,
            _ => {
                // first frames after (re)start: begin counting from here
                self.start = Some(now);
                self.r2 = r2;
                self.frames = 0;
                return None;
            }
        };
        self.frames += frames;
        let dt = now.duration_since(start);
        if dt < self.window {
            return None;
        }
        let secs = dt.as_secs_f64();
        let r = RateReport {
            got: self.frames as f64 / secs,
            want: adc_hz / (256.0 * r2 as f64),
        };
        self.start = Some(now);
        self.frames = 0;
        Some(r)
    }
}

/// RX data is read in batches of about this much signal time. The PL
/// delivers 128-byte bursts, so reading whatever is there makes thousands
/// of tiny reads per second.
const RX_BATCH: Duration = Duration::from_millis(5);

/// Pause after a read of `got` frames: the time the rest of a batch takes
/// to arrive at `frames_per_s` (none when the reader is behind).
pub fn read_pause(got: usize, frames_per_s: f64) -> Duration {
    let batch = RX_BATCH.as_secs_f64();
    let missing = batch - got as f64 / frames_per_s;
    Duration::from_secs_f64(missing.clamp(0.0, batch))
}

/// RX frames in `bytes` lost from a ring of `nch` channels (8 bytes a
/// sample), a part frame counted whole.
fn lost_frames(bytes: u64, nch: usize) -> u64 {
    bytes.div_ceil(8 * nch.max(1) as u64)
}

/// Health of the hw thread, readable by any consumer (status displays).
#[derive(Debug, Default)]
pub struct HwStatus {
    /// RX blocks read while the ADC overflowed.
    pub overload_blocks: AtomicU64,
    /// ADC clocks with the overflow pin high (open bitstream).
    pub overflow_clocks: AtomicU64,
    /// Times the ADC clock's PLL lost its lock since power-on (open
    /// bitstream).
    pub pll_unlocks: AtomicU64,
    /// The largest |sample| over the last 2^24 ADC clocks (~0.14 s;
    /// full scale 32768; 0: not known).
    pub adc_peak: std::sync::atomic::AtomicU32,
    /// The ADC clock's error as corrected, ppb (0: not corrected).
    pub clock_ppb: std::sync::atomic::AtomicI64,
    /// What set it: 0 nothing (nominal), 1 the GPS PPS, 2 the time-code
    /// stations (`clock_source`).
    pub clock_source: std::sync::atomic::AtomicU8,
    /// PPS periods from the FPGA's counter (ADC clocks between edges),
    /// the last one, and those the clock loop rejected (far from nominal
    /// or from its estimate: missed or extra edges, no fix).
    pub pps_periods: AtomicU64,
    pub pps_last_period: std::sync::atomic::AtomicU32,
    pub pps_rejected: AtomicU64,
    /// The periods within 10 ppm of the nominal clock, counted and summed
    /// (ADC clocks): two readings apart give the clock's rate over that
    /// time to the count's 1 in (clocks between them), e.g. 0.07 ppb
    /// over two minutes (`[ext_clk] gps_correct`).
    pub pps_good_periods: AtomicU64,
    pub pps_good_clocks: AtomicU64,
    /// Steps of the ADC clock's own frequency (the clock chip retrimmed
    /// by more than a few ppb, `[gps] discipline_adc`): at each, the
    /// timebases' GPS lines start over.
    pub adc_steps: AtomicU64,
    /// PPS stamps (the streams' positions latched at an edge) that timed
    /// the frames, and those skipped: no second named for the edge (no
    /// steady GPS), out of step with the frames read, or refused by the
    /// timebase (the synchronised host clock put it at another second).
    pub pps_stamps: AtomicU64,
    pub pps_stamps_skipped: AtomicU64,
    /// The last rate window delivered the expected RX frames.
    pub rx_rate_ok: AtomicBool,
    pub rx_frames: AtomicU64,
    /// RX frames lost to ring overruns (the reader fell behind). The
    /// blocks' frame numbers skip them, so the audio after one is flagged
    /// as a gap to its listener.
    pub rx_lost_frames: AtomicU64,
    /// The RF attenuator as set, in 0.5 dB steps.
    pub atten_half_db: std::sync::atomic::AtomicU32,
    /// The RX frames' times (`doc/api.md` §8.5).
    pub timebase: std::sync::Mutex<web888_radio::timebase::Timebase>,
}

impl HwStatus {
    /// What set the ADC clock's rate: "nominal", "pps" or "timecode".
    pub fn clock_source(&self) -> &'static str {
        match self.clock_source.load(Ordering::Relaxed) {
            1 => "pps",
            2 => "timecode",
            _ => "nominal",
        }
    }

    /// The RF attenuator as set (dB).
    pub fn atten_db(&self) -> f32 {
        self.atten_half_db.load(Ordering::Relaxed) as f32 / 2.0
    }
}

/// The UTC second (Unix s) of the PPS edge whose stamp was seen at host
/// time `seen` (s), if the GPS can say (`web888_gps::PpsState::edge_utc`).
pub type EdgeUtc = Box<dyn Fn(f64) -> Option<i64> + Send>;

pub struct HwLoop {
    pub radio: Box<dyn Radio>,
    pub ctl: Receiver<HwCmd>,
    pub stop: Arc<AtomicBool>,
    pub status: Arc<HwStatus>,
    pub verbose: bool,
    /// GPS: names the second of each PPS stamp, which then times the
    /// frames (none: the stamps aren't read).
    pub edge_utc: Option<EdgeUtc>,
}

/// How often the PPS stamp is looked at: well within the time after an
/// edge in which its second can still be told.
const STAMP_POLL: Duration = Duration::from_millis(50);
/// A stamp seen later than this after its edge (s) isn't used: the GPS
/// can't tell its second then (`web888_gps::EDGE_SEEN_MAX_S`).
const STAMP_SEEN_MAX: f64 = 0.8;

/// The RX stream starts over this long after the ADC clock's PLL last lost
/// its lock (it locks again within a fraction of a millisecond).
const RELOCK: Duration = Duration::from_millis(20);

/// Unix time now (s).
fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// The RX frame (fractional) a stamp's edge was at, from its 32-bit
/// counter and phase, the frames read so far (`read`), and the ADC clocks
/// a frame takes: `phase` clocks after frame `counter - 1` left the
/// chain. None if the frames read aren't within [`STAMP_SEEN_MAX`] after
/// it (another numbering, or seen too late to tell its second).
fn rx_position(counter: u32, phase: u32, read: u64, clocks: f64, rate: f64) -> Option<f64> {
    let d = counter.wrapping_sub(read as u32) as i32 as i64;
    let at = read as i64 + d;
    // frames read since the edge (fewer than were made: some still in
    // the ring)
    let since = read as f64 - at as f64;
    if since > STAMP_SEEN_MAX * rate || since < -0.25 * rate {
        return None;
    }
    Some((at - 1) as f64 + phase as f64 / clocks)
}

/// A WF slot's capture.
#[derive(Default)]
struct Slot {
    /// One view, streamed continuously.
    cont: Option<WfView>,
    /// Several views, one-shot blocks in turn.
    rot: Rotation,
    /// The block being captured.
    shot: Option<Shot>,
    /// Blocks per view (by generation) so far.
    seq: std::collections::HashMap<u64, u64>,
    /// `Radio::wf_gaps` already accounted for.
    gaps_seen: u64,
    /// Mark the next block as following a gap (restart after a retune).
    force_gap: bool,
    /// Samples a continuous slot may still read (`WF_MAX_RATE`), and when
    /// that was worked out.
    allowance: f64,
    refilled: Option<Instant>,
}

struct Shot {
    view: WfView,
    got: usize,
    /// Give up on a block that doesn't complete by then.
    deadline: Instant,
}

impl Slot {
    fn is_idle(&self) -> bool {
        self.cont.is_none() && self.rot.views().next().is_none()
    }

    fn next_seq(&mut self, generation: u64) -> u64 {
        let s = self.seq.entry(generation).or_insert(0);
        *s += 1;
        *s - 1
    }
}

/// WF samples per read; one read per slot and loop pass at most, and a
/// continuous slot no more than `WF_MAX_RATE`: reading a wide span's full
/// rate (61 MS/s at decimation 2) would only cost the RX reads their time.
const WF_READ: usize = 16384;
const WF_READS_PER_PASS: usize = 1;
/// Most WF samples a continuous slot reads per second. A line uses the
/// FFT budget's worth of samples (30 x 2048 at 20 lines/s = 1.2 MS/s);
/// a wider span loses the rest in the ring, and a backend computing its
/// WF in software (iq) then doesn't compute it.
const WF_MAX_RATE: f64 = 1.5e6;

impl HwLoop {
    fn plan_wf(&mut self, slot: usize, w: &mut Slot, views: Vec<WfView>) -> Result<()> {
        let now = Instant::now();
        w.seq
            .retain(|g, _| views.iter().any(|v| v.generation == *g));
        match views.as_slice() {
            [] => {
                if let Some(v) = w.cont.take() {
                    // a one-shot block ends the stream on every backend
                    self.radio.start_wf(slot, v.hz, v.decim, WfMode::OneShot)?;
                }
                w.rot.set(&[], now);
                w.shot = None;
            }
            [v] => {
                w.rot.set(&[], now);
                w.shot = None;
                let same = w.cont.is_some_and(|c| {
                    (c.generation, c.hz, c.decim) == (v.generation, v.hz, v.decim)
                });
                if !same {
                    self.radio
                        .start_wf(slot, v.hz, v.decim, WfMode::Continuous)?;
                    w.gaps_seen = 0;
                    w.force_gap = true;
                }
                w.cont = Some(*v);
            }
            _ => {
                if let Some(v) = w.cont.take() {
                    self.radio.start_wf(slot, v.hz, v.decim, WfMode::OneShot)?;
                }
                w.rot.set(&views, now);
                // a block of a view that's gone is abandoned
                if w.shot
                    .as_ref()
                    .is_some_and(|s| !views.iter().any(|v| v.generation == s.view.generation))
                {
                    w.shot = None;
                }
            }
        }
        Ok(())
    }

    /// Read what a WF slot has and fan it out; start the next one-shot
    /// block of a time-shared slot.
    fn read_wf_slot(
        &mut self,
        slot: usize,
        w: &mut Slot,
        block: usize,
        buf: &mut [Iq16],
        out: &mut Fanout<WfBlock>,
    ) -> Result<()> {
        if w.is_idle() {
            return Ok(());
        }
        if let Some(v) = w.cont {
            let now = Instant::now();
            let dt = w
                .refilled
                .map_or(0.0, |t| now.duration_since(t).as_secs_f64());
            w.refilled = Some(now);
            // at most one read's worth banked, so no bursts
            w.allowance = (w.allowance + dt * WF_MAX_RATE).min(buf.len() as f64);
            for _ in 0..WF_READS_PER_PASS {
                if w.allowance < buf.len() as f64 {
                    break;
                }
                // gaps counted by now lie before this read's samples
                let gaps = self.radio.wf_gaps(slot);
                let got = self.radio.read_wf(slot, buf)?;
                if got == 0 {
                    break;
                }
                w.allowance -= got as f64;
                let gap_before = std::mem::take(&mut w.force_gap) || gaps != w.gaps_seen;
                w.gaps_seen = gaps;
                out.send(WfBlock {
                    slot,
                    generation: v.generation,
                    seq: w.next_seq(v.generation),
                    gap_before,
                    iq: buf[..got].to_vec(),
                });
                if got < buf.len() {
                    break;
                }
            }
            return Ok(());
        }
        let now = Instant::now();
        if let Some(s) = &mut w.shot {
            let got = self.radio.read_wf(slot, buf)?;
            if got > 0 {
                let first = s.got == 0;
                s.got += got;
                let g = s.view.generation;
                let seq = w.next_seq(g);
                out.send(WfBlock {
                    slot,
                    generation: g,
                    seq,
                    // every block is a fresh capture
                    gap_before: first,
                    iq: buf[..got].to_vec(),
                });
            }
            let s = w.shot.as_ref().expect("shot");
            if s.got >= block || now > s.deadline {
                w.shot = None;
            } else {
                return Ok(());
            }
        }
        if let Ok(v) = w.rot.next(now) {
            self.radio.start_wf(slot, v.hz, v.decim, WfMode::OneShot)?;
            let t = block as f64 * v.decim as f64 / self.radio.adc_hz();
            w.shot = Some(Shot {
                view: v,
                got: 0,
                deadline: now + Duration::from_secs_f64(2.0 * t + 0.2),
            });
        }
        Ok(())
    }

    /// A new PPS stamp, seen with `read` RX frames read: its second from
    /// the GPS, then the RX frames' timebase and the radio's other
    /// streams anchored at it. `base`: the frame the RX stream (hence the
    /// stamp's counter) started at.
    fn on_stamp(&mut self, s: &web888_radio::PpsStamp, read: u64, base: u64) {
        let seen = unix_now();
        let skipped = || {
            self.status
                .pps_stamps_skipped
                .fetch_add(1, Ordering::Relaxed);
        };
        let Some(sec) = self.edge_utc.as_ref().and_then(|f| f(seen)) else {
            skipped();
            return;
        };
        let utc = sec as f64;
        let fs = self.radio.adc_hz();
        if let Some((counter, phase)) = s.rx {
            let r2 = self.radio.rx_r2();
            let clocks = web888_radio::RX_R1 as f64 * r2 as f64;
            let rate = fs / clocks;
            // the receivers' chain: the DDC's CICs, or the bins tuner's
            // channelizer and decimator
            let (delay, allowance) = self.radio.rx_delay();
            let ok = rx_position(counter, phase, read - base, clocks, rate).is_some_and(|x| {
                self.status.timebase.lock().unwrap().anchor(
                    base as f64 + x,
                    utc - delay / fs,
                    seen,
                    web888_radio::STAMP_ALLOWANCE_S + allowance / fs,
                )
            });
            if ok {
                self.status.pps_stamps.fetch_add(1, Ordering::Relaxed);
            } else {
                skipped();
            }
        }
        self.radio.pps_anchor(s, utc);
    }

    /// The ADC clock's rate in use (`hz`; `src` names its reference in
    /// the log): the channels and continuous waterfalls retuned.
    fn set_clock(
        &mut self,
        hz: f64,
        nominal: f64,
        tuned: &[Option<f64>],
        wf: &mut [Slot],
        src: &str,
    ) -> Result<()> {
        self.radio.set_adc_hz(hz);
        self.status.clock_ppb.store(
            ((hz / nominal - 1.0) * 1e9).round() as i64,
            Ordering::Relaxed,
        );
        for (ch, f) in tuned.iter().enumerate() {
            if let Some(f) = f {
                self.radio.tune_rx(ch, *f)?;
            }
        }
        for (slot, w) in wf.iter_mut().enumerate() {
            if let Some(v) = w.cont {
                self.radio
                    .start_wf(slot, v.hz, v.decim, WfMode::Continuous)?;
                w.gaps_seen = 0;
                w.force_gap = true;
            }
            // a block being captured finishes at the old tuning
        }
        eprintln!(
            "clock: ADC {:.3} Hz ({:+.3} ppm, {src}), channels retuned",
            hz,
            (hz / nominal - 1.0) * 1e6
        );
        Ok(())
    }

    pub fn run(mut self) -> Result<()> {
        let caps = self.radio.caps();
        let n = caps.rx_channels;
        let mut tuned: Vec<Option<f64>> = vec![None; n];
        // the channels tuned by the nominal clock (`HwCmd::TuneNominal`)
        let mut nominal: Vec<Option<f64>> = vec![None; n];
        let mut wf: Vec<Slot> = (0..caps.wf_channels).map(|_| Slot::default()).collect();
        let mut rx_out = Fanout::<RxBlock>::default();
        let mut wf_out = Fanout::<WfBlock>::default();
        let mut clock = AdcClock::new(caps.adc_hz);
        let mut buf = vec![Iq32::default(); 512 * n];
        let mut wf_buf = vec![Iq16::default(); WF_READ];
        let mut frames = 0u64;
        // where the RX stream last started, and when it is to start over
        // (the PLL lost its lock)
        let mut rx_base = 0u64;
        let mut restart: Option<Instant> = None;
        let mut last_block = Instant::now();
        let mut last_report = Instant::now();
        let mut fe = FrontEnd::default();
        // the board as `fe` says from the start (attenuator, RF path, ADC
        // clock source): GPIOs left by another program stay otherwise (on
        // the external clock input without a reference, the ADC runs at
        // ~188 MHz)
        self.radio.front_end(fe)?;
        let mut rate = RateMonitor::new(Duration::from_secs(10));
        let mut last_stats = self.radio.hw_stats()?;
        let mut stamp_poll = Instant::now();
        let mut capture: Option<Capturing> = None;
        let mut stamp_seq = 0u32;
        let mut adc_steps = self.status.adc_steps.load(Ordering::Relaxed);
        self.status.rx_rate_ok.store(true, Ordering::Relaxed);
        // the ring has run (and lapped) since the rate was set: from now
        self.radio.restart_rx()?;

        while !self.stop.load(Ordering::Relaxed) {
            while let Ok(c) = self.ctl.try_recv() {
                let res = match c {
                    HwCmd::Tune { ch, hz } => self.radio.tune_rx(ch, hz).map(|()| {
                        tuned[ch] = Some(hz);
                        nominal[ch] = None;
                    }),
                    HwCmd::TuneNominal { ch, hz } => {
                        tuned[ch] = None;
                        nominal[ch] = Some(hz);
                        self.radio
                            .tune_rx(ch, hz * self.radio.adc_hz() / caps.adc_hz)
                    }
                    HwCmd::IdleRx { ch } => self.radio.idle_rx(ch).map(|()| {
                        tuned[ch] = None;
                        nominal[ch] = None;
                    }),
                    HwCmd::Atten { db } => {
                        fe.atten_db = (db.clamp(0.0, 31.5) * 2.0).round() / 2.0;
                        self.radio.front_end(fe).map(|()| {
                            self.status
                                .atten_half_db
                                .store((fe.atten_db * 2.0) as u32, Ordering::Relaxed);
                        })
                    }
                    HwCmd::Adc { dither, pga } => {
                        fe.dither = dither;
                        fe.pga = pga;
                        self.radio.front_end(fe)
                    }
                    HwCmd::WfPlan { slot, views } if slot < wf.len() => {
                        self.plan_wf(slot, &mut wf[slot], views)
                    }
                    HwCmd::WfPlan { slot, .. } => Err(Error::InvalidChannel(slot)),
                    HwCmd::SubscribeRx(s) => {
                        rx_out.add(s);
                        Ok(())
                    }
                    HwCmd::SubscribeWf(s) => {
                        wf_out.add(s);
                        Ok(())
                    }
                    HwCmd::Capture(None) => {
                        capture = None;
                        self.radio.capture_off()
                    }
                    HwCmd::Capture(Some(to)) => {
                        capture = None;
                        self.radio.capture_arm(CAPTURE_POST).map(|()| {
                            capture = Some(Capturing {
                                to,
                                polled: Instant::now(),
                                out: None,
                            })
                        })
                    }
                    HwCmd::ClockRef { ppm } => {
                        let hz = clock.reference(ppm, Instant::now());
                        self.status
                            .clock_source
                            .store(source_code(clock.source()), Ordering::Relaxed);
                        match hz {
                            Some(hz) => {
                                self.set_clock(hz, caps.adc_hz, &tuned, &mut wf, "time-code")
                            }
                            None => Ok(()),
                        }
                    }
                };
                // a bad request from a client must not stop the radio
                if let Err(e) = res {
                    eprintln!("hw: command refused: {e}");
                }
            }

            let owned = self.radio.read_rx_owned(512)?;
            let got = match &owned {
                Some(v) => v.len() / n,
                None => self.radio.read_rx(&mut buf)?,
            };
            if let Some(r) = rate.add(
                Instant::now(),
                got as u64,
                self.radio.rx_r2(),
                self.radio.adc_hz(),
            ) {
                let ok = r.deficit() <= 0.01;
                self.status.rx_rate_ok.store(ok, Ordering::Relaxed);
                if self.verbose || !ok {
                    eprintln!(
                        "rx: {:.0} frames/s, expected {:.0} ({:+.1} %){}",
                        r.got,
                        r.want,
                        -100.0 * r.deficit(),
                        if ok {
                            ""
                        } else {
                            ": frames lost, the reader is falling behind"
                        }
                    );
                }
            }
            let mut overload = false;
            if got > 0
                && let Some(s) = self.radio.hw_stats()?
            {
                if let Some(l) = last_stats {
                    overload = s.adc_overflows != l.adc_overflows;
                    self.status.overflow_clocks.fetch_add(
                        s.adc_overflows.wrapping_sub(l.adc_overflows) as u64,
                        Ordering::Relaxed,
                    );
                    if s.rx_overruns != l.rx_overruns {
                        let bytes = s.rx_overrun_bytes.wrapping_sub(l.rx_overrun_bytes);
                        let lost = lost_frames(bytes, n);
                        eprintln!(
                            "rx: ring overrun, {bytes} bytes ({lost} frames) skipped: the reader fell behind"
                        );
                        // before this read's frames: their numbers skip
                        // the lost ones (a gap for the readers)
                        frames += lost;
                        self.status
                            .rx_lost_frames
                            .fetch_add(lost, Ordering::Relaxed);
                    }
                    // reset at each RX start
                    if s.rx_frames_dropped > l.rx_frames_dropped {
                        eprintln!(
                            "rx: {} frames dropped in the FPGA FIFO",
                            s.rx_frames_dropped - l.rx_frames_dropped
                        );
                    }
                }
                if last_stats.is_some_and(|l| s.pll_unlocks > l.pll_unlocks) {
                    eprintln!(
                        "hw: the ADC clock's PLL lost its lock ({} times)",
                        s.pll_unlocks
                    );
                    restart = Some(Instant::now() + RELOCK);
                }
                self.status
                    .pll_unlocks
                    .store(s.pll_unlocks as u64, Ordering::Relaxed);
                self.status.adc_peak.store(s.adc_peak, Ordering::Relaxed);
                last_stats = Some(s);
            }
            if overload {
                self.status.overload_blocks.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(at) = restart {
                // clocks too short for the logic may have left the RX ring
                // (no headers in it) part of a frame off: nothing of it
                // goes out until the stream has started over
                if Instant::now() >= at {
                    restart = None;
                    self.radio.restart_rx()?;
                    for ch in 0..n {
                        if let Some(hz) = tuned[ch] {
                            self.radio.tune_rx(ch, hz)?;
                        } else if let Some(hz) = nominal[ch] {
                            let hz = hz * self.radio.adc_hz() / caps.adc_hz;
                            self.radio.tune_rx(ch, hz)?;
                        }
                    }
                    let rate = web888_radio::chan::rx_rate(caps.adc_hz, self.radio.rx_r2());
                    let lost = (last_block.elapsed().as_secs_f64() * rate).ceil() as u64;
                    frames += lost.max(1);
                    rx_base = frames;
                    last_block = Instant::now();
                    self.status
                        .rx_lost_frames
                        .fetch_add(lost, Ordering::Relaxed);
                    // the frames' times too: a jump against the GPS's line
                    self.status.adc_steps.fetch_add(1, Ordering::Relaxed);
                    eprintln!("rx: started over after the PLL's unlock ({lost} frames lost)");
                }
            } else if got > 0 {
                last_block = Instant::now();
                self.status
                    .rx_frames
                    .fetch_add(got as u64, Ordering::Relaxed);
                let arrived = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_secs_f64());
                // before the block goes out: its readers find its time.
                // Less the receivers' chain, as with the PPS stamps
                self.status.timebase.lock().unwrap().observe(
                    frames + got as u64,
                    arrived - self.radio.rx_delay().0 / caps.adc_hz,
                    // nominal: the fit learns the real rate (a PPS
                    // correction mustn't move the frames' times)
                    web888_radio::chan::rx_rate(caps.adc_hz, self.radio.rx_r2()),
                );
                rx_out.send(RxBlock {
                    first_frame: frames,
                    nch: n,
                    iq: owned.unwrap_or_else(|| buf[..got * n].to_vec()),
                    overload,
                    arrived,
                });
                frames += got as u64;
            }

            for (slot, w) in wf.iter_mut().enumerate() {
                self.read_wf_slot(slot, w, caps.wf_block, &mut wf_buf, &mut wf_out)?;
            }

            let fps = self.radio.adc_hz() / (256.0 * self.radio.rx_r2() as f64);
            let pause = read_pause(got, fps);
            if !pause.is_zero() {
                std::thread::sleep(pause);
            }

            let steps = self.status.adc_steps.load(Ordering::Relaxed);
            if steps != adc_steps {
                adc_steps = steps;
                self.status.timebase.lock().unwrap().restart_gps();
                clock.stepped();
                self.radio.clock_stepped();
            }

            if let Some(c) = &mut capture {
                match c.step(&mut *self.radio) {
                    Ok(true) => {}
                    Ok(false) => capture = None,
                    Err(e) => {
                        eprintln!("hw: the ADC capture failed: {e}");
                        capture = None;
                    }
                }
            }

            let pps = self.radio.pps()?;
            if let Some(p) = pps {
                self.status.pps_periods.fetch_add(1, Ordering::Relaxed);
                self.status.pps_last_period.store(p, Ordering::Relaxed);
                if ((p as f64 / caps.adc_hz) - 1.0).abs() < 10e-6 {
                    self.status
                        .pps_good_clocks
                        .fetch_add(p as u64, Ordering::Relaxed);
                    self.status.pps_good_periods.fetch_add(1, Ordering::Relaxed);
                }
            }
            if let Some(p) = pps {
                let hz = clock.on_pps(p);
                self.status
                    .clock_source
                    .store(source_code(clock.source()), Ordering::Relaxed);
                if let Some(hz) = hz {
                    self.set_clock(hz, caps.adc_hz, &tuned, &mut wf, "PPS")?;
                }
            }
            if pps.is_some() {
                self.status
                    .pps_rejected
                    .store(clock.rejected(), Ordering::Relaxed);
            }

            if self.edge_utc.is_some() && stamp_poll.elapsed() >= STAMP_POLL {
                stamp_poll = Instant::now();
                if let Some(s) = self.radio.pps_stamp()?
                    && s.seq != stamp_seq
                {
                    stamp_seq = s.seq;
                    self.on_stamp(&s, frames, rx_base);
                }
            }

            if self.verbose && last_report.elapsed() >= Duration::from_secs(10) {
                last_report = Instant::now();
                eprintln!("hw: {frames} frames");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use web888_sim::{Pacing, Scene, SimConfig, SimRadio};

    const F0: f64 = 7_074_000.0;

    fn start(
        scene: Scene,
    ) -> (
        std::sync::mpsc::Sender<HwCmd>,
        Arc<AtomicBool>,
        std::thread::JoinHandle<Result<()>>,
    ) {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let hw = HwLoop {
            radio: Box::new(SimRadio::new(SimConfig::hf(scene, Pacing::RealTime))),
            ctl: rx,
            stop: stop.clone(),
            status: Arc::default(),
            verbose: false,
            edge_utc: None,
        };
        let t = std::thread::spawn(move || hw.run());
        (tx, stop, t)
    }

    /// A time-code correction applies before the first PPS periods;
    /// the PPS's estimate (the sim's clock on nominal) then takes over.
    #[test]
    fn clock_ref_until_the_pps_takes_over() {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let status: Arc<HwStatus> = Arc::default();
        let hw = HwLoop {
            radio: Box::new(SimRadio::new(SimConfig::hf(Scene::new(), Pacing::RealTime))),
            ctl: rx,
            stop: stop.clone(),
            status: status.clone(),
            verbose: false,
            edge_utc: None,
        };
        tx.send(HwCmd::ClockRef { ppm: Some(-0.35) }).unwrap();
        let t = std::thread::spawn(move || hw.run());
        let wait = |want: &str| {
            let t0 = Instant::now();
            while status.clock_source() != want {
                assert!(t0.elapsed() < Duration::from_secs(10), "no {want}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait("timecode");
        assert_eq!(status.clock_ppb.load(Ordering::Relaxed), -350);
        wait("pps");
        assert_eq!(status.clock_ppb.load(Ordering::Relaxed), 0);
        // the PPS on: a reference changes nothing
        tx.send(HwCmd::ClockRef { ppm: Some(1.0) }).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(status.clock_source(), "pps");
        assert_eq!(status.clock_ppb.load(Ordering::Relaxed), 0);
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
    }

    #[test]
    fn rx_fanout_survives_a_stalled_subscriber() {
        let (tx, stop, t) = start(Scene::new().tone(F0, -20.0));
        let (a, a_rx, a_drops) = Subscriber::new(64);
        let (b, b_rx, _) = Subscriber::new(64);
        let (c, _c_rx, c_drops) = Subscriber::new(1); // never read
        for s in [a, b, c] {
            tx.send(HwCmd::SubscribeRx(s)).unwrap();
        }
        let mut next = None;
        for _ in 0..40 {
            let x = a_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let y = b_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(x, y);
            assert!(x.frames() > 0 && x.nch == 12);
            if let Some(n) = next {
                assert_eq!(x.first_frame, n, "the readers lost no block");
            }
            next = Some(x.end_frame());
        }
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
        assert_eq!(a_drops.load(Ordering::Relaxed), 0);
        assert!(c_drops.load(Ordering::Relaxed) > 0);
    }

    /// A radio whose ring overruns once: `lose` frames at the `at`th
    /// stats read.
    struct Lossy {
        sim: SimRadio,
        reads: u32,
        at: u32,
        lose: u64,
        /// The read the PLL's unlock shows at; the RX stream's (re)starts.
        unlock_at: u32,
        starts: Arc<AtomicU64>,
        /// The captures armed: the first broken, the second good.
        armed: u32,
        tunes: Tunes,
    }

    type Tunes = Arc<std::sync::Mutex<Vec<(usize, f64)>>>;

    /// The fake capture's ring, its oldest sample's place.
    const RING: usize = 200_000;
    const OLDEST: usize = 70_000;

    impl Radio for Lossy {
        fn caps(&self) -> Caps {
            self.sim.caps()
        }
        fn adc_hz(&self) -> f64 {
            self.sim.adc_hz()
        }
        fn set_adc_hz(&mut self, hz: f64) {
            self.sim.set_adc_hz(hz)
        }
        fn set_rx_rate(&mut self, r2: u16) -> Result<()> {
            self.starts.fetch_add(1, Ordering::Relaxed);
            self.sim.set_rx_rate(r2)
        }
        fn rx_r2(&self) -> u16 {
            self.sim.rx_r2()
        }
        fn rx_delay(&self) -> (f64, f64) {
            self.sim.rx_delay()
        }
        fn tune_rx(&mut self, ch: usize, f_hz: f64) -> Result<()> {
            self.tunes.lock().unwrap().push((ch, f_hz));
            self.sim.tune_rx(ch, f_hz)
        }
        fn read_rx(&mut self, buf: &mut [Iq32]) -> Result<usize> {
            self.sim.read_rx(buf)
        }
        fn start_wf(&mut self, slot: usize, f_hz: f64, decim: u16, mode: WfMode) -> Result<()> {
            self.sim.start_wf(slot, f_hz, decim, mode)
        }
        fn read_wf(&mut self, slot: usize, buf: &mut [Iq16]) -> Result<usize> {
            self.sim.read_wf(slot, buf)
        }
        fn front_end(&mut self, fe: FrontEnd) -> Result<()> {
            self.sim.front_end(fe)
        }
        fn pps(&mut self) -> Result<Option<u32>> {
            self.sim.pps()
        }
        fn hw_stats(&mut self) -> Result<Option<HwStats>> {
            self.reads += 1;
            let mut s = HwStats {
                pll_unlocks: (self.reads >= self.unlock_at) as u32,
                ..Default::default()
            };
            if self.reads >= self.at {
                s.rx_overruns = 1;
                s.rx_overrun_bytes = self.lose * 8 * self.caps().rx_channels as u64;
            }
            Ok(Some(s))
        }
        fn sample_counter(&mut self) -> Option<u64> {
            Some(1_000_000)
        }
        fn identity(&self) -> Identity {
            self.sim.identity()
        }
        fn capture_arm(&mut self, post: usize) -> Result<()> {
            assert_eq!(post, CAPTURE_POST);
            self.armed += 1;
            Ok(())
        }
        fn capture_status(&mut self) -> Result<CaptureStatus> {
            Ok(CaptureStatus {
                done: true,
                broken: self.armed == 1,
                ring: RING,
                start: OLDEST,
                len: RING,
                after: 1000,
                end_sample: 900_000,
            })
        }
        /// The samples in order from the oldest: 0, 1, 2...
        fn capture_read(&mut self, at: usize, buf: &mut [i16]) -> Result<usize> {
            let n = buf.len().min(RING - at);
            for (i, s) in buf[..n].iter_mut().enumerate() {
                *s = ((at + i + RING - OLDEST) % RING) as i16;
            }
            Ok(n)
        }
    }

    #[test]
    fn a_capture_comes_whole_and_in_order() {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let sim = SimRadio::new(SimConfig::hf(Scene::new(), Pacing::RealTime));
        let rate = sim.adc_hz();
        let hw = HwLoop {
            radio: Box::new(Lossy {
                sim,
                reads: 0,
                at: u32::MAX,
                lose: 0,
                unlock_at: u32::MAX,
                starts: Arc::default(),
                armed: 0,
                tunes: Tunes::default(),
            }),
            ctl: rx,
            stop: stop.clone(),
            status: Arc::default(),
            verbose: false,
            edge_utc: None,
        };
        let t = std::thread::spawn(move || hw.run());
        let (to, got) = std::sync::mpsc::sync_channel(1);
        tx.send(HwCmd::Capture(Some(to))).unwrap();
        let c = got.recv_timeout(Duration::from_secs(5)).unwrap();
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
        assert_eq!(c.samples.len(), RING);
        assert!(c.samples.iter().enumerate().all(|(i, &s)| s == i as i16));
        assert_eq!((c.trigger, c.rate), (RING - 1001, rate));
        let ago = unix_now() - c.utc;
        assert!((0.0..1.0).contains(&(ago - 101_000.0 / rate)), "{ago}");
    }

    #[test]
    fn an_overrun_skips_the_lost_frames() {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(HwStatus::default());
        let hw = HwLoop {
            radio: Box::new(Lossy {
                sim: SimRadio::new(SimConfig::hf(Scene::new(), Pacing::RealTime)),
                reads: 0,
                at: 5,
                lose: 100,
                unlock_at: u32::MAX,
                starts: Arc::default(),
                armed: 0,
                tunes: Tunes::default(),
            }),
            ctl: rx,
            stop: stop.clone(),
            status: status.clone(),
            verbose: false,
            edge_utc: None,
        };
        let t = std::thread::spawn(move || hw.run());
        let (s, blocks, _) = Subscriber::new(256);
        tx.send(HwCmd::SubscribeRx(s)).unwrap();
        let mut next = None;
        let mut jumps = vec![];
        for _ in 0..20 {
            let b = blocks.recv_timeout(Duration::from_secs(2)).unwrap();
            if let Some(n) = next
                && b.first_frame != n
            {
                jumps.push(b.first_frame - n);
            }
            next = Some(b.end_frame());
        }
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
        assert_eq!(jumps, [100], "one gap of the lost frames");
        assert_eq!(status.rx_lost_frames.load(Ordering::Relaxed), 100);
    }

    /// A channel tuned by the nominal clock keeps the clock's error: no
    /// correction retunes it, and one in force when it is tuned is undone.
    #[test]
    fn a_nominal_channel_keeps_the_clocks_error() {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let tunes = Tunes::default();
        let hw = HwLoop {
            radio: Box::new(Lossy {
                sim: SimRadio::new(SimConfig::hf(Scene::new(), Pacing::RealTime)),
                reads: 0,
                at: u32::MAX,
                lose: 0,
                unlock_at: u32::MAX,
                starts: Arc::default(),
                armed: 0,
                tunes: tunes.clone(),
            }),
            ctl: rx,
            stop: stop.clone(),
            status: Arc::default(),
            verbose: false,
            edge_utc: None,
        };
        tx.send(HwCmd::Tune {
            ch: 0,
            hz: 77_500.0,
        })
        .unwrap();
        tx.send(HwCmd::TuneNominal {
            ch: 1,
            hz: 77_500.0,
        })
        .unwrap();
        tx.send(HwCmd::ClockRef { ppm: Some(2.0) }).unwrap();
        tx.send(HwCmd::TuneNominal {
            ch: 2,
            hz: 77_500.0,
        })
        .unwrap();
        let t = std::thread::spawn(move || hw.run());
        let until = Instant::now() + Duration::from_secs(5);
        while tunes.lock().unwrap().len() < 4 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
        let v = tunes.lock().unwrap().clone();
        let f: Vec<(usize, f64)> = v.iter().map(|t| (t.0, t.1 / 77_500.0 - 1.0)).collect();
        assert_eq!(f[..3], [(0, 0.0), (1, 0.0), (0, 0.0)], "{f:?}");
        assert_eq!(f.len(), 4);
        assert!(f[3].0 == 2 && (f[3].1 - 2e-6).abs() < 1e-9, "{f:?}");
    }

    /// The PLL loses its lock: the RX stream starts over once, the frames in
    /// between skipped in the blocks' numbers.
    #[test]
    fn the_rx_stream_starts_over_after_a_pll_unlock() {
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(HwStatus::default());
        let starts = Arc::new(AtomicU64::new(0));
        let hw = HwLoop {
            radio: Box::new(Lossy {
                sim: SimRadio::new(SimConfig::hf(Scene::new(), Pacing::RealTime)),
                reads: 0,
                at: u32::MAX,
                lose: 0,
                unlock_at: 5,
                starts: starts.clone(),
                armed: 0,
                tunes: Tunes::default(),
            }),
            ctl: rx,
            stop: stop.clone(),
            status: status.clone(),
            verbose: false,
            edge_utc: None,
        };
        let t = std::thread::spawn(move || hw.run());
        let (s, blocks, _) = Subscriber::new(256);
        tx.send(HwCmd::SubscribeRx(s)).unwrap();
        let mut next = None;
        let mut jumps = vec![];
        for _ in 0..20 {
            let b = blocks.recv_timeout(Duration::from_secs(2)).unwrap();
            if let Some(n) = next
                && b.first_frame != n
            {
                jumps.push(b.first_frame - n);
            }
            next = Some(b.end_frame());
        }
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
        // at the loop's start and after the unlock
        assert_eq!(starts.load(Ordering::Relaxed), 2);
        let lost = status.rx_lost_frames.load(Ordering::Relaxed);
        assert_eq!(jumps, [lost], "one gap of the lost frames");
        // 20 ms and a read or two at 12 kS/s
        assert!((240..6000).contains(&lost), "{lost}");
        assert_eq!(status.adc_steps.load(Ordering::Relaxed), 1);
    }

    /// A radio with a PPS edge each second of its frames, half a frame
    /// in: the stamp the FPGA would latch, and the edge's number for the
    /// GPS to name.
    struct Stamped {
        sim: SimRadio,
        read: u64,
        edge: Arc<AtomicU64>,
        /// More delay in the receivers' chain (ADC clocks).
        delay: f64,
    }

    impl Stamped {
        fn rate(&self) -> u64 {
            web888_radio::chan::rx_rate(self.sim.adc_hz(), self.sim.rx_r2()) as u64
        }
    }

    impl Radio for Stamped {
        fn caps(&self) -> Caps {
            self.sim.caps()
        }
        fn adc_hz(&self) -> f64 {
            self.sim.adc_hz()
        }
        fn set_adc_hz(&mut self, hz: f64) {
            self.sim.set_adc_hz(hz)
        }
        fn set_rx_rate(&mut self, r2: u16) -> Result<()> {
            self.sim.set_rx_rate(r2)
        }
        fn rx_r2(&self) -> u16 {
            self.sim.rx_r2()
        }
        fn rx_delay(&self) -> (f64, f64) {
            let (d, allowance) = self.sim.rx_delay();
            (d + self.delay, allowance)
        }
        fn tune_rx(&mut self, ch: usize, f_hz: f64) -> Result<()> {
            self.sim.tune_rx(ch, f_hz)
        }
        fn read_rx(&mut self, buf: &mut [Iq32]) -> Result<usize> {
            let n = self.sim.read_rx(buf)?;
            self.read += n as u64;
            Ok(n)
        }
        fn start_wf(&mut self, slot: usize, f_hz: f64, decim: u16, mode: WfMode) -> Result<()> {
            self.sim.start_wf(slot, f_hz, decim, mode)
        }
        fn read_wf(&mut self, slot: usize, buf: &mut [Iq16]) -> Result<usize> {
            self.sim.read_wf(slot, buf)
        }
        fn front_end(&mut self, fe: FrontEnd) -> Result<()> {
            self.sim.front_end(fe)
        }
        fn pps(&mut self) -> Result<Option<u32>> {
            self.sim.pps()
        }
        fn sample_counter(&mut self) -> Option<u64> {
            self.sim.sample_counter()
        }
        fn pps_stamp(&mut self) -> Result<Option<web888_radio::PpsStamp>> {
            // edge k at frame k · rate + 1/2: half a frame after frame
            // k · rate left the chain
            let rate = self.rate();
            let k = self.read.saturating_sub(1) / rate;
            if k == 0 {
                return Ok(None);
            }
            self.edge.store(k, Ordering::Relaxed);
            let clocks = 256 * self.sim.rx_r2() as u32;
            Ok(Some(web888_radio::PpsStamp {
                seq: k as u32,
                rx: Some(((k * rate + 1) as u32, clocks / 2)),
                ..Default::default()
            }))
        }
        fn identity(&self) -> Identity {
            self.sim.identity()
        }
    }

    #[test]
    fn pps_stamps_time_the_frames() {
        const T0: i64 = 2_000_000_000;
        let (_tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(HwStatus::default());
        let edge = Arc::new(AtomicU64::new(0));
        let radio = Stamped {
            sim: SimRadio::new(SimConfig::hf(Scene::new(), Pacing::RealTime)),
            read: 0,
            edge: edge.clone(),
            delay: 0.0,
        };
        let (rate, fs, r2) = (radio.rate() as f64, radio.adc_hz(), radio.rx_r2());
        let hw = HwLoop {
            radio: Box::new(radio),
            ctl: rx,
            stop: stop.clone(),
            status: status.clone(),
            verbose: false,
            edge_utc: Some(Box::new(move |_| {
                Some(T0 + edge.load(Ordering::Relaxed) as i64)
            })),
        };
        let t = std::thread::spawn(move || hw.run());
        let deadline = Instant::now() + Duration::from_secs(10);
        while status.pps_stamps.load(Ordering::Relaxed) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
        assert!(status.pps_stamps.load(Ordering::Relaxed) >= 2);
        assert_eq!(status.pps_stamps_skipped.load(Ordering::Relaxed), 0);
        let tb = status.timebase.lock().unwrap();
        assert_eq!(tb.info().source, web888_radio::timebase::Source::Gps);
        // edge 1 at frame rate + 1/2, the CIC chain's delay before it
        let want = (T0 + 1) as f64 - web888_radio::rx_delay_clocks(r2) / fs;
        let got = tb.utc(rate + 0.5).unwrap();
        assert!((got - want).abs() < 1e-6, "{} us", (got - want) * 1e6);
    }

    #[test]
    fn the_chains_delay_is_taken_off_without_a_pps_too() {
        let (_tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let status = Arc::new(HwStatus::default());
        let sim = SimRadio::new(SimConfig::hf(Scene::new(), Pacing::RealTime));
        // a quarter of a second: far over what the test's threads add
        let delay = sim.adc_hz() / 4.0;
        let hw = HwLoop {
            radio: Box::new(Stamped {
                sim,
                read: 0,
                edge: Arc::default(),
                delay,
            }),
            ctl: rx,
            stop: stop.clone(),
            status: status.clone(),
            verbose: false,
            edge_utc: None,
        };
        let t = std::thread::spawn(move || hw.run());
        let deadline = Instant::now() + Duration::from_secs(10);
        let late = loop {
            std::thread::sleep(Duration::from_millis(100));
            let tb = status.timebase.lock().unwrap();
            if let Some(utc) = tb.utc(status.rx_frames.load(Ordering::Relaxed) as f64) {
                break unix_now() - utc;
            }
            assert!(Instant::now() < deadline, "no time for the frames");
        };
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
        assert!((0.24..0.45).contains(&late), "{late} s");
    }

    #[test]
    fn lost_frames_count_part_frames_whole() {
        assert_eq!(lost_frames(0, 12), 0);
        assert_eq!(lost_frames(96, 12), 1);
        assert_eq!(lost_frames(97, 12), 2);
        assert_eq!(lost_frames(8, 0), 1);
    }

    /// Mean phase step per sample of a complex stream (tone frequency / fs).
    fn cycles_per_sample(iq: &[Iq16]) -> f64 {
        let z: Vec<num_complex::Complex64> = iq
            .iter()
            .map(|s| num_complex::Complex64::new(s.i as f64, s.q as f64))
            .collect();
        let acc: num_complex::Complex64 = z.windows(2).map(|w| w[1] * w[0].conj()).sum();
        acc.arg() / (2.0 * std::f64::consts::PI)
    }

    #[test]
    fn wf_streams_with_generation_and_sequence() {
        // decim 128: fs 960 kHz (under the read cap, so nothing is lost);
        // the tone sits fs/8 above the centre
        let fs = ADC_HZ_HF / 128.0;
        let (tx, stop, t) = start(Scene::new().tone(F0 + fs / 8.0, -10.0));
        let (s, rx, _) = Subscriber::new(256);
        tx.send(HwCmd::SubscribeWf(s)).unwrap();
        let wf_start = |generation| HwCmd::WfPlan {
            slot: 0,
            views: vec![WfView {
                hz: F0,
                decim: 128,
                generation,
                fps: 20.0,
            }],
        };
        tx.send(wf_start(7)).unwrap();
        let mut prev: Option<Arc<WfBlock>> = None;
        let mut samples = 0;
        while samples < 100_000 {
            let b = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!((b.slot, b.generation), (0, 7));
            match &prev {
                None => assert_eq!(b.seq, 0),
                Some(p) => assert!(b.continues(p), "seq {} after {}", b.seq, p.seq),
            }
            if b.iq.len() > 100 {
                let c = cycles_per_sample(&b.iq);
                assert!((c - 0.125).abs() < 1e-3, "{c}");
            }
            samples += b.iq.len();
            prev = Some(b);
        }

        tx.send(HwCmd::WfPlan {
            slot: 0,
            views: vec![],
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        while rx.try_recv().is_ok() {}
        assert!(
            rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "stopped"
        );

        tx.send(wf_start(8)).unwrap();
        let b = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!((b.generation, b.seq), (8, 0));
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
    }

    #[test]
    fn a_wide_continuous_view_is_read_at_the_capped_rate() {
        let (tx, stop, t) = start(Scene::new().tone(F0, -10.0));
        let (s, rx, _) = Subscriber::new(1024);
        tx.send(HwCmd::SubscribeWf(s)).unwrap();
        // decim 8: 15.36 MS/s
        tx.send(HwCmd::WfPlan {
            slot: 0,
            views: vec![WfView {
                hz: F0,
                decim: 8,
                generation: 1,
                fps: 20.0,
            }],
        })
        .unwrap();
        let t0 = Instant::now();
        let mut samples = 0;
        while t0.elapsed() < Duration::from_secs(2) {
            if let Ok(b) = rx.recv_timeout(Duration::from_millis(100)) {
                samples += b.iq.len();
            }
        }
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
        // (the sim makes WF samples as they're read; hardware and the iq
        // backend lose the rest in their rings, as gaps)
        let rate = samples as f64 / 2.0;
        assert!((1.0e6..=1.6e6).contains(&rate), "{rate} S/s read");
    }

    #[test]
    fn wf_time_shares_a_slot_between_views() {
        // two views of the same tone: 1.92 MHz span centred on F0 (tone at
        // +fs/8) and 480 kHz centred 60 kHz below the tone (+fs/8 again)
        let fs1 = ADC_HZ_HF / 64.0;
        let fs2 = ADC_HZ_HF / 256.0;
        let tone = F0 + fs1 / 8.0;
        let (tx, stop, t) = start(Scene::new().tone(tone, -10.0));
        let (s, rx, _) = Subscriber::new(256);
        tx.send(HwCmd::SubscribeWf(s)).unwrap();
        let v = |generation, hz, decim| WfView {
            hz,
            decim,
            generation,
            fps: 10.0,
        };
        tx.send(HwCmd::WfPlan {
            slot: 1,
            views: vec![v(1, F0, 64), v(2, tone - fs2 / 8.0, 256)],
        })
        .unwrap();
        // per view: samples per capture, captures
        let mut shot = [0usize; 3];
        let mut shots = [0usize; 3];
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_millis(1050) {
            let Ok(b) = rx.recv_timeout(Duration::from_millis(100)) else {
                continue;
            };
            assert_eq!(b.slot, 1);
            let g = b.generation as usize;
            if b.gap_before {
                if shots[g] > 0 {
                    assert_eq!(shot[g], WF_BLOCK, "a whole block per capture");
                }
                shots[g] += 1;
                shot[g] = 0;
            }
            shot[g] += b.iq.len();
            if b.iq.len() > 100 {
                let c = cycles_per_sample(&b.iq);
                assert!((c - 0.125).abs() < 2e-3, "view {g}: {c}");
            }
        }
        stop.store(true, Ordering::Relaxed);
        t.join().unwrap().unwrap();
        // 10 captures a second each (both spans fill a block in < 20 ms)
        for g in [1, 2] {
            assert!((10..=12).contains(&shots[g]), "{shots:?}");
        }
    }

    #[test]
    fn read_pause_waits_for_the_rest_of_a_batch() {
        let fps = 48_000.0; // 240 frames per 5 ms batch
        assert_eq!(read_pause(0, fps), RX_BATCH);
        let p = read_pause(60, fps).as_secs_f64();
        assert!((p - 0.00375).abs() < 1e-9, "{p}");
        assert_eq!(read_pause(240, fps), Duration::ZERO);
        assert_eq!(read_pause(2000, fps), Duration::ZERO);
    }

    #[test]
    fn rate_monitor_reports_deficit_and_restarts_on_rate_change() {
        let mut m = RateMonitor::new(Duration::from_secs(1));
        let t0 = Instant::now();
        let ms = |k: u64| t0 + Duration::from_millis(k);
        // 48 kS/s nominal (122.88 MHz / 256 / 10); deliver 47 000/s
        assert_eq!(m.add(ms(0), 0, 10, 122.88e6), None);
        for k in 1..10 {
            assert_eq!(m.add(ms(k * 100), 4700, 10, 122.88e6), None);
        }
        let r = m.add(ms(1000), 4700, 10, 122.88e6).unwrap();
        assert_eq!(
            r,
            RateReport {
                got: 47_000.0,
                want: 48_000.0
            }
        );
        assert!((r.deficit() - 1.0 / 48.0).abs() < 1e-9);
        // rate change: the window restarts, nothing reported yet
        assert_eq!(m.add(ms(1100), 4800, 20, 122.88e6), None);
        let r = m.add(ms(2100), 24_000, 20, 122.88e6).unwrap();
        assert!((r.got - 24_000.0).abs() < 1e-6 && (r.want - 24_000.0).abs() < 1e-6);
        assert!(r.deficit().abs() < 1e-9);
    }
}
