// SPDX-License-Identifier: GPL-3.0-or-later
//! The passband skimmer: every keyed carrier in a stretch of audio gets its
//! own channel and decoder, and its text streams out as it settles. After
//! datarx's `wahrx/cwskim.py`, on real audio instead of a wideband IQ bank.
//!
//! * Detection: a 512-point spectrogram (23.4 Hz lines, 21 ms hop; short
//!   enough for 40 WPM key-up gaps) of the band, the last 20 s; a keyed
//!   carrier is a line whose 99th percentile level (a pile-up caller is
//!   keyed a few % of the time) is 15 dB over the band's local floor,
//!   whose 20th percentile is back near it, and which is on 3-90 % of the
//!   time. What rises on every line at once (noise the AGC lifts, static)
//!   is taken out first. The carriers are the peaks of a second, 1024-point
//!   spectrogram (11.7 Hz lines), so that callers in a pile-up ~20 Hz apart
//!   are two signals.
//! * Each signal's carrier is searched for only near where it was found:
//!   a louder neighbour inside its channel (±210 Hz) doesn't take it over.
//! * A new signal's channel is run over the last 8 s of audio first, so a
//!   call found a few seconds late still decodes from its start.
//! * Every 2 s each signal's last 30 s are decoded again; characters are
//!   emitted once they are 3 s (or 40 dots) old, so the end of the window
//!   (decided with too little context) is never shown.

use crate::channel::{AUDIO_RATE, Channel};
use crate::decode::{self, DecodeOpts, ENV_FS};
use crate::dsp;
use crate::net;
use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::collections::VecDeque;
use std::sync::Arc;

/// Spectrogram lines (Hz): 512 points at 12 kS/s, scaled with the rate.
const LINE_HZ: f64 = AUDIO_RATE / 512.0;
const HISTORY_S: f64 = 8.0;
const FRAMES_S: f64 = 20.0;
/// A signal's carrier is searched for within this of where it was found
/// (Hz; the fine spectrogram's peaks are good to a few Hz).
const ANCHOR_HZ: f64 = 12.0;

/// New text of one signal.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub id: u32,
    /// Audio frequency (Hz).
    pub hz: f64,
    pub text: String,
    pub wpm: f64,
    pub snr: f64,
    /// Stream time of the text's first character (s since the reset).
    pub t: f64,
}

/// A signal being decoded.
#[derive(Clone, Debug, PartialEq)]
pub struct Active {
    pub id: u32,
    pub hz: f64,
    pub wpm: f64,
    pub snr: f64,
}

struct Sig {
    id: u32,
    off: f64,
    ch: Channel,
    buf: Vec<Complex32>,
    buf_t: f64,
    born: f64,
    wpm: Option<f64>,
    snr: f64,
    freq_fine: f64,
    last_t: f64,
    last_mark: f64,
    good: bool,
    text: String,
}

impl Sig {
    fn hz(&self) -> f64 {
        self.off + self.freq_fine
    }
}

pub struct Skimmer {
    /// Input rate; complex input (else real audio: the band is positive).
    rate: f64,
    complex: bool,
    nf: usize,
    hop: usize,
    delay: f64,
    lo: f64,
    hi: f64,
    /// Samples in since the reset.
    n_in: u64,
    hist: VecDeque<Complex32>,
    pend: Vec<Complex32>,
    frames: VecDeque<Vec<f32>>,
    /// The fine spectrogram (2 nf points, every other frame): its first
    /// line and line count.
    fine: VecDeque<Vec<f32>>,
    k0f: i64,
    nbf: usize,
    fft2: Arc<dyn Fft<f32>>,
    win2: Vec<f32>,
    odd: bool,
    /// The spectrogram's first line (signed FFT index) and line count.
    k0: i64,
    nb: usize,
    fft: Arc<dyn Fft<f32>>,
    win: Vec<f32>,
    sigs: Vec<Sig>,
    next_id: u32,
    next_run: u64,
    events: Vec<Event>,
    /// Decode runs so far (each changes [`Skimmer::active`]).
    pub runs: u64,
    /// Seconds of each signal decoded every time.
    pub window: f64,
    /// Seconds between decodes.
    pub every: f64,
    pub max_signals: usize,
    /// Closest two signals' channels (Hz): pile-up callers ~20 Hz apart
    /// are two signals (the network reads the one at its centre).
    pub spacing: f64,
    /// The percentile of a line's level taken as its keyed level (a
    /// pile-up caller is keyed a few % of the time).
    pub hi_pct: f64,
    /// Detection level over the floor (dB).
    pub min_db: f32,
    /// The text from the neural decoder (`net`) over each signal's last 8
    /// s instead of the classical one (speed, SNR and frequency still come
    /// from the classical decoder).
    pub neural: bool,
    /// With `neural`: signals the classical decoder reads cleanly at this
    /// SNR (dB) or more keep its text (the network costs ~70 ms a signal
    /// a run natively: on a wide band only the hard ones get it).
    pub classical_above: f64,
}

