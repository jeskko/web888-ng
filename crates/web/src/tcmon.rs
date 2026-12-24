// SPDX-License-Identifier: GPL-3.0-or-later
//! LF time-code stations watched on the receiver (`[timecode]`,
//! `doc/api.md` §8.5): one channelizer bin (60 kS/s complex) holds several
//! (at 60 kHz: MSF, RBU and DCF77). Per station:
//!
//! * a mixer puts its carrier at 0 Hz, a 128-tap filter (1 kHz) and
//!   decimation by 15 give 4 kS/s, shifted up 1 kHz as USB audio for the
//!   same decoder
//!   the page runs (`web888_timecode::Receiver`);
//! * each second's mean of the baseband: the carrier's level (dBFS in
//!   ~1 Hz) and phase; the phase's slope over the last minute is the
//!   carrier's frequency error, which is the ADC clock's (the carriers
//!   come from atomic clocks): `adc_ppm`, with no network involved;
//! * each minute decoded: how late its start is by the receiver's
//!   timebase (the path from the station, the receiver's delays and the
//!   clock's error).
//!
//! With a tuner of 64 receivers ([`CHANNELS_FROM`]) each station has an RX
//! channel of its own instead (12 kS/s, its carrier at 0 Hz: no mixer, a
//! filter a fifth as long and no bins to read), tuned by the nominal clock
//! ([`HwCmd::TuneNominal`]) so its carrier still shows the ADC clock's
//! error. "The bin" below is then the station's channel.
//!
//! Once a second the bin's spectrum (4096 points) gives the noise floor
//! (the median over the clean ±20 kHz, dBFS/Hz): per minute its median
//! and 90th percentile over the seconds (local bursts, such as power-line
//! meter traffic, raise the latter).
//!
//! The system's clocks against the ADC's (a few ppb, by the carriers):
//! each minute the bin's frame count against `CLOCK_MONOTONIC_RAW` (the
//! PS crystal as it runs, no NTP) and `CLOCK_REALTIME` (as NTP steers
//! it), each at the run that arrived soonest (least scheduling delay);
//! with the kernel's frequency correction and the SoC's temperature: how
//! the system clock would drift without NTP.
//!
//! At each UTC minute: a [`Report`] per station, to the metrics
//! ([`snapshot`]) and, with `log`, a JSON line to `timecode.log`.

use crate::session::Shared;
use num_complex::{Complex32, Complex64};
use std::f64::consts::PI;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use web888_config::Timecode;
use web888_core::leases::{Class, Lease};
use web888_dsp::binrx::{BinTap, TapMsg};
use web888_dsp::mixer::Mixer;
use web888_hw::{HwCmd, HwStatus};
use web888_radio::Iq32;
use web888_radio::block::RxBlock;
use web888_radio::chan::RX_SINE_FULL_SCALE;
use web888_timecode::{Event, Minute, Receiver, Station};

/// The decoders' audio rate and the carrier's tone in it.
const FS: f64 = 4_000.0;
const TONE: f64 = 1000.0;
/// The filter's length at a channelizer bin's 60 kS/s.
const TAPS_60K: usize = 128;
/// RX channels from which each station takes one of its own: enough left
/// for the listeners and skimmers.
const CHANNELS_FROM: usize = 64;
/// Frames of an RX channel handed to a monitor at a time (50 ms).
const CHANNEL_RUN: usize = 600;
/// The bin's clean half-width (Hz).
const CLEAN_HZ: f64 = 21_000.0;
const FFT_N: usize = 4096;
const LOG_MAX: u64 = 10 << 20;
/// Audio handed to a decoder at a time (1 s: each push sorts its last
/// 30 s of envelope, so pushes cost by their number).
const CHUNK: usize = FS as usize;
/// Seconds of the stream's reads that measure the system clock "now"
/// (`Timebase::recent`): ~20 µs of read jitter left, 10 s old.
pub const RECENT_S: usize = 20;
/// The carrier over the floor (dB in 1 Hz) for its frequency to count.
const MIN_SNR: f64 = 20.0;

/// One station's minute.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Report {
    /// UTC (s) of the minute's start (the receiver's clock).
    pub t: i64,
    pub station: String,
    /// The transmitter, where a station has two (WWV or WWVH): the latest
    /// minute's, when the receiver could tell.
    pub transmitter: Option<String>,
    /// The centre of the bin it is watched in (kHz).
    pub bin_khz: f64,
    /// The carrier: its mean level over the minute's seconds (dBFS, each
    /// second's coherent mean: ~1 Hz) and over the noise floor (dB in
    /// 1 Hz).
    pub carrier_dbfs: Option<f64>,
    pub snr_db_hz: Option<f64>,
    /// The keying's depth (dB), as the page shows it.
    pub keying_db: f64,
    /// A minute decoded and its checks passed; confirmed by an earlier one.
    /// Only a confirmed minute counts: the checks alone pass wrong times
    /// (DCF77's parity, hours off, seen on the unit).
    pub ok: bool,
    pub confirmed: bool,
    /// Seconds not read in the decoded minute.
    pub unread: Option<usize>,
    /// The confirmed minute's start, late by the receiver's clock (ms):
    /// the clock as it was at `at` (lately, not over the timebase's
    /// minutes-long fit: a clock being steered would be measured late).
    pub late_ms: Option<f64>,
    /// When the clock was as `late_ms` and `offset_ms` say (system
    /// time, s): the middle of the last [`RECENT_S`] seconds' reads.
    #[serde(skip)]
    pub at: Option<f64>,
    /// The ADC clock's error (ppm, + fast) from the carrier's frequency
    /// over the last minute.
    pub adc_ppm: Option<f64>,
    /// The same from the timebase (against the system clock: NTP).
    pub tb_ppm: Option<f64>,
    /// The bin's noise floor over the minute (dBFS/Hz).
    pub floor_dbfs_hz: Option<f64>,
    pub floor_p90_dbfs_hz: Option<f64>,
    /// The system's clocks over the last minute against the ADC clock
    /// (ppm, + fast; add `adc_ppm` for their error against UTC): the PS
    /// crystal as it runs (`CLOCK_MONOTONIC_RAW`) and the clock NTP
    /// steers (`CLOCK_REALTIME`).
    pub raw_ppm: Option<f64>,
    pub sys_ppm: Option<f64>,
    /// The kernel's frequency correction (NTP's: ppm) and the SoC's
    /// temperature (°C).
    pub kernel_freq_ppm: Option<f64>,
    pub temp_c: Option<f64>,
    /// The system clock's error by this station (ms, true minus system
    /// time: the confirmed minute's lateness less the path from the
    /// transmitter and the decoder's own delay) and its error (ms: the
    /// scatter over the last minutes, a standard deviation from their mean
    /// absolute deviation, with the calibration's uncertainty; or the
    /// minute's distance from their median if larger): what goes to
    /// [`crate::timesync`].
    pub offset_ms: Option<f64>,
    pub sigma_ms: Option<f64>,
    /// The station is shed (the monitor short of CPU, the skimmers already
    /// all shed): not decoded for now.
    pub shed: bool,
    /// The monitor's CPU over the last minute (% of a core).
    pub cpu_pct: Option<f64>,
}

/// The system's clocks against the bin's frame count, a minute at a time.
#[derive(Default)]
struct ClockMeter {
    /// This minute's soonest run: its offset (raw s − frames / rate), end
    /// frame, raw and real time.
    best: Option<(f64, u64, f64, f64)>,
    prev: Option<(u64, f64, f64)>,
}

impl ClockMeter {
    fn run(&mut self, end: u64, rate: f64) {
        let raw = crate::sysstat::clock_s(libc::CLOCK_MONOTONIC_RAW);
        let rt = crate::sysstat::clock_s(libc::CLOCK_REALTIME);
        let off = raw - end as f64 / rate;
        if self.best.is_none_or(|b| off < b.0) {
            self.best = Some((off, end, raw, rt));
        }
    }

    /// The minute's (raw, real) ppm against the ADC clock.
    fn minute(&mut self, rate: f64) -> (Option<f64>, Option<f64>) {
        let Some((_, f, raw, rt)) = self.best.take() else {
            return (None, None);
        };
        let prev = self.prev.replace((f, raw, rt));
        let Some((f0, raw0, rt0)) = prev else {
            return (None, None);
        };
        let adc = (f - f0) as f64 / rate;
        // at least half a minute (else a restart's first minute)
        if !(30.0..200.0).contains(&adc) {
            return (None, None);
        }
        let r = |v: f64| ((v / adc - 1.0) * 1e6 * 1e4).round() / 1e4;
        (Some(r(raw - raw0)), Some(r(rt - rt0)))
    }
}

/// What the metrics show: the last report per station, and the minute
/// counts.
#[derive(Clone, Debug, Default)]
pub struct State {
    pub reports: Vec<Report>,
    /// Per station: minutes confirmed, decoded but not confirmed, not
    /// decoded.
    pub counts: Vec<[u64; 3]>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The monitor's state (none: it doesn't run).