impl Default for Skimmer {
    fn default() -> Self {
        Self::new(200.0, 2800.0)
    }
}

impl Skimmer {
    /// Signals between `lo` and `hi` Hz of 12 kS/s audio.
    pub fn new(lo: f64, hi: f64) -> Self {
        Self::with_rate(AUDIO_RATE, false, lo, hi)
    }

    /// Signals between `lo` and `hi` Hz (offsets, may be negative) of
    /// complex IQ at `rate` (a multiple of 500 S/s, e.g. a 60 kS/s bin).
    pub fn new_iq(rate: f64, lo: f64, hi: f64) -> Self {
        let mut s = Self::with_rate(rate, true, lo, hi);
        s.max_signals = 60;
        s
    }

    fn with_rate(rate: f64, complex: bool, lo: f64, hi: f64) -> Self {
        let nf = (rate / LINE_HZ).round() as usize;
        let mut s = Skimmer {
            rate,
            complex,
            nf,
            hop: nf / 2,
            delay: Channel::with_rate(0.0, rate).delay(),
            lo,
            hi,
            n_in: 0,
            hist: VecDeque::new(),
            pend: Vec::new(),
            frames: VecDeque::new(),
            fine: VecDeque::new(),
            k0f: 0,
            nbf: 0,
            fft2: FftPlanner::new().plan_fft_forward(2 * nf),
            win2: hann(2 * nf),
            odd: false,
            k0: 0,
            nb: 0,
            fft: FftPlanner::new().plan_fft_forward(nf),
            win: hann(nf),
            sigs: Vec::new(),
            next_id: 1,
            next_run: (2.0 * rate) as u64,
            events: Vec::new(),
            runs: 0,
            window: 30.0,
            every: 2.0,
            max_signals: 12,
            spacing: 20.0,
            hi_pct: 99.0,
            min_db: 15.0,
            neural: false,
            classical_above: f64::INFINITY,
        };
        s.set_band(lo, hi);
        s
    }

    /// The band searched (audio: the passband inside its skirts; IQ:
    /// offsets from the centre). Signals outside it are dropped; the
    /// spectrogram starts over.
    pub fn set_band(&mut self, lo: f64, hi: f64) {
        let edge = self.rate / 2.0 - 100.0;
        let (lo, hi) = if self.complex {
            (lo.max(-edge), hi.min(edge))
        } else {
            (lo.max(50.0), hi.min(edge))
        };
        let df = self.rate / self.nf as f64;
        self.lo = lo;
        self.hi = hi.max(lo + 3.0 * df);
        self.k0 = (self.lo / df).ceil() as i64;
        self.nb = ((self.hi / df).floor() as i64 - self.k0 + 1).max(0) as usize;
        self.k0f = (self.lo / (df / 2.0)).ceil() as i64;
        self.nbf = ((self.hi / (df / 2.0)).floor() as i64 - self.k0f + 1).max(0) as usize;
        self.frames.clear();
        self.fine.clear();
        let (a, b) = (self.lo - 20.0, self.hi + 20.0);
        self.sigs.retain(|s| (a..=b).contains(&s.hz()));
    }

    /// Stream time (s) of the newest channel sample.
    pub fn now(&self) -> f64 {
        self.n_in as f64 / self.rate - self.delay
    }