pub fn snapshot() -> Option<State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// A station's chain: mixer, decimator, decoder, the carrier's seconds.
struct Chain {
    station: Station,
    fc: f64,
    /// The station's carrier to 0 Hz (at 60 kHz most repeat within a few
    /// samples: MSF 1, RBU 9, DCF77 24); none when it is there already.
    mixer: Option<Mixer>,
    /// The filter's length.
    ntaps: usize,
    /// The mixed samples: the filter's history and the run's (linear, so
    /// each output's window is a slice); `next`: the index of the next
    /// output's newest sample.
    buf: Vec<Complex32>,
    next: usize,
    /// Decimated samples so far.
    n: u64,
    up: Complex64,
    up_step: Complex64,
    rx: Receiver,
    audio: Vec<f32>,
    /// The current second's sum and count; the seconds' (mid sample, mean).
    sec: (Complex64, usize),
    /// The second's power (EFR: FSK has no steady carrier to average).
    sec_pow: f64,
    secs: std::collections::VecDeque<(f64, Complex64)>,
    /// This UTC minute's: the carrier's seconds (amplitude), the minutes
    /// decoded.
    amps: Vec<f64>,
    minutes: Vec<Minute>,
    /// The path from the transmitter and the decoder's own delay (ms;
    /// none: no site or no receiver locator).
    delay_ms: Option<f64>,
    /// WWV/WWVH: each transmitter's path and decoder delay over
    /// `delay_ms` (WWV's); a minute counts when the receiver said which.
    tx_extra_ms: Vec<(&'static str, f64)>,
    /// The last confirmed minutes' lateness (ms), for the scatter.
    lates: std::collections::VecDeque<f64>,
    /// Not decoded for now (shedding).
    shed: bool,
    /// WWV/WWVH and BPM: AM, WWV's 100 Hz subcarrier or BPM's 1 kHz ticks
    /// read from the envelope (less its mean, `dc`), not the carrier.
    am: bool,
    dc: f64,
}

impl Chain {
    fn new(station: Station, fc: f64, centre: f64, rate: f64) -> Self {
        let mut c = Self::build(station, fc, centre, rate);
        if station == Station::Wwv {
            // the lowpass's gain at WWV's and WWVH's tones (AM: each
            // sideband against the carrier's), so their powers compare
            let h = lowpass(rate);
            let g = |f: f64| {
                h.iter()
                    .enumerate()
                    .map(|(k, &v)| Complex64::from_polar(v as f64, -2.0 * PI * f * k as f64 / rate))
                    .sum::<Complex64>()
                    .norm()
            };
            c.rx.set_tick_gain([g(1000.0), g(1200.0)]);
        }
        c
    }

    fn build(station: Station, fc: f64, centre: f64, rate: f64) -> Self {
        let u = 2.0 * PI * TONE / FS;
        let ntaps = taps(rate);
        Chain {
            station,
            fc,
            mixer: (fc != centre).then(|| Mixer::new(-(fc - centre) / rate)),
            ntaps,
            buf: vec![Complex32::default(); ntaps - 1],
            // the first output at the decimation's last input
            next: ntaps - 2 + (rate / FS).round() as usize,
            n: 0,
            up: Complex64::new(1.0, 0.0),
            up_step: Complex64::new(u.cos(), u.sin()),
            rx: Receiver::new(
                station,
                FS,
                // WWV's 100 Hz subcarrier; BPM's 1 kHz ticks are TONE
                if station == Station::Wwv { 100.0 } else { TONE },
                0.0,
            ),
            audio: Vec::with_capacity(CHUNK + 4096),
            sec: (Complex64::default(), 0),
            sec_pow: 0.0,
            secs: Default::default(),
            amps: Vec::new(),
            minutes: Vec::new(),
            delay_ms: None,
            tx_extra_ms: Vec::new(),
            lates: Default::default(),
            shed: false,
            am: matches!(station, Station::Wwv | Station::Bpm),
            dc: 0.0,
        }
    }

    fn push(&mut self, iq: &[Complex32], decim: usize, taps: &[f32]) {
        let start = self.buf.len();
        if let Some(m) = &mut self.mixer {
            self.buf.resize(start + iq.len(), Complex32::default());
            m.run(iq, &mut self.buf[start..]);
        } else {
            self.buf.extend_from_slice(iq);
        }
        while self.next < self.buf.len() {
            let w0 = self.next + 1 - self.ntaps;
            self.next += decim;
            let acc = web888_dsp::fir::dot_real(&self.buf[w0..w0 + self.ntaps], taps);
            let y = Complex64::new(acc.re as f64, acc.im as f64);
            self.n += 1;
            self.sec.0 += y;
            self.sec_pow += y.norm_sqr();
            self.sec.1 += 1;
            if self.sec.1 == FS as usize {
                let mean = self.sec.0 / FS;
                let mid = self.n as f64 - FS / 2.0;
                self.secs.push_back((mid, mean));
                while self.secs.len() > 60 {
                    self.secs.pop_front();
                }
                // the carrier's level: the coherent mean (~1 Hz); FSK's
                // tones: the power
                self.amps.push(if self.station.is_efr() {
                    (self.sec_pow / FS).sqrt()
                } else {
                    mean.norm()
                });
                self.sec = (Complex64::default(), 0);
                self.sec_pow = 0.0;
            }
            if self.am {
                let e = y.norm() / RX_SINE_FULL_SCALE;
                self.dc += (e - self.dc) / FS;
                self.audio.push((e - self.dc) as f32);
            } else {
                self.audio
                    .push(((y * self.up).re / RX_SINE_FULL_SCALE) as f32);
            }
            self.up *= self.up_step;
        }
        // keep the history only (now and then: the copy costs by its size)
        let keep = self.next + 1 - self.ntaps;
        if keep >= 4096 {
            self.buf.drain(..keep);
            self.next -= keep;
        }
        // back on the unit circle
        self.up /= self.up.norm();
        // the decoder in chunks (`CHUNK`): the bin comes in runs of a few
        // dozen samples
        if self.audio.len() < CHUNK {
            return;
        }
        self.rx.push(&self.audio);
        self.audio.clear();
        for e in self.rx.poll() {
            if let Event::Minute(m) = e {
                self.minutes.push(m);
            }
        }
    }

    /// The carrier's frequency error (ppm of its frequency, + when the
    /// ADC clock is fast) from the last minute's seconds: the phase's
    /// slope, weighted by each second's power.
    fn ppm(&self) -> Option<f64> {
        if self.secs.len() < 30 {
            return None;
        }
        let mut ph = Vec::with_capacity(self.secs.len());
        let mut last: Option<f64> = None;
        for &(t, m) in &self.secs {
            let mut a = m.arg();
            if let Some(l) = last {
                a = l + (a - l + PI).rem_euclid(2.0 * PI) - PI;
            }
            last = Some(a);
            ph.push((t / FS, a, m.norm_sqr()));
        }
        let sw: f64 = ph.iter().map(|p| p.2).sum();
        if sw <= 0.0 {
            return None;
        }
        let mx = ph.iter().map(|p| p.2 * p.0).sum::<f64>() / sw;
        let my = ph.iter().map(|p| p.2 * p.1).sum::<f64>() / sw;
        let sxx: f64 = ph.iter().map(|p| p.2 * (p.0 - mx).powi(2)).sum();
        let sxy: f64 = ph.iter().map(|p| p.2 * (p.0 - mx) * (p.1 - my)).sum();
        if sxx <= 0.0 {
            return None;
        }
        let hz = sxy / sxx / (2.0 * PI);
        // a carrier appearing low: the ADC clock fast
        Some(-hz / self.fc * 1e6)
    }
}

/// The decimating filter's length at `rate`: the same time, hence the same
/// response, at any (2.1 ms).
fn taps(rate: f64) -> usize {
    (TAPS_60K as f64 * rate / 60_000.0).round() as usize
}

/// The decimating filter: windowed sinc (Blackman), 1 kHz cut-off at
/// `rate`, unity gain.
fn lowpass(rate: f64) -> Vec<f32> {
    let fc = 1000.0 / rate;
    let n = taps(rate);
    let m = (n - 1) as f64;
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let x = i as f64 - m / 2.0;
            let s = if x == 0.0 {
                2.0 * fc
            } else {
                (2.0 * PI * fc * x).sin() / (PI * x)
            };
            let w = 0.42 - 0.5 * (2.0 * PI * i as f64 / m).cos()
                + 0.08 * (4.0 * PI * i as f64 / m).cos();
            s * w
        })
        .collect();
    let g: f64 = h.iter().sum();
    h.iter_mut().for_each(|v| *v /= g);
    h.into_iter().map(|v| v as f32).collect()
}

/// Confirmed minutes kept per station for its scatter.
const LATES: usize = 15;
/// A station's scatter before it has `LATES / 3` minutes (ms): little
/// weight until it shows its own.
const SCATTER_PRIOR_MS: f64 = 3.0;
/// The least scatter assumed (ms).
const SCATTER_MIN_MS: f64 = 0.1;
/// A minute's deviation counts at most this much (ms).
const SCATTER_CAP_MS: f64 = 20.0;

/// The decoder's and receiver's delay for a station (ms;
/// [`Station::calibration`]).
fn decoder_ms(s: Station) -> Option<f64> {
    s.calibration().map(|c| c.delay_ms)
}

/// A minute's error (ms): the station's scatter and its calibration's
/// uncertainty together, or the minute's own distance from the station's
/// recent median when that is larger (at dusk and dawn a station's
/// arrival moves within minutes, before its scatter shows it).
fn minute_sigma(s: Station, lates: &std::collections::VecDeque<f64>, late: f64) -> f64 {
    let cal = s.calibration().map_or(SCATTER_PRIOR_MS, |c| c.sigma_ms);
    let sc = scatter(lates);
    let base = (sc * sc + cal * cal).sqrt();
    if lates.len() < LATES / 3 {
        return base;
    }
    let mut a: Vec<f64> = lates.iter().copied().collect();
    let mid = a.len() / 2;
    let med = *a.select_nth_unstable_by(mid, f64::total_cmp).1;
    base.max((late - med).abs().min(SCATTER_CAP_MS))
}

/// The time from a transmitter at `site` to `rx` (lat, lon °, ms): LF's
/// ground wave over the great circle; HF's (`sky`) sky wave, hops off a
/// layer at 300 km, each at most 3500 km (one hop at 785 km is 0.7 ms
/// longer than the ground; the layer's height moves it ±0.2 ms).
fn path_ms(site: (f64, f64), rx: (f64, f64), sky: bool) -> f64 {
    let r = |d: f64| d.to_radians();
    let (la1, lo1, la2, lo2) = (r(site.0), r(site.1), r(rx.0), r(rx.1));
    let h = ((la2 - la1) / 2.0).sin().powi(2)
        + la1.cos() * la2.cos() * ((lo2 - lo1) / 2.0).sin().powi(2);
    const R: f64 = 6371.0;
    let km = 2.0 * h.sqrt().asin() * R;
    if sky {
        const LAYER: f64 = 300.0;
        let hops = (km / 3500.0).ceil().max(1.0);
        let th = km / (2.0 * hops * R);
        let leg = (R * R + (R + LAYER).powi(2) - 2.0 * R * (R + LAYER) * th.cos()).sqrt();
        return 2.0 * hops * leg / 299.792_458;
    }
    // c, slowed ~0.03 % over ground
    km / 299.792_458 / 0.9997
}

/// A standard deviation from the mean absolute deviation from the
/// median (ms; each deviation at most `SCATTER_CAP_MS`, so one wild
/// minute counts little). Not the median absolute deviation: DCF77's and
/// MSF's minutes come in two values 5 ms apart (their keying's steps),
/// and with most at one of them that reads near 0 (0.19 ms on the unit).
fn scatter(v: &std::collections::VecDeque<f64>) -> f64 {
    if v.len() < LATES / 3 {
        return SCATTER_PRIOR_MS;
    }
    let mut a: Vec<f64> = v.iter().copied().collect();
    let mid = a.len() / 2;
    let med = *a.select_nth_unstable_by(mid, f64::total_cmp).1;
    let mad = a
        .iter()
        .map(|x| (x - med).abs().min(SCATTER_CAP_MS))
        .sum::<f64>()
        / a.len() as f64;
    (1.2533 * mad).max(SCATTER_MIN_MS)
}

/// The station's carrier nearest `centre`, within a bin's clean part of it.
fn carrier_near(st: Station, centre: f64) -> Option<f64> {
    st.carriers()
        .iter()
        .copied()
        .filter(|c| (c - centre).abs() <= CLEAN_HZ)
        .min_by(|a, b| (a - centre).abs().total_cmp(&(b - centre).abs()))
}

/// The stations and the bin, from the bin source.
pub struct Monitor {
    chains: Vec<Chain>,
    centre: f64,
    rate: f64,
    decim: usize,
    taps: Vec<f32>,
    /// The frame the chains started at.
    frame0: u64,
    next: Option<u64>,
    /// The floor: the second's frames for the FFT, the seconds' floors.
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    fbuf: Vec<Complex32>,
    floors: Vec<f64>,
    since_fft: u64,
    /// Frames a second (the floor's FFT is at each second's start).
    rate_frames: u64,
    /// The run as complex floats (kept: no allocation per run).
    z: Vec<Complex32>,
    minute: Option<i64>,
    pub counts: Vec<[u64; 3]>,
    /// Breaks in the frames (data lost: the monitor behind).
    pub gaps: u64,
}

impl Monitor {
    /// `stations` in a bin at `centre` Hz of `rate` S/s; the ones whose
    /// carrier isn't within the clean part are refused.
    pub fn new(stations: &[String], centre: f64, rate: f64) -> Result<Self, String> {
        let decim = (rate / FS).round() as usize;
        if decim == 0 || (decim as f64 * FS - rate).abs() > 1e-6 {
            return Err(format!(
                "the bin's rate {rate} S/s isn't a multiple of {FS}"
            ));
        }
        let mut chains = Vec::new();
        for s in stations {
            let st = Station::from_name(s).ok_or_else(|| format!("unknown station {s:?}"))?;
            // the nearest (JJY's 40 kHz is within reach of a bin at 60)
            let fc = carrier_near(st, centre)
                .ok_or_else(|| format!("{s}: no carrier within {CLEAN_HZ} Hz of {centre} Hz"))?;
            chains.push(Chain::new(st, fc, centre, rate));
        }
        let window: Vec<f32> = (0..FFT_N)
            .map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / FFT_N as f64).cos()) as f32)
            .collect();
        Ok(Monitor {
            counts: vec![[0; 3]; chains.len()],
            chains,
            centre,
            rate,
            decim,
            taps: lowpass(rate),
            frame0: 0,
            next: None,
            fft: web888_fft::plan(FFT_N, false),
            window,
            fbuf: Vec::with_capacity(FFT_N),
            floors: Vec::new(),
            since_fft: 0,
            rate_frames: rate.round() as u64,
            z: Vec::new(),
            minute: None,
            gaps: 0,
        })
    }

    /// The receiver's position (lat, lon °): the stations' paths, hence
    /// their offsets ([`Report::offset_ms`]).
    pub fn set_receiver(&mut self, rx: (f64, f64)) {
        for c in &mut self.chains {
            let sky = c.fc > 2e6;
            let tx = c.station.transmitters();
            c.delay_ms = c
                .station
                .site(c.fc)
                .or(tx.first().map(|t| t.1))
                .and_then(|s| Some(path_ms(s, rx, sky) + decoder_ms(c.station)?));
            c.tx_extra_ms = tx
                .iter()
                .map(|&(n, s)| (n, path_ms(s, rx, sky) - path_ms(tx[0].1, rx, sky)))
                .collect();
        }
    }

    /// The stations decoded: index, scatter of their minutes (ms;
    /// infinite without any).
    pub fn active(&self) -> Vec<(usize, f64)> {
        (0..self.chains.len())
            .filter(|&i| !self.chains[i].shed)
            .map(|i| match &self.chains[i].lates {
                l if l.is_empty() => (i, f64::INFINITY),
                l => (i, scatter(l)),
            })
            .collect()
    }

    /// Shed station `i` (or not): its name.
    pub fn set_shed(&mut self, i: usize, shed: bool) -> String {
        self.chains[i].shed = shed;
        self.chains[i].station.name().into()
    }

    /// Its (first) station's name and carrier.
    fn first(&self) -> (&'static str, f64) {
        (self.chains[0].station.name(), self.chains[0].fc)
    }

    /// The next frames don't follow the last ones, and that is no loss.
    fn restart(&mut self) {
        self.next = None;
        self.minute = None;
    }

    pub fn any_shed(&self) -> bool {
        self.chains.iter().any(|c| c.shed)
    }

    /// Decode a shed station again (the least scattered first): its name.
    pub fn resume_one(&mut self) -> Option<String> {
        let i = (0..self.chains.len())
            .filter(|&i| self.chains[i].shed)
            .min_by(|&a, &b| {
                scatter(&self.chains[a].lates).total_cmp(&scatter(&self.chains[b].lates))
            })?;
        let c = &mut self.chains[i];
        // from scratch: its decoder missed the time it was shed
        let (d, l, x) = (
            c.delay_ms,
            std::mem::take(&mut c.lates),
            std::mem::take(&mut c.tx_extra_ms),
        );
        *c = Chain::new(c.station, c.fc, self.centre, self.rate);
        (c.delay_ms, c.lates, c.tx_extra_ms) = (d, l, x);
        Some(c.station.name().into())
    }

    /// The stations and their carriers, for the log.
    pub fn describe(&self) -> String {
        self.chains
            .iter()
            .map(|c| format!("{} {:.3} kHz", c.station.name(), c.fc / 1e3))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Frames `first..` of the bin; `utc` maps a bin frame (fractional) to
    /// UTC, `recent` gives the system clock lately as (frame, time), for
    /// the stream's true rate in frames/s (`Timebase::recent`). The
    /// minutes that ended, one report per station.
    pub fn push(
        &mut self,
        first: u64,
        iq: &[Iq32],
        utc: impl Fn(f64) -> Option<f64>,
        recent: impl Fn(f64) -> Option<(f64, f64)>,
        tb_ppm: Option<f64>,
    ) -> Vec<Report> {
        if self.next != Some(first) {
            // a gap: start again
            if self.next.is_some() {
                self.gaps += 1;
            }
            for c in &mut self.chains {
                let (d, l, sh, x) = (
                    c.delay_ms,
                    std::mem::take(&mut c.lates),
                    c.shed,
                    std::mem::take(&mut c.tx_extra_ms),
                );
                *c = Chain::new(c.station, c.fc, self.centre, self.rate);
                (c.delay_ms, c.lates, c.shed, c.tx_extra_ms) = (d, l, sh, x);
            }
            self.frame0 = first;
            self.fbuf.clear();
            self.since_fft = 0;
        }
        self.next = Some(first + iq.len() as u64);
        let mut z = std::mem::take(&mut self.z);
        z.clear();
        z.extend(iq.iter().map(|s| Complex32::new(s.i as f32, s.q as f32)));
        // the floor: FFT_N frames at the start of each second
        let mut i = 0;
        while i < z.len() {
            let left = (z.len() - i) as u64;
            let n = if self.since_fft < FFT_N as u64 {
                let n = left.min(FFT_N as u64 - self.since_fft);
                self.fbuf.extend_from_slice(&z[i..i + n as usize]);
                if self.fbuf.len() == FFT_N {
                    self.floor();
                }
                n
            } else {
                left.min(self.rate_frames - self.since_fft)
            };
            i += n as usize;
            self.since_fft += n;
            if self.since_fft >= self.rate_frames {
                self.since_fft = 0;
            }
        }
        for c in self.chains.iter_mut().filter(|c| !c.shed) {
            c.push(&z, self.decim, &self.taps);
        }
        self.z = z;
        // the minute by the receiver's clock
        let end = first + iq.len() as u64;
        let Some(now) = utc(end as f64) else {
            return vec![];
        };
        let m = (now / 60.0).floor() as i64;
        let prev = self.minute.replace(m);
        match prev {
            Some(p) if p != m => self.reports(p * 60, &utc, &recent, tb_ppm),
            _ => vec![],
        }
    }

    fn floor(&mut self) {
        let mut b: Vec<Complex32> = self
            .fbuf
            .iter()
            .zip(&self.window)
            .map(|(x, w)| x * w)
            .collect();
        self.fbuf.clear();
        self.fft.process(&mut b);
        let w2: f64 = self.window.iter().map(|w| (*w as f64).powi(2)).sum();
        let df = self.rate / FFT_N as f64;
        // the clean ±20 kHz (a channelizer bin), or 80 % of a narrower
        // stream (a KiwiSDR's 12 kS/s): bins 0..k and N-k..N
        let k = (20_000.0f64.min(0.4 * self.rate) / df) as usize;
        let mut p: Vec<f64> = b[..k]
            .iter()
            .chain(&b[FFT_N - k..])
            .map(|x| (x.norm_sqr() as f64) / w2 / self.rate)
            .collect();
        let mid = p.len() / 2;
        let med = *p.select_nth_unstable_by(mid, f64::total_cmp).1;
        let fs2 = RX_SINE_FULL_SCALE * RX_SINE_FULL_SCALE;
        self.floors.push(10.0 * (med / fs2).max(1e-30).log10());
    }

    fn reports(
        &mut self,
        t: i64,
        utc: &impl Fn(f64) -> Option<f64>,
        recent: &impl Fn(f64) -> Option<(f64, f64)>,
        tb_ppm: Option<f64>,
    ) -> Vec<Report> {
        let mut fl = std::mem::take(&mut self.floors);
        fl.sort_by(f64::total_cmp);
        let floor = (!fl.is_empty()).then(|| fl[fl.len() / 2]);
        let p90 = (!fl.is_empty()).then(|| fl[(fl.len() * 9 / 10).min(fl.len() - 1)]);
        // the stream's true rate: the atomic carriers' (their median), else
        // the timebase's (against the system clock), else nominal
        let mut cp: Vec<f64> = self
            .chains
            .iter()
            .filter(|c| c.station.atomic() && !c.amps.is_empty())
            .filter(|c| {
                let a = c.amps.iter().sum::<f64>() / c.amps.len() as f64;
                let db = 20.0 * (a / RX_SINE_FULL_SCALE).max(1e-15).log10();
                floor.is_some_and(|f| db - f > MIN_SNR)
            })
            .filter_map(|c| c.ppm())
            .collect();
        cp.sort_by(f64::total_cmp);
        let ppm = cp.get(cp.len() / 2).copied().or(tb_ppm).unwrap_or(0.0);
        let rate = self.rate * (1.0 + ppm * 1e-6);
        // the system clock lately: frames to its time
        let anchor = recent(rate);
        let now = |f: f64| anchor.map(|(fa, sa)| sa + (f - fa) / rate);
        let mut out = Vec::new();
        for (i, c) in self.chains.iter_mut().enumerate() {
            let amps = std::mem::take(&mut c.amps);
            let carrier = (!amps.is_empty()).then(|| {
                let a = amps.iter().sum::<f64>() / amps.len() as f64;
                20.0 * (a / RX_SINE_FULL_SCALE).max(1e-15).log10()
            });
            let minutes = std::mem::take(&mut c.minutes);
            let best = minutes
                .iter()
                .rev()
                .find(|m| m.ok && m.confirmed)
                .or_else(|| minutes.iter().rev().find(|m| m.ok))
                .or(minutes.last());
            let ok = best.is_some_and(|m| m.ok);
            let confirmed = best.is_some_and(|m| m.ok && m.confirmed);
            // the confirmed ones' lateness, their median (EFR: up to six
            // telegrams a minute)
            let mut lates: Vec<f64> = minutes
                .iter()
                .filter(|m| m.ok && m.confirmed)
                .filter_map(|m| {
                    // its first sample's bin frame: the newest frame in
                    // the decimated sample (the last of its `decim`), back
                    // by the filter's delay
                    let f = self.frame0 as f64 + (m.t * FS + 1.0) * self.decim as f64
                        - 1.0
                        - (self.taps.len() - 1) as f64 / 2.0;
                    let u = now(f).or_else(|| utc(f))?;
                    // a station without a time code (BPM): the minute
                    // nearest the clock, when the clock is that close
                    // WWV/WWVH: as if from the first (WWV), when known
                    let extra = if c.tx_extra_ms.is_empty() {
                        0.0
                    } else {
                        let t = m.transmitter?;
                        c.tx_extra_ms.iter().find(|x| x.0 == t)?.1
                    };
                    let mu = if m.named {
                        m.utc as f64
                    } else {
                        let r = (u / 60.0).round() * 60.0;
                        if (u - r).abs() > 20.0 {
                            return None;
                        }
                        r
                    };
                    Some((u - mu) * 1e3 - extra)
                })
                .collect();
            lates.sort_by(f64::total_cmp);
            let late_ms = (!lates.is_empty()).then(|| {
                let n = lates.len();
                let v = if n % 2 == 1 {
                    lates[n / 2]
                } else {
                    (lates[n / 2 - 1] + lates[n / 2]) / 2.0
                };
                (v * 100.0).round() / 100.0
            });
            let mut offset_ms = None;
            let mut sigma_ms = None;
            if let Some(l) = late_ms {
                // against the minutes before it
                let sg = minute_sigma(c.station, &c.lates, l);
                c.lates.push_back(l);
                while c.lates.len() > LATES {
                    c.lates.pop_front();
                }
                // through the recent reads only (the fit lags a steered clock)
                offset_ms = c
                    .delay_ms
                    .filter(|_| anchor.is_some())
                    .map(|d| ((d - l) * 1e3).round() / 1e3);
                sigma_ms = Some((sg * 1e3).round() / 1e3);
            }
            if !c.shed {
                self.counts[i][match (ok, confirmed) {
                    (true, true) => 0,
                    (true, false) => 1,
                    _ => 2,
                }] += 1;
            }
            let r3 = |v: f64| (v * 1e3).round() / 1e3;
            let r1 = |v: f64| (v * 10.0).round() / 10.0;
            out.push(Report {
                t,
                station: c.station.name().into(),
                transmitter: best.and_then(|m| m.transmitter).map(String::from),
                bin_khz: self.centre / 1e3,
                carrier_dbfs: carrier.map(r1),
                snr_db_hz: carrier.zip(floor).map(|(c, f)| r1(c - f)),
                keying_db: r1(c.rx.level as f64),
                ok,
                confirmed,
                unread: best.map(|m| m.symbols.chars().filter(|&s| s == '?').count()),
                late_ms,
                at: anchor.map(|a| a.1).filter(|_| late_ms.is_some()),
                // a carrier well above the floor only (else its phase is noise)
                adc_ppm: c
                    .ppm()
                    .filter(|_| c.station.atomic())
                    .filter(|_| carrier.zip(floor).is_some_and(|(c, f)| c - f > MIN_SNR))
                    .map(r3),
                tb_ppm: tb_ppm.map(r3),
                floor_dbfs_hz: floor.map(r1),
                floor_p90_dbfs_hz: p90.map(r1),
                raw_ppm: None,
                sys_ppm: None,
                kernel_freq_ppm: None,
                temp_c: None,
                offset_ms,
                sigma_ms,
                shed: c.shed,
                cpu_pct: None,
            });
        }
        out
    }
}