    /// Feed real audio (a skimmer from [`Skimmer::new`]).
    pub fn push(&mut self, audio: &[f32]) {
        // as complex: the channels mix the image at −f out, ×2 for the
        // half of a real tone's power at +f
        let iq: Vec<Complex32> = audio
            .iter()
            .map(|&a| Complex32::new(2.0 * a, 0.0))
            .collect();
        self.push_iq(&iq);
    }

    /// Feed complex IQ (a skimmer from [`Skimmer::new_iq`]).
    pub fn push_iq(&mut self, iq: &[Complex32]) {
        for s in &mut self.sigs {
            s.ch.push_iq(iq, &mut s.buf);
            let keep = (self.window * ENV_FS) as usize;
            if s.buf.len() > keep {
                let cut = s.buf.len() - keep;
                s.buf.drain(..cut);
                s.buf_t += cut as f64 / ENV_FS;
            }
        }
        self.hist.extend(iq);
        let keep = (HISTORY_S * self.rate) as usize;
        if self.hist.len() > keep {
            let cut = self.hist.len() - keep;
            self.hist.drain(..cut);
        }
        self.pend.extend_from_slice(iq);
        let mut i = 0;
        while i + 2 * self.nf <= self.pend.len() {
            self.frame(i);
            i += self.hop;
        }
        self.pend.drain(..i);
        self.n_in += iq.len() as u64;
        if self.n_in >= self.next_run {
            self.next_run += (self.every * self.rate) as u64;
            self.detect();
            self.decode_all();
        }
    }

    fn frame(&mut self, at: usize) {
        let mut b: Vec<Complex32> = (0..self.nf)
            .map(|k| self.pend[at + k] * self.win[k])
            .collect();
        self.fft.process(&mut b);
        let nf = self.nf as i64;
        self.frames.push_back(
            (0..self.nb as i64)
                .map(|j| b[(self.k0 + j).rem_euclid(nf) as usize].norm_sqr())
                .collect(),
        );
        let max = (FRAMES_S * self.rate / self.hop as f64) as usize;
        while self.frames.len() > max {
            self.frames.pop_front();
        }
        self.odd = !self.odd;
        if self.odd {
            let n2 = 2 * self.nf;
            let mut b: Vec<Complex32> = (0..n2).map(|k| self.pend[at + k] * self.win2[k]).collect();
            self.fft2.process(&mut b);
            let n2 = n2 as i64;
            self.fine.push_back(
                (0..self.nbf as i64)
                    .map(|j| b[(self.k0f + j).rem_euclid(n2) as usize].norm_sqr())
                    .collect(),
            );
            while self.fine.len() > max / 2 {
                self.fine.pop_front();
            }
        }
    }