/// Start watching (`[timecode] enabled`): a thread on the bin tap.
/// `locator`: the receiver's (`[station]`), for the paths from the
/// transmitters. Stations whose carrier is in the clean part of the bin
/// at `centre_hz` are watched there, others in the bin nearest their
/// carrier (EFR's at 129-139 kHz: the 120 kHz bin): a bin each costs
/// its own floor and mixing.
/// `hw`: where the ADC clock's correction goes (`correct_clock`).
pub fn spawn(
    sh: &Arc<Shared>,
    cfg: Timecode,
    locator: &str,
    state_dir: PathBuf,
    hw: std::sync::mpsc::Sender<HwCmd>,
) -> std::io::Result<()> {
    if !cfg.enabled {
        return Ok(());
    }
    let Some(tap) = sh.waterfalls.tap().cloned() else {
        eprintln!("timecode: needs the channelizer's bins; not watching");
        return Ok(());
    };
    let caps = tap.caps();
    let main = crate::wideiq::nearest_bin(&caps, cfg.centre_hz);
    let rx = crate::kiwi::locator_pos(locator);
    // the config's stations, else the region's
    let names: Vec<String> = if !cfg.stations.is_empty() {
        cfg.stations.clone()
    } else {
        match Station::for_region(&cfg.region, rx) {
            Some(v) => v.iter().map(|s| s.name().to_string()).collect(),
            None if cfg.region == "auto" => {
                eprintln!("timecode: region \"auto\" needs [station] locator; not watching");
                return Ok(());
            }
            None => {
                eprintln!("timecode: unknown region {:?}; not watching", cfg.region);
                return Ok(());
            }
        }
    };
    if names.is_empty() {
        eprintln!(
            "timecode: no station within reach ({}); not watching",
            cfg.region
        );
        return Ok(());
    }
    // the stations by bin, in the config's order
    let mut groups: Vec<(usize, Vec<String>)> = Vec::new();
    for name in &names {
        let Some(st) = Station::from_name(name) else {
            eprintln!("timecode: unknown station {name:?}; not watching it");
            continue;
        };
        let near = |b: usize| {
            st.carriers()
                .iter()
                .any(|c| (c - caps.freq(b)).abs() <= CLEAN_HZ)
        };
        // the main bin, then one already watched, then the nearest
        let bin = if near(main) {
            main
        } else if let Some(g) = groups.iter().find(|g| near(g.0)) {
            g.0
        } else {
            st.carriers()
                .iter()
                .map(|&c| crate::wideiq::nearest_bin(&caps, c))
                .find(|&b| near(b))
                .unwrap_or(main)
        };
        match groups.iter_mut().find(|g| g.0 == bin) {
            Some(g) => g.1.push(name.clone()),
            None => groups.push((bin, vec![name.clone()])),
        }
    }
    if rx.is_none() {
        eprintln!("timecode: no [station] locator: no offsets for the system clock");
    }
    let channels = sh.channels.channels() >= CHANNELS_FROM;
    if channels {
        // each station alone, its carrier at the centre
        let all = std::mem::take(&mut groups);
        for name in all
            .into_iter()
            .flat_map(|(b, v)| v.into_iter().map(move |n| (b, n)))
        {
            groups.push((name.0, vec![name.1]));
        }
    }
    let mut mons = Vec::new();
    let mut leases = Vec::new();
    for (bin, names) in groups {
        if channels {
            let Some(fc) =
                Station::from_name(&names[0]).and_then(|st| carrier_near(st, caps.freq(bin)))
            else {
                eprintln!(
                    "timecode: {}: no carrier in reach; not watching it",
                    names[0]
                );
                continue;
            };
            let rate = web888_radio::chan::rx_rate(sh.radio.adc_hz, sh.rx_r2);
            match Monitor::new(&names, fc, rate) {
                Ok(mut m) => {
                    if let Some(rx) = rx {
                        m.set_receiver(rx);
                    }
                    eprintln!("timecode: {} on an RX channel", m.describe());
                    leases.push(Some(channel_for(&sh.channels, &m)));
                    mons.push((mons.len(), m));
                }
                Err(e) => eprintln!("timecode: {e}; not watching it"),
            }
            continue;
        }
        let centre = caps.freq(bin);
        match Monitor::new(&names, centre, caps.frame_rate) {
            Ok(mut m) => {
                if let Some(rx) = rx {
                    m.set_receiver(rx);
                }
                eprintln!(
                    "timecode: {} in the bin at {:.0} kHz",
                    m.describe(),
                    centre / 1e3
                );
                mons.push((bin, m));
            }
            Err(e) => eprintln!("timecode: {e}; not watching those"),
        }
    }
    if mons.is_empty() {
        return Ok(());
    }
    *STATE.lock().unwrap() = Some(State::default());
    let log = cfg.log.then(|| state_dir.join("timecode.log"));
    std::thread::Builder::new().name("timecode".into()).spawn({
        let live = sh.live.clone();
        let locator = locator.to_string();
        let status = sh.status.clone();
        let blocks = channels.then(|| {
            let (sub, rx, _) = web888_hw::Subscriber::new(128);
            let _ = hw.send(HwCmd::SubscribeRx(sub));
            rx
        });
        let out = Out {
            sh: sh.clone(),
            channels,
            yielding: Yielding::default(),
            other: OtherTime::new()?,
            looked: None,
            locator,
            log,
            clocks: ClockMeter::default(),
            shedding: Shedding::default(),
            cpu0: None,
            minute: 0,
            last: vec![Vec::new(); mons.len()],
            corr: ClockCorr::new(hw, live),
        };
        move || match blocks {
            Some(rx) => run_channels(&status, &rx, mons, leases, out),
            None => run(tap, mons, out),
        }
    })?;
    Ok(())
}

/// Data lost this many times within `LOSS_WINDOW`, with no skimmer band
/// left to shed: the monitor sheds a station of its own.
const LOSSES_TO_SHED: usize = 3;
const LOSS_WINDOW: Duration = Duration::from_secs(600);
/// A shed station comes back after this long without a loss (and as
/// long after the last change).
const RESUME_AFTER: Duration = Duration::from_secs(1800);

/// The monitor's place in the load shedding: it ranks above the FT8/FT4
/// skimmers (their decoders run at idle priority, below it), so when it
/// loses data (its queue from the bin reader overflowed: it fell behind)
/// it asks them to shed bands ([`web888_skim::shed::press`]); with none
/// left to shed and the losses going on, it sheds its own noisiest
/// station, keeping one.
#[derive(Default)]
struct Shedding {
    gaps: u64,
    losses: std::collections::VecDeque<std::time::Instant>,
    last_change: Option<std::time::Instant>,
}

impl Shedding {
    /// `yielded`: stations are shed for others' sake ([`Yielding`]), and
    /// come back by its rules first.
    fn check(&mut self, mons: &mut [(usize, Monitor)], yielded: bool) {
        use web888_skim::events::{Level, emit};
        let now = std::time::Instant::now();
        let since = |t: Option<std::time::Instant>| t.map_or(Duration::MAX, |t| now - t);
        let gaps: u64 = mons.iter().map(|m| m.1.gaps).sum();
        if gaps > self.gaps {
            self.gaps = gaps;
            web888_skim::shed::press();
            self.losses.push_back(now);
        }
        while self.losses.front().is_some_and(|&t| now - t > LOSS_WINDOW) {
            self.losses.pop_front();
        }
        if self.losses.len() >= LOSSES_TO_SHED
            && !web888_skim::shed::bands_left()
            && since(self.last_change) >= Duration::from_secs(60)
            && let Some((k, i)) = noisiest(mons)
        {
            let name = mons[k].1.set_shed(i, true);
            emit(
                Level::Notice,
                "timecode",
                format!("shed {name}: the monitor is short of CPU"),
            );
            self.last_change = Some(now);
            self.losses.clear();
        }
        if !yielded
            && since(self.losses.back().copied()) >= RESUME_AFTER
            && since(self.last_change) >= RESUME_AFTER
            && let Some(m) = mons.iter_mut().find(|m| m.1.any_shed())
            && let Some(name) = m.1.resume_one()
        {
            emit(Level::Notice, "timecode", format!("resume {name}"));
            self.last_change = Some(now);
        }
    }
}

fn thread_cpu_s() -> f64 {
    crate::sysstat::clock_s(libc::CLOCK_THREAD_CPUTIME_ID)
}

/// Minutes of the stations' `adc_ppm` the correction is the median of,
/// and how many must have one.
const CORR_MINUTES: usize = 10;
const CORR_MIN: usize = 5;
/// Carriers above this (Hz) don't correct the clock: their phase, read
/// once a second, turns by more than half a cycle from 0.05 ppm at 10 MHz
/// (0.5 / 10 MHz), so the ppm comes out wrong by multiples of 0.1; and
/// the ionosphere shifts them by as much.
const CORR_MAX_HZ: f64 = 1e6;

/// The ADC clock's correction by the stations' carriers (`[timecode]
/// correct_clock`): each minute's median across the atomic stations,
/// and the median of the last `CORR_MINUTES` such minutes to the hw
/// thread (which applies it only without a PPS).
struct ClockCorr {
    hw: std::sync::mpsc::Sender<HwCmd>,
    live: tokio::sync::watch::Receiver<Arc<web888_config::Config>>,
    /// Each minute's stations (minute's UTC, their ppm).
    minutes: std::collections::VecDeque<(i64, Vec<f64>)>,
    /// A correction was sent (and not withdrawn).
    sent: bool,
}

impl ClockCorr {
    fn new(
        hw: std::sync::mpsc::Sender<HwCmd>,
        live: tokio::sync::watch::Receiver<Arc<web888_config::Config>>,
    ) -> Self {
        ClockCorr {
            hw,
            live,
            minutes: Default::default(),
            sent: false,
        }
    }

    /// Reports in (a bin's minute each); the correction sent or
    /// withdrawn as the live config says.
    fn reports(&mut self, reports: &[(usize, Report)]) {
        for (_, r) in reports {
            let Some(p) = r.adc_ppm else { continue };
            if !corrects(&r.station) {
                continue;
            }
            match self.minutes.iter_mut().find(|m| m.0 == r.t) {
                Some(m) => m.1.push(p),
                None => self.minutes.push_back((r.t, vec![p])),
            }
        }
        // the last minutes only (after a gap, none of the older ones; and
        // after the host's clock was set back, none of the "later" ones,
        // which would keep every new minute out)
        if let Some(now) = reports.iter().map(|(_, r)| r.t).max() {
            self.minutes
                .retain(|m| (m.0 - now).abs() < 60 * CORR_MINUTES as i64);
        }
        let on = self.live.borrow().timecode.correct_clock;
        if on {
            if let Some(ppm) = self.estimate() {
                let _ = self.hw.send(HwCmd::ClockRef { ppm: Some(ppm) });
                self.sent = true;
            }
        } else if self.sent {
            let _ = self.hw.send(HwCmd::ClockRef { ppm: None });
            self.sent = false;
        }
    }

    /// The median of the minutes' medians, once `CORR_MIN` minutes have
    /// one.
    fn estimate(&self) -> Option<f64> {
        let m: Vec<f64> = self
            .minutes
            .iter()
            .filter_map(|(_, v)| median(v.clone()))
            .collect();
        if m.len() < CORR_MIN {
            return None;
        }
        median(m)
    }
}

/// Whether a station's carrier may correct the clock ([`CORR_MAX_HZ`]).
fn corrects(station: &str) -> bool {
    Station::from_name(station).is_some_and(|s| s.carriers().iter().all(|&c| c <= CORR_MAX_HZ))
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Some(if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    })
}

/// The locator changed in the live settings: the stations' delays from it
/// (which stations are watched, with `region = "auto"`, stays until a
/// restart).
fn follow_locator(now: &str, seen: &mut String, mons: &mut [(usize, Monitor)]) {
    if now == seen {
        return;
    }
    *seen = now.to_string();
    if let Some(rx) = crate::kiwi::locator_pos(now) {
        for (_, m) in mons {
            m.set_receiver(rx);
        }
        eprintln!("timecode: the paths from the new locator");
    }
}

#[cfg(test)]
#[test]
fn only_low_carriers_correct_the_clock() {
    for s in Station::ALL {
        let hf = matches!(s, Station::Wwv | Station::Bpm | Station::Rwm);
        assert_eq!(corrects(s.name()), !hf, "{s:?}");
    }
    assert!(!corrects("nonsense"));
}

/// The noisiest station decoded (monitor, station in it) when there are
/// others: one is always kept.
fn noisiest(mons: &[(usize, Monitor)]) -> Option<(usize, usize)> {
    let on: Vec<(usize, usize, f64)> = mons
        .iter()
        .enumerate()
        .flat_map(|(k, m)| m.1.active().into_iter().map(move |(i, sc)| (k, i, sc)))
        .collect();
    let &(k, i, _) = on.iter().max_by(|a, b| a.2.total_cmp(&b.2))?;
    (on.len() >= 2).then_some((k, i))
}

/// The DSP workers' shed level from which they are short of CPU (as for
/// Opus, `crate::codec`), and for how long before a station goes.
const BUSY_SHED: u32 = 2;
const BUSY_FOR: Duration = Duration::from_secs(10);
/// Between two stations given up for a waiting listener.
const YIELD_GAP: Duration = Duration::from_secs(1);
/// Stations given up come back after this long without need, one per
/// `BACK_GAP`, while this many channels stay to spare.
const BACK_AFTER: Duration = Duration::from_secs(600);
const BACK_GAP: Duration = Duration::from_secs(60);
const BACK_SPARE: usize = 8;

/// What the stations could be given up for.
#[derive(Clone, Copy, Debug, Default)]
struct Pressure {
    /// A listener waits for a channel, and the stations hold some.
    waiting: bool,
    /// The DSP workers are short of CPU.
    busy: bool,
    /// Channels are left over.
    spare: bool,
    /// chrony has another source than the stations (none: not known yet).
    other: Option<bool>,
}

/// Stations given up for the listeners: with the time from elsewhere (GPS,
/// NTP) they are a second opinion, and a full receiver needs their RX
/// channels and CPU more. The noisiest goes first and one always stays,
/// so chrony has it should the others fail; then all come back at once.
#[derive(Default)]
struct Yielding {
    /// The monitors of the stations given up, the last one last.
    given: Vec<usize>,
    needed: Option<std::time::Instant>,
    busy: Option<std::time::Instant>,
    changed: Option<std::time::Instant>,
}