    /// Keyed carriers: (audio Hz, level dB over the floor), strongest first.
    fn candidates(&self) -> Vec<(f64, f32)> {
        let nt = self.frames.len();
        let nb = self.nb;
        if nt < 40 || nb < 3 {
            return Vec::new();
        }
        let df = self.rate / self.nf as f64;
        let (mut hi, mut lo, mut med) = (vec![0f32; nb], vec![0f32; nb], vec![0f32; nb]);
        let mut cols: Vec<Vec<f32>> = vec![Vec::with_capacity(nt); nb];
        let g = evened(&self.frames);
        for t in 0..nt {
            let (p, n) = (t.saturating_sub(1), (t + 1).min(nt - 1));
            let (a, b, c) = (&self.frames[p], &self.frames[t], &self.frames[n]);
            for k in 0..nb {
                let v = a[k] * g[p] + b[k] * g[t] + c[k] * g[n];
                cols[k].push(10.0 * (v / 3.0 + 1e-20).log10());
            }
        }
        for k in 0..nb {
            let mut s = cols[k].clone();
            s.sort_by(|a, b| a.total_cmp(b));
            med[k] = dsp::percentile_sorted(&s, 50.0);
            hi[k] = dsp::percentile_sorted(&s, self.hi_pct);
            lo[k] = dsp::percentile_sorted(&s, 20.0);
        }
        let floor = dsp::percentile_filter(&med, 50.0, ((2000.0 / df) as usize | 1).max(3));
        for k in 0..nb {
            hi[k] -= floor[k];
            lo[k] -= floor[k];
        }
        let duty: Vec<f32> = (0..nb)
            .map(|k| {
                cols[k]
                    .iter()
                    .filter(|&&v| v - floor[k] > 0.5 * hi[k])
                    .count() as f32
                    / nt as f32
            })
            .collect();
        // the carriers: peaks (over ±1 line) of the fine spectrogram's
        // keyed level, checked against the short one's line for keying
        let gf = evened(&self.fine);
        let (hif, dff) = self.fine_hi(&gf);
        let nbf = hif.len();
        let mut out = Vec::new();
        for kf in 1..nbf.saturating_sub(1) {
            let (a, b, c) = (hif[kf - 1], hif[kf], hif[kf + 1]);
            if b < a || b < c {
                continue;
            }
            let den = a - 2.0 * b + c;
            let d = if den < 0.0 { 0.5 * (a - c) / den } else { 0.0 };
            let f = (self.k0f + kf as i64) as f64 * dff + d as f64 * dff;
            let k = ((f / df).round() as i64 - self.k0).clamp(0, nb as i64 - 1) as usize;
            if b >= self.min_db
                && hi[k] >= self.min_db
                && lo[k] <= 6.0
                && (0.03..=0.9).contains(&duty[k])
            {
                out.push((f, b, kf));
            }
        }
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
        // key clicks: a hard-keyed carrier's sidebands ripple into peaks
        // 40-300 Hz either side, 15-35 dB under it and keyed with it (their
        // levels correlate 0.3-0.7 frame by frame); a pile-up's callers key
        // on their own (a carrier's leakage in the fine lines is gone by
        // 40 Hz)
        let col = |kf: usize| -> Vec<f32> {
            self.fine
                .iter()
                .zip(&gf)
                .map(|(f, g)| 10.0 * (f[kf] * g + 1e-20).log10())
                .collect()
        };
        let mut kept: Vec<(f64, f32, Vec<f32>)> = Vec::new();
        for (f, b, kf) in out {
            let c = col(kf);
            let click = kept.iter().any(|(g, gb, d)| {
                (40.0..=300.0).contains(&(f - g).abs()) && gb - b >= 10.0 && corr(&c, d) > 0.3
            });
            if !click {
                kept.push((f, b, c));
            }
        }
        kept.into_iter().map(|(f, b, _)| (f, b)).collect()
    }

    /// The fine spectrogram's keyed level (`hi_pct`) per line over its local
    /// floor (dB), and its line spacing.
    fn fine_hi(&self, g: &[f32]) -> (Vec<f32>, f64) {
        let dff = self.rate / (2 * self.nf) as f64;
        let (nt, nb) = (self.fine.len(), self.nbf);
        if nt < 20 || nb < 3 {
            return (Vec::new(), dff);
        }
        let (mut hi, mut med) = (vec![0f32; nb], vec![0f32; nb]);
        let mut col = Vec::with_capacity(nt);
        for k in 0..nb {
            col.clear();
            let lines = self.fine.iter().zip(g);
            col.extend(lines.map(|(f, g)| 10.0 * (f[k] * g + 1e-20).log10()));
            col.sort_by(|a, b| a.total_cmp(b));
            med[k] = dsp::percentile_sorted(&col, 50.0);
            hi[k] = dsp::percentile_sorted(&col, self.hi_pct);
        }
        let floor = dsp::percentile_filter(&med, 50.0, ((2000.0 / dff) as usize | 1).max(3));
        for k in 0..nb {
            hi[k] -= floor[k];
        }
        (hi, dff)
    }