#[derive(Debug, PartialEq)]
enum Step {
    Give(&'static str),
    Back,
}

impl Yielding {
    fn step(&mut self, now: std::time::Instant, p: Pressure) -> Option<Step> {
        let since = |t: Option<std::time::Instant>| t.map_or(Duration::MAX, |t| now - t);
        if p.waiting || p.busy {
            self.needed = Some(now);
        }
        self.busy = p.busy.then(|| self.busy.unwrap_or(now));
        let changed = since(self.changed);
        let step = match p.other {
            Some(true) if p.waiting && changed >= YIELD_GAP => {
                Some(Step::Give("a listener waits for its channel"))
            }
            Some(true) if self.busy.is_some_and(|t| now - t >= BUSY_FOR) && changed >= BUSY_FOR => {
                Some(Step::Give("the DSP workers are short of CPU"))
            }
            Some(false) if !self.given.is_empty() => Some(Step::Back),
            Some(true)
                if !self.given.is_empty()
                    && p.spare
                    && since(self.needed) >= BACK_AFTER
                    && changed >= BACK_GAP =>
            {
                Some(Step::Back)
            }
            _ => None,
        };
        if step.is_some() {
            self.changed = Some(now);
        }
        step
    }
}

/// The refid of the stations' own reference clock in chrony.conf.
const OWN_REFID: &str = "LF";

/// `chronyc -c sources`: one that isn't the stations' is usable (selected,
/// combined or could be) and answers.
fn other_source(rows: &[Vec<String>]) -> bool {
    rows.iter().any(|v| {
        let f = |i: usize| v.get(i).map_or("", String::as_str);
        matches!(f(1), "*" | "+" | "-") && f(2) != OWN_REFID && f(5) != "0"
    })
}

/// Whether chrony has another source, asked by a thread of its own
/// (chronyc may take seconds, the monitor's blocks don't wait) and only
/// while it matters.
struct OtherTime {
    state: Arc<Mutex<(bool, Option<bool>)>>,
    thread: std::thread::Thread,
}

impl OtherTime {
    const EVERY: Duration = Duration::from_secs(30);

    fn new() -> std::io::Result<Self> {
        let state = Arc::new(Mutex::new((false, None)));
        let s = state.clone();
        let h = std::thread::Builder::new()
            .name("tc-chrony".into())
            .spawn(move || {
                loop {
                    let asked = s.lock().unwrap_or_else(|e| e.into_inner()).0;
                    if !asked {
                        std::thread::park();
                        continue;
                    }
                    let rows = crate::clockview::chronyc(&["-n", "sources"]);
                    let other = rows.is_some_and(|r| other_source(&r));
                    let mut g = s.lock().unwrap_or_else(|e| e.into_inner());
                    g.1 = g.0.then_some(other);
                    drop(g);
                    std::thread::park_timeout(Self::EVERY);
                }
            })?;
        Ok(OtherTime {
            state,
            thread: h.thread().clone(),
        })
    }

    /// The answer, if it is needed now.
    fn get(&self, needed: bool) -> Option<bool> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if g.0 != needed {
            *g = (needed, None);
            if needed {
                self.thread.unpark();
            }
        }
        g.1
    }
}

/// What the monitors' minutes go to.
struct Out {
    sh: Arc<Shared>,
    /// Each station has an RX channel of its own.
    channels: bool,
    yielding: Yielding,
    other: OtherTime,
    /// When the pressure was looked at.
    looked: Option<std::time::Instant>,
    locator: String,
    log: Option<PathBuf>,
    clocks: ClockMeter,
    shedding: Shedding,
    /// The thread's CPU time and the time at the last minute.
    cpu0: Option<(f64, std::time::Instant)>,
    /// The minute whose clocks were read.
    minute: i64,
    /// Each monitor's last reports.
    last: Vec<Vec<Report>>,
    corr: ClockCorr,
}

impl Out {
    /// The live settings' changes.
    fn follow(&mut self, mons: &mut [(usize, Monitor)]) {
        if self.corr.live.has_changed().unwrap_or(false) {
            let now = self.corr.live.borrow_and_update().station.locator.clone();
            follow_locator(&now, &mut self.locator, mons);
        }
    }

    /// Give a station up for the listeners, or take one back (once a
    /// second).
    fn give_way(&mut self, mons: &mut [(usize, Monitor)]) {
        use web888_skim::events::{Level, emit};
        let now = std::time::Instant::now();
        if self
            .looked
            .is_some_and(|t| now - t < Duration::from_secs(1))
        {
            return;
        }
        self.looked = Some(now);
        let (wanted, spare) = self.sh.channels.demand();
        let mut p = Pressure {
            waiting: wanted && self.channels,
            busy: self.sh.pool.stats().iter().any(|w| w.shed >= BUSY_SHED),
            spare: spare >= BACK_SPARE,
            other: None,
        };
        let on: usize = mons.iter().map(|m| m.1.active().len()).sum();
        let given = !self.yielding.given.is_empty();
        p.other = self.other.get(given || (on > 1 && (p.waiting || p.busy)));
        match self.yielding.step(now, p) {
            Some(Step::Give(why)) => {
                let Some((k, i)) = noisiest(mons) else { return };
                let name = mons[k].1.set_shed(i, true);
                self.yielding.given.push(k);
                emit(Level::Notice, "timecode", format!("shed {name}: {why}"));
            }
            Some(Step::Back) => {
                if let Some(k) = self.yielding.given.pop()
                    && let Some(name) = mons[k].1.resume_one()
                {
                    emit(Level::Notice, "timecode", format!("resume {name}"));
                }
            }
            None => {}
        }
    }

    /// A shed station without its channel reports no more: its last report
    /// says so.
    fn mark_shed(&mut self, mons: &[(usize, Monitor)]) {
        if !self.channels {
            return;
        }
        let mut new = false;
        for ((_, m), last) in mons.iter().zip(&mut self.last) {
            if m.any_shed() && !last.first().is_some_and(|r| r.shed) {
                *last = vec![Report {
                    t: self.minute,
                    station: m.first().0.into(),
                    bin_khz: m.centre / 1e3,
                    shed: true,
                    ..Report::default()
                }];
                new = true;
            }
        }
        if new {
            self.publish(mons);
        }
    }

    fn publish(&self, mons: &[(usize, Monitor)]) {
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State {
            reports: self.last.concat(),
            counts: mons.iter().flat_map(|m| m.1.counts.clone()).collect(),
        });
    }

    /// The monitors read up to now, with these reports (by monitor);
    /// `rate`: the frames' the clocks were read against.
    fn reports(&mut self, mons: &mut [(usize, Monitor)], reports: Vec<(usize, Report)>, rate: f64) {
        self.give_way(mons);
        self.shedding.check(mons, !self.yielding.given.is_empty());
        self.mark_shed(mons);
        self.cpu0
            .get_or_insert_with(|| (thread_cpu_s(), std::time::Instant::now()));
        let Some(t) = reports.iter().map(|r| r.1.t).max() else {
            return;
        };
        // a minute's end: the clocks once for all monitors
        let (raw, sys) = if t != self.minute {
            self.minute = t;
            self.clocks.minute(rate)
        } else {
            (None, None)
        };
        let kf = crate::sysstat::kernel_freq_ppm().map(|v| (v * 1e3).round() / 1e3);
        let temp = crate::sysstat::temperature().map(|t| (t as f64 * 10.0).round() / 10.0);
        let cpu1 = (thread_cpu_s(), std::time::Instant::now());
        let cpu = self.cpu0.and_then(|cpu0| {
            let wall = (cpu1.1 - cpu0.1).as_secs_f64();
            (wall > 30.0).then(|| ((cpu1.0 - cpu0.0) / wall * 1e4).round() / 100.0)
        });
        if cpu.is_some() {
            self.cpu0 = Some(cpu1);
        }
        let mut fresh: Vec<Vec<Report>> = vec![Vec::new(); mons.len()];
        self.corr.reports(&reports);
        for (k, mut r) in reports {
            (r.raw_ppm, r.sys_ppm, r.kernel_freq_ppm, r.temp_c, r.cpu_pct) =
                (raw, sys, kf, temp, cpu);
            if let (Some(o), Some(sg)) = (r.offset_ms, r.sigma_ms) {
                crate::timesync::submit(crate::timesync::Sample {
                    source: r.station.clone(),
                    offset: o / 1e3,
                    at: r.at.unwrap_or(r.t as f64),
                    sigma: sg / 1e3,
                });
            }
            fresh[k].push(r);
        }
        for (k, f) in fresh.into_iter().enumerate() {
            if f.is_empty() {
                continue;
            }
            if let Some(p) = &self.log {
                write_log(p, &f);
            }
            self.last[k] = f;
        }
        self.publish(mons);
    }
}

/// An RX channel for `m`'s station. Nobody takes it: the monitor gives it
/// up itself ([`Yielding`]).
fn channel_for(chans: &Arc<web888_core::leases::Channels>, m: &Monitor) -> Lease {
    let (name, fc) = m.first();
    chans.acquire_nominal(Class::Admin, &format!("time code {name}"), fc)
}