    fn detect(&mut self) {
        for (off, _) in self.candidates() {
            if self.sigs.len() >= self.max_signals {
                break;
            }
            if self
                .sigs
                .iter()
                .any(|s| (off - s.off).abs().min((off - s.hz()).abs()) < self.spacing)
            {
                continue;
            }
            let mut ch = Channel::with_rate(off, self.rate);
            let mut buf = Vec::new();
            let (a, b) = self.hist.as_slices();
            ch.push_iq(a, &mut buf);
            ch.push_iq(b, &mut buf);
            let n0 = self.n_in - self.hist.len() as u64;
            let decim = (self.rate / ENV_FS).round() as u64;
            let buf_t = (n0 + decim - 1) as f64 / self.rate - self.delay;
            let now = self.now();
            self.sigs.push(Sig {
                id: self.next_id,
                off,
                ch,
                buf,
                buf_t,
                born: now,
                wpm: None,
                snr: -99.0,
                freq_fine: 0.0,
                last_t: -1.0,
                last_mark: 0.0,
                good: false,
                text: String::new(),
            });
            self.next_id += 1;
        }
    }

    fn decode_all(&mut self) {
        self.runs += 1;
        let now = self.now();
        let mut drop = Vec::new();
        for i in 0..self.sigs.len() {
            let s = &mut self.sigs[i];
            if s.buf.len() < (3.0 * ENV_FS) as usize {
                continue;
            }
            // with the network reading the text, the classical decoder only
            // gives speed, SNR and frequency: every third run is enough
            // (staggered over the signals), the first runs always
            let classical_due =
                !self.neural || s.wpm.is_none() || (self.runs + s.id as u64).is_multiple_of(3);
            let mut r = if classical_due {
                decode::decode(
                    &s.buf,
                    &DecodeOpts {
                        // this signal's carrier, near where it was found
                        // (a neighbour in the channel's ±210 Hz must not
                        // take it over, nor the search walk to it run by run)
                        f0: Some(0.0),
                        span: ANCHOR_HZ,
                        wpm: s.wpm,
                        t0: s.buf_t,
                        split: true,
                        strict: true,
                    },
                )
            } else {
                decode::CwResult {
                    snr: -99.0,
                    ..Default::default()
                }
            };
            let mut net_ok = false;
            let classical_clean =
                r.wpm > 0.0 && r.marks >= 8 && r.cost < 0.05 && r.snr >= self.classical_above;
            if self.neural && !classical_clean {
                // 8 s: what is emitted is 3 s old, with 5 s before it
                let w = (8.0 * ENV_FS) as usize;
                let from = s.buf.len().saturating_sub(w);
                // centred on this signal's own carrier, not the loudest one
                // in the channel (a pile-up's callers are within its ±210 Hz)
                r.chars = net::decode_near(
                    &s.buf[from..],
                    s.buf_t + from as f64 / ENV_FS,
                    s.freq_fine,
                    8.0,
                );
                // the network reads weaker signals than the classical fit
                // accepts: a few characters of its own make a signal good
                net_ok = r.chars.iter().filter(|c| c.1 != " ").count() >= 4;
            }
            if r.wpm > 0.0
                && r.marks >= 8
                && (5.0..=60.0).contains(&r.wpm)
                && r.snr > -15.0
                && r.cost < 0.05
            {
                // follow a good fit slowly (an operator drifts; a new one is caught by the search)
                s.wpm = Some(match s.wpm {
                    Some(w) => (0.7 * w + 0.3 * r.wpm).clamp(0.9 * w, 1.1 * w),
                    None => r.wpm,
                });
                s.snr = r.snr;
                s.freq_fine = r.freq.clamp(-ANCHOR_HZ, ANCHOR_HZ);
                s.good = true;
            }
            if net_ok {
                s.good = true;
            }
            let u = 1.2 / s.wpm.unwrap_or(20.0);
            let hold = (40.0 * u).max(3.0);
            // re-decodes move start times by a few ms: closer than 2 units to
            // the last emitted character is that one again
            let new: Vec<(f64, String)> = if s.good {
                r.chars
                    .into_iter()
                    .filter(|(t, _)| s.last_t + 2.0 * u < *t && *t < now - hold)
                    .collect()
            } else {
                Vec::new()
            };
            // a silence too long for any character and its gaps (2 s or 25
            // dots) is a pause between words or overs: a space, also where
            // the decoder gave none
            let pause = (25.0 * u).max(2.0);
            let mut prev = (!s.text.is_empty() && !s.text.ends_with(' ')).then_some(s.last_mark);
            let mut spaced: Vec<(f64, String)> = Vec::with_capacity(new.len());
            for c in new {
                if c.1 == " " {
                    prev = None;
                } else {
                    if prev.is_some_and(|p| c.0 - p > pause) {
                        spaced.push((c.0, " ".to_string()));
                    }
                    prev = Some(c.0);
                }
                spaced.push(c);
            }
            let new = spaced;
            if let Some(last) = new.last() {
                s.last_t = last.0;
                if let Some(m) = new.iter().rev().find(|c| c.1 != " ") {
                    s.last_mark = s.last_mark.max(m.0);
                }
                let mut txt: String = new.iter().map(|c| c.1.as_str()).collect();
                if s.text.ends_with(' ') && txt.starts_with(' ') {
                    txt = txt.trim_start_matches(' ').to_string();
                }
                if !txt.trim().is_empty() || (!s.text.is_empty() && !s.text.ends_with(' ')) {
                    s.text.push_str(&txt);
                    if s.text.len() > 400 {
                        let cut = s.text.len() - 400;
                        let cut = (cut..s.text.len())
                            .find(|&c| s.text.is_char_boundary(c))
                            .unwrap_or(0);
                        s.text.drain(..cut);
                    }
                    self.events.push(Event {
                        id: s.id,
                        hz: s.hz(),
                        text: txt,
                        wpm: s.wpm.unwrap_or(0.0),
                        snr: s.snr,
                        t: new[0].0,
                    });
                }
            }
            let idle = now - s.last_mark.max(s.born);
            if idle > 60.0 || (!s.good && now - s.born > 20.0) || self.shadow(i) {
                drop.push(i);
            }
        }
        for i in drop.into_iter().rev() {
            self.sigs.remove(i);
        }
    }