/// Each monitor on its lease's RX channel (none while its station is shed).
fn run_channels(
    status: &HwStatus,
    rx: &std::sync::mpsc::Receiver<Arc<RxBlock>>,
    mut mons: Vec<(usize, Monitor)>,
    mut leases: Vec<Option<Lease>>,
    mut out: Out,
) {
    let tb = || status.timebase.lock().unwrap_or_else(|e| e.into_inner());
    let rate = mons[0].1.rate;
    // each monitor's channel, and its samples of the blocks from `first`
    let mut held: Vec<(Option<usize>, Vec<Iq32>)> = vec![(None, Vec::new()); mons.len()];
    let mut first = 0u64;
    let mut end = 0u64;
    loop {
        let b = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(b) => b,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return,
        };
        let gap = b.first_frame != end;
        let mut reports = Vec::new();
        if gap || (end - first) as usize >= CHANNEL_RUN {
            out.follow(&mut mons);
            let ppm = tb().info().adc_ppm;
            for (k, ((_, mon), (_, iq))) in mons.iter_mut().zip(&mut held).enumerate() {
                if iq.is_empty() {
                    continue;
                }
                let r = mon.push(
                    first,
                    iq,
                    |fr| tb().utc(fr),
                    |r| tb().recent(RECENT_S, r),
                    ppm,
                );
                reports.extend(r.into_iter().map(|r| (k, r)));
                iq.clear();
            }
            first = b.first_frame;
            out.reports(&mut mons, reports, rate);
            for ((_, mon), lease) in mons.iter_mut().zip(&mut leases) {
                match (mon.any_shed(), lease.is_some()) {
                    (true, true) => *lease = None,
                    (false, false) => {
                        mon.restart();
                        *lease = Some(channel_for(&out.sh.channels, mon));
                    }
                    _ => {}
                }
            }
        }
        for ((ch, iq), lease) in held.iter_mut().zip(&leases) {
            let now = lease.as_ref().and_then(Lease::channel);
            if now != *ch {
                // another channel: from the next run on (this one short: the
                // monitor sees a gap and starts anew)
                if iq.is_empty() {
                    *ch = now;
                } else {
                    continue;
                }
            }
            if let Some(c) = *ch {
                iq.extend(b.iq.iter().skip(c).step_by(b.nch));
            }
        }
        end = b.end_frame();
        out.clocks.run(end, rate);
    }
}

fn run(tap: BinTap, mut mons: Vec<(usize, Monitor)>, mut out: Out) {
    let (handle, rx) = tap.subscribe();
    handle.want(mons.iter().map(|m| m.0).collect(), 0.0);
    let mut iq: Vec<Iq32> = Vec::new();
    let rate = tap.caps().frame_rate;
    loop {
        let m = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(m) => m,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return,
        };
        let TapMsg::Frames(runs) = m else { continue };
        out.follow(&mut mons);
        // the lock only for each look-up: the bin reader takes it too
        let ppm = tap.timebase().info().adc_ppm;
        let mut reports = Vec::new();
        let mut end = None;
        for (k, (bin, mon)) in mons.iter_mut().enumerate() {
            // a message's runs as one push where they're contiguous (a few
            // runs of a few dozen frames each), one clock sample and
            // timebase look-up per message: per run, these cost more than
            // the DSP
            let mut first: Option<u64> = None;
            let mut e = 0u64;
            iq.clear();
            for f in runs.iter() {
                let Some(idx) = f.bins.iter().position(|b| b == bin) else {
                    continue;
                };
                if let Some(f0) = first
                    && f.first != e
                {
                    reports.extend(
                        mon.push(
                            f0,
                            &iq,
                            |fr| tap.timebase().utc(fr),
                            |r| tap.timebase().recent(RECENT_S, r),
                            ppm,
                        )
                        .into_iter()
                        .map(|r| (k, r)),
                    );
                    iq.clear();
                    first = None;
                }
                first.get_or_insert(f.first);
                let n = f.bins.len();
                iq.extend(f.iq.chunks_exact(n).take(f.count).map(|fr| fr[idx]));
                e = f.first + f.count as u64;
            }
            let Some(f0) = first else { continue };
            end = Some(e);
            reports.extend(
                mon.push(
                    f0,
                    &iq,
                    |fr| tap.timebase().utc(fr),
                    |r| tap.timebase().recent(RECENT_S, r),
                    ppm,
                )
                .into_iter()
                .map(|r| (k, r)),
            );
        }
        let Some(end) = end else { continue };
        out.clocks.run(end, rate);
        out.reports(&mut mons, reports, rate);
    }
}