    /// A weaker signal within 150 Hz that decodes the same text (a key
    /// click or sideband of a strong one).
    fn shadow(&self, i: usize) -> bool {
        let s = &self.sigs[i];
        let a: String = s.text.chars().filter(|&c| c != ' ').collect();
        let a: Vec<char> = a.chars().collect();
        if a.len() < 12 {
            return false;
        }
        let tail: String = a[a.len() - 12..].iter().collect();
        self.sigs.iter().enumerate().any(|(j, o)| {
            j != i
                && (o.hz() - s.hz()).abs() <= 150.0
                && o.snr >= s.snr
                && o.text
                    .chars()
                    .filter(|&c| c != ' ')
                    .collect::<String>()
                    .contains(&tail)
        })
    }

    /// New text since the last call.
    pub fn poll(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Signals that have decoded, by frequency.
    pub fn active(&self) -> Vec<Active> {
        let mut v: Vec<Active> = self
            .sigs
            .iter()
            .filter(|s| s.good)
            .map(|s| Active {
                id: s.id,
                hz: s.hz(),
                wpm: s.wpm.unwrap_or(0.0),
                snr: s.snr,
            })
            .collect();
        v.sort_by(|a, b| a.hz.total_cmp(&b.hz));
        v
    }
}

fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos()) as f32)
        .collect()
}

/// Per frame, the gain that takes out what rose on every line at once: noise
/// the AGC lifts in a station's pauses (or before its first mark, when one
/// tunes there), a crash of static. Else that is every line's loudest, and
/// all of them look keyed.
fn evened(frames: &VecDeque<Vec<f32>>) -> Vec<f32> {
    let quiet: Vec<f32> = frames
        .iter()
        .map(|f| {
            let mut v = f.clone();
            let k = v.len() / 4;
            *v.select_nth_unstable_by(k, f32::total_cmp).1 + 1e-20
        })
        .collect();
    let usual = 2.0 * dsp::median(&quiet);
    quiet.iter().map(|q| (usual / q).min(1.0)).collect()
}

/// Pearson correlation.
fn corr(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len()) as f32;
    if n < 2.0 {
        return 0.0;
    }
    let (ma, mb) = (a.iter().sum::<f32>() / n, b.iter().sum::<f32>() / n);
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (x - ma, y - mb);
        sab += x * y;
        saa += x * x;
        sbb += y * y;
    }
    sab / (saa * sbb).sqrt().max(1e-20)
}