fn write_log(p: &PathBuf, reports: &[Report]) {
    if std::fs::metadata(p).is_ok_and(|m| m.len() > LOG_MAX) {
        let _ = std::fs::rename(p, p.with_extension("log.1"));
    }
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)
    else {
        return;
    };
    for r in reports {
        if let Ok(line) = serde_json::to_string(r) {
            let _ = writeln!(f, "{line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MSF and DCF77 keyed as sent, in a bin at 60 kHz whose ADC clock is
    /// 0.5 ppm fast (the carriers appear low), with noise: both decode,
    /// on time, and the carriers give the clock's error.
    /// Two values 5 ms apart, most at one: the scatter shows it.
    #[test]
    fn sky_wave_path() {
        // RWM to Elimaki, 785 km: ground 2.62 ms, one hop 3.34
        let (rwm, rx) = ((56.7333, 37.6633), (60.72, 26.41));
        assert!((path_ms(rwm, rx, false) - 2.62).abs() < 0.02);
        assert!((path_ms(rwm, rx, true) - 3.34).abs() < 0.02);
        // BPM to Finland, ~5400 km: two hops
        let d = path_ms((34.948, 109.543), (60.72, 26.41), true);
        assert!(
            d > path_ms((34.948, 109.543), (60.72, 26.41), false) + 0.3,
            "{d}"
        );
    }

    /// The correction: nothing before 5 minutes have the stations'
    /// error, then the median of the minutes' medians; withdrawn once
    /// when switched off; a gap forgets the old minutes.
    #[test]
    fn clock_correction_from_the_stations() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut cfg = web888_config::Config::default();
        cfg.timecode.correct_clock = true;
        let (live_tx, live) = tokio::sync::watch::channel(Arc::new(cfg.clone()));
        let mut c = ClockCorr::new(tx, live);
        let rep = |t: i64, st: &str, p: Option<f64>| {
            (
                0usize,
                Report {
                    t,
                    station: st.into(),
                    adc_ppm: p,
                    ..Default::default()
                },
            )
        };
        let sent = || -> Vec<Option<f64>> {
            rx.try_iter()
                .map(|m| match m {
                    HwCmd::ClockRef { ppm } => ppm,
                    _ => panic!(),
                })
                .collect()
        };
        for k in 0..4 {
            let t = 1_000_020 + 60 * k;
            c.reports(&[
                rep(t, "DCF77", Some(-0.35)),
                rep(t, "MSF", Some(-0.36)),
                rep(t, "TDF", None),
            ]);
        }
        assert!(sent().is_empty());
        c.reports(&[
            rep(1_000_260, "DCF77", Some(-0.34)),
            rep(1_000_260, "MSF", Some(9.0)),
        ]);
        let s = sent();
        assert_eq!(s.len(), 1);
        assert!((s[0].unwrap() + 0.355).abs() < 1e-9, "{s:?}");
        cfg.timecode.correct_clock = false;
        live_tx.send(Arc::new(cfg.clone())).unwrap();
        c.reports(&[rep(1_000_320, "DCF77", Some(-0.35))]);
        c.reports(&[rep(1_000_380, "DCF77", Some(-0.35))]);
        assert_eq!(sent(), [None]);
        // an hour later: the old minutes gone
        cfg.timecode.correct_clock = true;
        live_tx.send(Arc::new(cfg)).unwrap();
        c.reports(&[rep(1_004_000, "DCF77", Some(-0.35))]);
        assert!(sent().is_empty());
        assert_eq!(c.minutes.len(), 1);
        // the host's clock was set back an hour: the later minutes don't
        // keep the new ones out
        for k in 0..5 {
            c.reports(&[rep(1_000_800 + 60 * k, "DCF77", Some(-0.31))]);
        }
        let s = sent();
        assert_eq!(s.len(), 1);
        assert!((s[0].unwrap() + 0.31).abs() < 1e-9, "{s:?}");
    }

    #[test]
    fn scatter_sees_two_values() {
        let v: std::collections::VecDeque<f64> =
            [6.2, 6.3, 11.2, 6.2, 6.1, 11.3, 6.2, 6.2, 11.2, 6.3]
                .into_iter()
                .collect();
        let s = scatter(&v);
        assert!(s > 1.5 && s < 3.0, "{s}");
        let steady: std::collections::VecDeque<f64> = std::iter::repeat_n(1206.3, 10).collect();
        assert_eq!(scatter(&steady), SCATTER_MIN_MS);
    }

    #[test]
    fn stations_give_way_only_with_the_time_from_elsewhere() {
        let t0 = std::time::Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut y = Yielding::default();
        let calm = Pressure {
            spare: true,
            other: Some(true),
            ..Pressure::default()
        };
        let waiting = Pressure {
            waiting: true,
            spare: false,
            ..calm
        };
        let busy = Pressure { busy: true, ..calm };
        assert_eq!(y.step(at(0), calm), None);
        // the stations are the only clock, or chrony hasn't answered
        for other in [Some(false), None] {
            assert_eq!(y.step(at(1), Pressure { other, ..waiting }), None);
        }
        assert!(matches!(y.step(at(2), waiting), Some(Step::Give(_))));
        y.given.push(3);
        assert!(matches!(y.step(at(3), waiting), Some(Step::Give(_))));
        y.given.push(1);
        // back after BACK_AFTER without need, one a minute, with room only
        assert_eq!(y.step(at(600), calm), None);
        let full = Pressure {
            spare: false,
            ..calm
        };
        assert_eq!(y.step(at(604), full), None);
        assert_eq!(y.step(at(605), calm), Some(Step::Back));
        y.given.pop();
        assert_eq!(y.step(at(606), calm), None);
        assert_eq!(y.step(at(665), calm), Some(Step::Back));
        y.given.pop();
        assert_eq!(y.step(at(800), calm), None);
        // a moment's shedding is nothing, ten seconds' is
        assert_eq!(y.step(at(900), busy), None);
        assert_eq!(y.step(at(905), calm), None);
        assert_eq!(y.step(at(906), busy), None);
        assert_eq!(y.step(at(915), busy), None);
        assert!(matches!(y.step(at(916), busy), Some(Step::Give(_))));
        y.given.push(0);
        assert_eq!(y.step(at(917), busy), None);
        // the other source lost: at once, need or not
        let lost = Pressure {
            other: Some(false),
            ..waiting
        };
        assert_eq!(y.step(at(918), lost), Some(Step::Back));
    }

    #[test]
    fn the_noisiest_station_goes_and_one_stays() {
        let mut mons: Vec<(usize, Monitor)> = ["MSF", "DCF39", "TDF"]
            .iter()
            .enumerate()
            .map(|(k, n)| {
                let fc = Station::from_name(n).unwrap().carriers()[0];
                (k, Monitor::new(&[n.to_string()], fc, 12_000.0).unwrap())
            })
            .collect();
        // MSF noisy, DCF39 steady, TDF not heard
        mons[0].1.chains[0].lates = (0..LATES).map(|k| (k % 2) as f64 * 20.0).collect();
        mons[1].1.chains[0].lates = std::iter::repeat_n(1.0, LATES).collect();
        for want in [Some((2, 0)), Some((0, 0)), None] {
            let got = noisiest(&mons);
            assert_eq!(got, want);
            if let Some((k, i)) = got {
                mons[k].1.set_shed(i, true);
            }
        }
    }

    #[test]
    fn another_source_than_the_stations() {
        let rows = |s: &str| -> Vec<Vec<String>> {
            s.lines()
                .map(|l| l.split(',').map(String::from).collect())
                .collect()
        };
        let lf = "#,*,LF,0,6,377,17,-0.0003,-0.0003,0.011\n";
        assert!(!other_source(&rows(lf)));
        assert!(!other_source(&rows("")));
        for (row, usable) in [
            ("#,*,GPS,0,4,377,8,0.0,0.0,0.000001", true),
            ("^,-,192.0.2.1,1,10,377,230,0.0,0.0,0.009", true),
            ("^,-,192.0.2.1,1,10,0,230,0.0,0.0,0.009", false),
            ("^,?,192.0.2.1,1,10,1,230,0.0,0.0,0.009", false),
            ("^,x,192.0.2.1,1,10,377,230,0.0,0.0,0.009", false),
        ] {
            assert_eq!(other_source(&rows(&format!("{lf}{row}"))), usable, "{row}");
        }
    }

    #[test]
    fn stations_decode_and_measure_the_clock() {
        let rate = 60_000.0;
        let start: i64 = 1_795_000_020;
        let minutes = 4;
        let ppm = 0.5;
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5
        };
        let st: Vec<(Station, f64, Vec<f32>)> =
            [(Station::Msf, 60_000.0), (Station::Dcf77, 77_500.0)]
                .into_iter()
                .map(|(s, fc)| (s, fc, web888_timecode::keying(s, start, minutes)))
                .collect();
        let mut mon = Monitor::new(&["MSF".into(), "DCF77".into()], 60_000.0, rate).unwrap();
        // at Mainflingen (DCF77's path ~0, MSF's ~1000 km: 3.3 ms; the
        // synthetic signal has none)
        mon.set_receiver((50.0156, 9.0108));
        let utc = |f: f64| Some(start as f64 + f / rate);
        let a = RX_SINE_FULL_SCALE * 1e-3;
        let n = minutes * 60 * rate as usize;
        // runs as small as the unit's (the decoders must not cost by them)
        let block = 128;
        let mut reports = Vec::new();
        let mut buf = Vec::with_capacity(block);
        for b0 in (0..n).step_by(block) {
            buf.clear();
            for k in b0..(b0 + block).min(n) {
                let t = k as f64 / rate;
                let mut z = Complex64::new(rnd() * a * 0.3, rnd() * a * 0.3);
                for (_, fc, key) in &st {
                    let f = fc * (1.0 - ppm * 1e-6) - 60_000.0;
                    let lv = key[(t * 1000.0) as usize] as f64;
                    z += Complex64::from_polar(a * lv, 2.0 * PI * f * t);
                }
                buf.push(Iq32 {
                    i: z.re.round() as i32,
                    q: z.im.round() as i32,
                });
            }
            // the system clock "lately": the ADC's, as `utc` has it
            let fa = (minutes as f64 - 1.0) * 60.0 * rate;
            let recent = |_r: f64| Some((fa, start as f64 + fa / rate));
            reports.extend(mon.push(b0 as u64, &buf, utc, recent, None));
        }
        // the last full minute
        let last: Vec<&Report> = reports
            .iter()
            .filter(|r| r.t == start + 60 * (minutes as i64 - 2))
            .collect();
        assert_eq!(last.len(), 2, "{reports:#?}");
        for r in last {
            assert!(r.ok && r.confirmed, "{r:?}");
            let late = r.late_ms.unwrap();
            // the decoders' own offsets: MSF ~0, DCF77 ~+4.6 ms (its keying)
            assert!(late.abs() < 6.0, "{} {late} ms late", r.station);
            let p = r.adc_ppm.unwrap();
            assert!((p - ppm).abs() < 0.02, "{} {p} ppm", r.station);
            assert!(
                r.carrier_dbfs.unwrap() < -55.0 && r.carrier_dbfs.unwrap() > -70.0,
                "{r:?}"
            );
            assert!(r.snr_db_hz.unwrap() > 20.0, "{r:?}");
            // offset: the calibrated delay less the lateness
            let off = r.offset_ms.unwrap();
            let delay = if r.station == "MSF" {
                path_ms((54.9116, -3.2785), (50.0156, 9.0108), false)
                    + decoder_ms(Station::Msf).unwrap()
            } else {
                decoder_ms(Station::Dcf77).unwrap()
            };
            assert!((off - (delay - late)).abs() < 0.01, "{r:?}");
            assert!(r.sigma_ms.unwrap() > 0.0);
            assert_eq!(r.at, Some(start as f64 + (minutes as f64 - 1.0) * 60.0));
        }
        assert!(mon.counts.iter().all(|c| c[0] >= 2), "{:?}", mon.counts);
    }

    /// The filter's response is the same at an RX channel's rate as at a
    /// bin's.
    #[test]
    fn the_filter_at_both_rates() {
        let gain = |rate: f64, f: f64| {
            let h = lowpass(rate);
            let g: Complex64 = h
                .iter()
                .enumerate()
                .map(|(k, &v)| Complex64::from_polar(v as f64, -2.0 * PI * f * k as f64 / rate))
                .sum();
            20.0 * g.norm().max(1e-9).log10()
        };
        for f in [0.0, 100.0, 300.0, 600.0, 1000.0] {
            let (a, b) = (gain(60_000.0, f), gain(12_000.0, f));
            assert!((a - b).abs() < 0.3, "{f} Hz: {a:.2} and {b:.2} dB");
        }
        for f in (3000..6000).step_by(100) {
            assert!(gain(12_000.0, f as f64) < -60.0, "{f} Hz");
        }
    }

    /// One station keyed as sent, alone in a stream of `rate` S/s centred
    /// on `centre`: the minutes it decodes and confirms.
    fn synth_confirmed(station: Station, fc: f64, centre: f64, rate: f64) -> u64 {
        synth(station, fc, centre, rate, false)
    }

    /// The minutes confirmed from `station`'s keying at `fc` in a bin
    /// at `centre`; `am`: as WWV's 100 Hz subcarrier on an AM carrier.
    fn synth(station: Station, fc: f64, centre: f64, rate: f64, am: bool) -> u64 {
        let start: i64 = 1_795_000_020;
        // WWV's first minute takes a whole minute's hole to align on
        let minutes = if am { 6 } else { 4 };
        let key = web888_timecode::keying(station, start, minutes);
        let mut mon = Monitor::new(&[station.name().into()], centre, rate).unwrap();
        let utc = |f: f64| Some(start as f64 + f / rate);
        let a = RX_SINE_FULL_SCALE * 1e-3;
        let n = minutes * 60 * rate as usize;
        let block = 128;
        let mut buf = Vec::with_capacity(block);
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5
        };
        for b0 in (0..n).step_by(block) {
            buf.clear();
            for k in b0..(b0 + block).min(n) {
                let t = k as f64 / rate;
                let mut lv = key[(t * 1000.0) as usize] as f64;
                if am {
                    // WWV's 100 Hz subcarrier, BPM's 1 kHz ticks
                    let tone = if station == Station::Wwv {
                        100.0
                    } else {
                        1000.0
                    };
                    lv = 0.7 + 0.3 * lv * (2.0 * PI * tone * t).sin();
                }
                let z = Complex64::new(rnd() * a * 0.3, rnd() * a * 0.3)
                    + Complex64::from_polar(a * lv, 2.0 * PI * (fc - centre) * t);
                buf.push(Iq32 {
                    i: z.re.round() as i32,
                    q: z.im.round() as i32,
                });
            }
            let recent = |_r: f64| Some((0.0, start as f64));
            mon.push(b0 as u64, &buf, utc, recent, None);
        }
        mon.counts[0][0]
    }

    /// WWV/WWVH from an HF bin: AM, the 100 Hz subcarrier from the
    /// envelope.
    #[test]
    fn wwv_decodes_from_am() {
        let a = synth(Station::Wwv, 10e6, 10e6, 12_000.0, true);
        let b = synth(Station::Wwv, 10e6, 10e6 + 7_000.0, 60_000.0, true);
        assert!(a >= 2 && b >= 2, "{a} at 12 kS/s, {b} at 60 kS/s");
    }

    /// The stations with ticks only: BPM (AM, 1 kHz ticks) and RWM (a
    /// keyed carrier); their minutes named by the clock, on time.
    #[test]
    fn tick_stations_decode() {
        let a = synth(Station::Bpm, 10e6, 10e6, 12_000.0, true);
        let b = synth(Station::Rwm, 9.996e6, 10e6, 60_000.0, false);
        assert!(a >= 2 && b >= 2, "BPM {a}, RWM {b}");
    }

    /// The keyed stations decode alone, in a KiwiSDR's 12 kS/s (the
    /// carrier at the centre) as in a channelizer bin; with their keying
    /// as deep as a clean signal gives (the impulse blanker once locked
    /// shut after WWVB's, JJY's and MSF's long lows).
    #[test]
    fn keyed_stations_decode_at_12k() {
        // each station and rate an independent monitor: one thread each
        std::thread::scope(|s| {
            for (st, fc) in [
                (Station::Wwvb, 60_000.0),
                (Station::Jjy, 40_000.0),
                (Station::Jjy, 60_000.0),
                (Station::Dcf77, 77_500.0),
                (Station::Msf, 60_000.0),
                (Station::Bpc, 68_500.0),
            ] {
                s.spawn(move || {
                    let a = synth_confirmed(st, fc, fc, 12_000.0);
                    assert!(a >= 2, "{st:?}: {a} at 12 kS/s");
                });
                s.spawn(move || {
                    let b = synth_confirmed(st, fc, fc + 10_000.0, 60_000.0);
                    assert!(b >= 2, "{st:?}: {b} at 60 kS/s");
                });
            }
        });
    }
}
