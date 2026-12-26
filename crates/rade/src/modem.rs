// SPDX-License-Identifier: GPL-3.0-or-later AND BSD-2-Clause
//! RADE V2's modem, receiving side: a port of `rade_rx_v2.c`,
//! `rade_v2_ofdm.c` and `rade_bpf.c` of rade_c v2.0.0 (BSD-2-Clause,
//! Copyright 2024-2026 David Rowe, Peter B Marks; NOTICE-rade.md).
//!
//! 14 carriers 62.5 Hz apart around 1500 Hz, symbols of 16 ms with a
//! cyclic prefix of 4 ms, two of them a frame; no pilots. The timing and
//! the frequency come from the prefix's correlation with the symbol's end
//! (so within ±31.25 Hz), which of two symbols begins a frame from a small
//! network. A signal further off is refused, with the direction to tune.
//!
//! Changes: a signal 2, 4, ... carriers off passes the reference's check of
//! the carriers (and is decoded to garble); here `Status` says so, from
//! where in the spectrum the block of carriers is. And the reference limits its gain control to ±20 dB (it expects
//! a sound card's level); here the level doesn't matter.

use crate::fargan::FEATURES;
use crate::net::{Decoder, FRAMES, FrameSync, LATENT};
use crate::nn::{BadWeights, Blob};
use num_complex::{Complex32 as C32, Complex64 as C64};
use std::f32::consts::{PI, TAU};

pub const FS: f32 = 8000.0;
const NC: usize = 14;
const M: usize = 128;
const NCP: usize = 32;
/// Samples of a symbol with its prefix.
pub const SYM: usize = M + NCP;
/// Where the DFT begins in a symbol, and the phase that this gives.
const CP_START: usize = NCP - 16;
const CP_PHASE: f32 = 8.0;

/// Smoothing of the prefix correlation, of the frequency and the frame
/// sync.
const ALPHA: f32 = 0.95;
const BETA: f32 = 0.999;
const TIMING_KP: f32 = 0.002;
const TIMING_KI: f32 = 2e-6;
const TIMING_RATE_MAX: f32 = 250e-6 * SYM as f32;
/// The correlation of a signal, and the peak to minimum of a carrier.
const T_SIG: f32 = 0.38;
const T_SINE: f32 = 4.0;
const T_EOO: f32 = 0.75;
const ALPHA_EOO: f32 = 0.7;
/// Symbols without a signal before the sync goes.
const HANGOVER: u32 = 75;
const SHIFT: usize = SYM / 4;
const AGC_ALPHA: f32 = 0.99875;

/// The wrong-carrier detector: symbols correlated, the lag's spread.
const WK_N: usize = 16;
const WK_D: usize = 4;
const WK_BUF: usize = (WK_N + 2) * SYM + WK_D;
const WK_T: f32 = 0.08;
const WK_SYNC_ALPHA: f32 = 0.96;
const WK_SYNC_T: f32 = -0.05;
const DIR_BIAS: f32 = 1.74;
const DIR_T: f32 = 1.0;
const DIR_NMIN: u32 = 50;
const DIR_TIMEOUT: i64 = 100;

/// The spectrum watched for the block of carriers: from this multiple of
/// the carriers' spacing, this many; its smoothing, and the symbols before
/// it says something.
const FIRST: usize = 4;
const BINS: usize = 41;
const SPECTRUM_ALPHA: f32 = 0.97;
const SPECTRUM_MIN: u32 = 60;
/// The first carrier's multiple.
const CARRIER_1: usize = 17;

const NTAP: usize = 101;

/// A band-pass: down to 0 Hz, a windowless sinc low-pass, back up.
struct Bpf {
    h: [f32; NTAP],
    /// The last samples, twice, so that a window of them is in one piece.
    mem: [C32; 2 * NTAP],
    at: usize,
    phase: C32,
    step: C32,
}

impl Bpf {
    fn new(bandwidth: f32, centre: f32) -> Self {
        let b = bandwidth / FS;
        let mut h = [0f32; NTAP];
        for (i, h) in h.iter_mut().enumerate() {
            let x = PI * (i as f32 - (NTAP / 2) as f32) * b;
            *h = if x == 0.0 { b } else { b * x.sin() / x };
        }
        Self {
            h,
            mem: [C32::ZERO; 2 * NTAP],
            at: 0,
            phase: C32::ONE,
            step: C32::cis(-TAU * centre / FS),
        }
    }

    fn run(&mut self, x: &mut [C32]) {
        for v in x {
            self.phase *= self.step;
            let y = *v * self.phase;
            self.mem[self.at] = y;
            self.mem[self.at + NTAP] = y;
            self.at = (self.at + 1) % NTAP;
            // the taps are symmetric: either way round
            let w = &self.mem[self.at..self.at + NTAP];
            let s: C32 = w.iter().zip(&self.h).map(|(m, h)| m * h).sum();
            *v = s * self.phase.conj();
        }
        self.phase /= self.phase.norm();
    }
}

/// The carriers' DFT.
struct Ofdm {
    fwd: Vec<[C32; M]>,
    inv: Vec<[C32; NC]>,
    corr: [C32; NC],
    /// The end of over's pilot, per carrier.
    pend: [f32; NC],
}

impl Ofdm {
    fn new() -> Self {
        let w = |c: usize| TAU * (CARRIER_1 + c) as f32 / M as f32;
        const BARKER: [f32; 13] = [1., 1., 1., 1., 1., -1., -1., 1., 1., -1., 1., -1., 1.];
        Self {
            fwd: (0..NC)
                .map(|c| std::array::from_fn(|n| C32::cis(-w(c) * n as f32)))
                .collect(),
            inv: (0..M)
                .map(|n| std::array::from_fn(|c| C32::cis(w(c) * n as f32) / M as f32))
                .collect(),
            corr: std::array::from_fn(|c| C32::cis(CP_PHASE * w(c))),
            pend: std::array::from_fn(|c| {
                2f32.sqrt() * BARKER[c % 13] * if c % 2 == 1 { -1.0 } else { 1.0 }
            }),
        }
    }

    fn dft(&self, c: usize, x: &[C32]) -> C32 {
        x[..M].iter().zip(&self.fwd[c]).map(|(a, b)| a * b).sum()
    }

    /// The latent vector of two symbols.
    fn demod(&self, x: &[C32]) -> [f32; LATENT] {
        let mut z = [0f32; LATENT];
        for (z, x) in z
            .as_chunks_mut::<{ 2 * NC }>()
            .0
            .iter_mut()
            .zip(x.as_chunks::<SYM>().0)
        {
            for (c, z) in z.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let s = self.dft(c, &x[CP_START..]) * self.corr[c];
                *z = [s.re, s.im];
            }
        }
        z
    }

    /// How much of the channel's response to the end-of-over pilot falls
    /// within the prefix (all of it when it is that pilot).
    fn eoo(&self, x: &[C32]) -> f32 {
        let h: [C32; NC] = std::array::from_fn(|c| self.dft(c, x) / self.pend[c]);
        let (mut total, mut cp) = (1e-12, 0.0);
        for (n, w) in self.inv.iter().enumerate() {
            let e = h.iter().zip(w).map(|(a, b)| a * b).sum::<C32>().norm_sqr();
            total += e;
            if !(NCP..M - NCP).contains(&n) {
                cp += e;
            }
        }
        cp / total
    }
}

/// The offset that the prefix correlation's phase gives.
fn hz(corr: C32) -> f32 {
    -corr.arg() * FS / (TAU * M as f32)
}

/// What a block of input gave.
#[derive(Debug, Clone, Default)]
pub struct Block {
    /// 4 frames of vocoder features.
    pub features: Option<[[f32; FEATURES]; FRAMES]>,
    /// The other end ended its over.
    pub eoo: bool,
}

/// The receiver's state, for display and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Status {
    pub sync: bool,
    /// In 3 kHz (dB); of a signal that is there.
    pub snr: f32,
    /// How far the signal is from its place (Hz); without sync an estimate
    /// that says something only when `mistuned` does.
    pub offset: f32,
    /// Where a symbol begins (samples).
    pub timing: f32,
    /// A signal is there, but further than 31 Hz off: 1 too high in
    /// frequency, -1 too low. In sync too (what is decoded is garble then).
    pub mistuned: i8,
    /// The data channel's last soft bit.
    pub bit: f32,
}

pub struct Modem {
    ofdm: Ofdm,
    bpf: Bpf,
    decoder: Decoder,
    frame_sync: FrameSync,
    synced: bool,
    count: u32,
    count1: u32,
    symbol: i64,
    agc_target: f32,
    agc_power: f32,
    /// Timing: tracked, its drift per symbol, and the correlation's peak.
    delta: f32,
    rate: f32,
    peak: usize,
    offset: f32,
    snr_offset: f32,
    snr: f32,
    even: f32,
    odd: f32,
    eoo: f32,
    /// Frame-to-frame correlation: now, and smoothed while in sync.
    rho: f32,
    rho_sync: f32,
    dir: C32,
    dir_n: u32,
    /// The correlation's peaks over the same time: the offset, but for
    /// whole carriers.
    dir_peak: C32,
    dir_last: i64,
    mistuned: i8,
    /// The power around each multiple of 62.5 Hz (from the offset), over
    /// so many symbols, and how many carriers off it says the signal is.
    spectrum: [f32; BINS],
    spectrum_n: u32,
    carriers: Option<i32>,
    bit: f32,
    history: Vec<C32>,
    /// The last three symbols' samples.
    buf: [C32; 3 * SYM],
    /// The last two symbols, on frequency.
    on: [C32; 2 * SYM],
    phase: C32,
    corr: [C32; SYM],
    need: usize,
}

impl Modem {
    pub fn new(b: &Blob) -> Result<Self, BadWeights> {
        let bandwidth = 1.2 * (NC - 1) as f32 * FS / M as f32;
        let centre = 1500.0 - FS / M as f32 / 2.0;
        let target = 10f32.powf(-3.0 / 20.0);
        Ok(Self {
            ofdm: Ofdm::new(),
            bpf: Bpf::new(bandwidth, centre),
            decoder: Decoder::new(b)?,
            frame_sync: FrameSync::new(b)?,
            synced: false,
            count: 0,
            count1: 0,
            symbol: 0,
            agc_target: target,
            agc_power: target * target,
            delta: 0.0,
            rate: 0.0,
            peak: 0,
            offset: 0.0,
            snr_offset: 10.0 * (3000.0 / bandwidth).log10(),
            snr: 0.0,
            even: 0.0,
            odd: 0.0,
            eoo: 0.0,
            rho: 0.0,
            rho_sync: 0.0,
            dir: C32::ZERO,
            dir_n: 0,
            dir_peak: C32::ZERO,
            dir_last: -1_000_000,
            mistuned: 0,
            spectrum: [0.0; BINS],
            spectrum_n: 0,
            carriers: None,
            bit: 0.0,
            history: vec![C32::ZERO; WK_BUF],
            buf: [C32::ZERO; 3 * SYM],
            on: [C32::ZERO; 2 * SYM],
            phase: C32::ONE,
            corr: [C32::ZERO; SYM],
            need: SYM,
        })
    }

    /// The samples the next block must have.
    pub fn need(&self) -> usize {
        self.need
    }

    pub fn status(&self) -> Status {
        let hint = self.mistuned as i32;
        let off = match self.carriers {
            Some(k) if self.synced || hint != 0 => k,
            _ => hint,
        };
        let fine = match self.synced {
            true => self.offset,
            false => hz(self.dir_peak),
        };
        Status {
            sync: self.synced,
            snr: self.snr,
            offset: fine + off as f32 * FS / M as f32,
            timing: self.delta,
            mistuned: off.signum() as i8,
            bit: self.bit,
        }
    }

    /// The spectrum of a block of input as it came, on the carriers' grid,
    /// while in sync or while `wrong_carrier` finds out a direction.
    fn watch(&mut self, x: &[C32]) {
        if !self.synced && self.dir_n == 0 {
            self.spectrum_n = 0;
            self.carriers = None;
            return;
        }
        let fine = match self.synced {
            true => self.offset,
            false => hz(self.dir_peak),
        };
        let x = &x[x.len().saturating_sub(M)..];
        // a cumulative mean at first
        self.spectrum_n += 1;
        let alpha = SPECTRUM_ALPHA.min(1.0 - 1.0 / self.spectrum_n as f32);
        for (b, p) in self.spectrum.iter_mut().enumerate() {
            let step = C32::cis(-TAU * ((FIRST + b) as f32 / M as f32 + fine / FS));
            let mut w = C32::ONE;
            let mut s = C32::ZERO;
            for v in x {
                s += v * w;
                w *= step;
            }
            *p = alpha * *p + (1.0 - alpha) * s.norm_sqr();
        }
        if self.spectrum_n >= SPECTRUM_MIN {
            // (without sync kept to the end: the signal may be over)
            let k = self.carriers_off();
            if k.is_some() || self.synced {
                self.carriers = k;
            }
        }
    }

    /// How many carriers off the signal is, if its block of 14 stands out
    /// of the spectrum there and not where it should be: compared with the
    /// two places beyond each of its edges. In sync that is an even
    /// number, else an odd one (`wrong_carrier`).
    fn carriers_off(&self) -> Option<i32> {
        let stands = |k: i32| -> f32 {
            let at = (CARRIER_1 - FIRST) as i32 + k;
            let mean = |from: i32, n: i32| {
                let r = from.max(0) as usize..((from + n).max(0) as usize).min(BINS);
                self.spectrum[r].iter().sum::<f32>() / n as f32
            };
            mean(at, NC as i32) / (mean(at - 2, 2).max(mean(at + NC as i32, 2)) + 1e-20)
        };
        let k = (-10..=10)
            .filter(|k| (k % 2 == 0) == self.synced)
            .max_by(|&a, &b| stands(a).total_cmp(&stands(b)))?;
        // clearly better than here, and than what it said last
        let old = self.carriers.unwrap_or(0);
        let clear = stands(k) > 1.5 && stands(k) > 1.3 * stands(0);
        match clear && (k == old || stands(k) > 1.3 * stands(old)) {
            true => Some(k),
            false => self.carriers.filter(|_| clear),
        }
    }

    /// `need()` samples (8 kHz; of a real signal the imaginary part is 0).
    pub fn push(&mut self, x: &mut [C32]) -> Block {
        assert_eq!(x.len(), self.need);
        if !x.iter().map(|v| v.norm_sqr()).sum::<f32>().is_finite() {
            x.fill(C32::ZERO);
        }
        let raw = x.to_vec();
        self.bpf.run(x);
        for v in &*x {
            self.agc_power = AGC_ALPHA * self.agc_power + (1.0 - AGC_ALPHA) * v.norm_sqr();
        }
        let gain = self.agc_target / (self.agc_power.sqrt() + 1e-9);
        x.iter_mut().for_each(|v| *v *= gain);
        for buf in [&mut self.buf[..], &mut self.history[..]] {
            buf.copy_within(x.len().., 0);
            let at = buf.len() - x.len();
            buf[at..].copy_from_slice(x);
        }

        self.correlate();
        let signal = self.detect();
        self.wrong_carrier();
        self.watch(&raw);

        let mut out = Block::default();
        self.need = SYM;
        if self.synced {
            self.track(signal);
            self.take_symbol();
            self.eoo =
                ALPHA_EOO * self.eoo + (1.0 - ALPHA_EOO) * self.ofdm.eoo(&self.on[SYM + NCP..]);
            if self.eoo > T_EOO {
                self.drop_sync();
                self.corr.fill(C32::ZERO);
                out.eoo = true;
            } else {
                out.features = self.frame();
            }
            if self.synced {
                self.adjust();
            }
        } else {
            self.acquire(signal);
        }
        self.symbol += 1;
        out
    }

    /// The prefix's correlation with the symbol's end, for each place a
    /// symbol may begin.
    fn correlate(&mut self) {
        for (g, c) in self.corr.iter_mut().enumerate() {
            let at = SYM + g - NCP;
            let (a, b) = (&self.buf[at..at + NCP], &self.buf[at + M..at + SYM]);
            let (mut r, mut e) = (C32::ZERO, 1e-12);
            for (a, b) in a.iter().zip(b) {
                r += a * b.conj();
                e += a.norm_sqr() + b.norm_sqr();
            }
            *c = *c * ALPHA + r * ((1.0 - ALPHA) * 2.0 / e);
        }
    }

    /// The correlation's peak: is there a signal (that isn't a carrier)?
    fn detect(&mut self) -> bool {
        let (mut max, mut min) = (-1f32, f32::MAX);
        for (g, c) in self.corr.iter().enumerate() {
            let m = c.norm();
            if m > max {
                (max, self.peak) = (m, g);
            }
            min = min.min(m);
        }
        let rho = max.clamp(1e-6, 1.0 - 1e-6);
        // the reference's line from the correlation to the SNR
        self.snr =
            1.243_925_6 * (10.0 * (rho / (1.0 - rho)).log10() - self.snr_offset) + 3.332_539_3;
        max > T_SIG && max / (min + 1e-12) >= T_SINE
    }

    /// The offset the correlation's phase gives (Hz).
    fn peak_offset(&self) -> f32 {
        hz(self.corr[self.peak])
    }

    /// Neighbouring frames resemble each other: their correlation is
    /// positive on the right carriers and changes its sign a carrier off.
    /// How it turns with the lag says to which side.
    fn wrong_carrier(&mut self) {
        let f = if self.synced {
            self.offset
        } else {
            self.peak_offset()
        } as f64;
        let n0 = WK_BUF - WK_N * SYM;
        let a = &self.history[n0..];
        let corr = |lag: usize, theta: f64| -> C64 {
            let b = &self.history[n0 - lag..WK_BUF - lag];
            let mut r = C64::ZERO;
            for (a, b) in a.as_chunks::<SYM>().0.iter().zip(b.as_chunks::<SYM>().0) {
                let s: C32 = a.iter().zip(b).map(|(a, b)| a * b.conj()).sum();
                r += C64::new(s.re as f64, s.im as f64);
            }
            r * C64::cis(theta)
        };
        let turn = -std::f64::consts::TAU / FS as f64;
        let lag = 2 * SYM;
        let b = &self.history[n0 - lag..WK_BUF - lag];
        let p: f32 = a.iter().chain(b).map(|v| v.norm_sqr()).sum();
        self.rho = (corr(lag, turn * f * lag as f64).re / (0.5 * p as f64 + 1e-12)) as f32;

        if self.synced || self.symbol - self.dir_last > DIR_TIMEOUT {
            self.dir = C32::ZERO;
            self.dir_n = 0;
            self.dir_peak = C32::ZERO;
            self.mistuned = 0;
            return;
        }
        let centre = 1500.0 - FS as f64 / M as f64 / 2.0;
        let side = |d: i32| {
            let l = lag as i32 + d;
            let r = corr(l as usize, turn * (f * l as f64 + centre * d as f64));
            C32::new(r.re as f32, r.im as f32)
        };
        self.dir += side(WK_D as i32) * side(-(WK_D as i32)).conj();
        self.dir_n += 1;
        self.dir_peak += self.corr[self.peak];
        let slope = self.dir.arg().to_degrees() / (2 * WK_D) as f32 - DIR_BIAS;
        self.mistuned = match slope {
            _ if self.dir_n < DIR_NMIN => 0,
            s if s > DIR_T => 1,
            s if s < -DIR_T => -1,
            _ => 0,
        };
    }

    fn acquire(&mut self, signal: bool) {
        self.count = if signal { self.count + 1 } else { 0 };
        if self.count < 5 {
            return;
        }
        self.count = 0;
        if self.rho < WK_T {
            self.dir_last = self.symbol;
            self.corr.fill(C32::ZERO);
            return;
        }
        self.synced = true;
        self.spectrum_n = 0;
        self.carriers = None;
        self.delta = self.peak as f32;
        self.rate = 0.0;
        self.offset = self.peak_offset();
        self.count1 = 0;
        (self.even, self.odd, self.eoo) = (0.0, 0.0, 0.0);
        self.rho_sync = self.rho;
    }

    fn drop_sync(&mut self) {
        self.synced = false;
        self.count = 0;
        self.count1 = 0;
        self.eoo = 0.0;
    }

    /// Follows timing and frequency; ends the sync when the signal is
    /// gone, is another one, or turns out to be on the wrong carriers.
    /// (The symbol at hand is still taken.)
    fn track(&mut self, signal: bool) {
        let offset = self.peak_offset();
        let err = self.peak as f32 - self.delta;
        if self.corr[self.peak].norm() > T_SIG {
            self.rate = (self.rate + TIMING_KI * err).clamp(-TIMING_RATE_MAX, TIMING_RATE_MAX);
        }
        self.delta += self.rate + TIMING_KP * err;
        self.offset = BETA * self.offset + (1.0 - BETA) * offset;

        self.count = if signal { 0 } else { self.count + 1 };
        let another = (self.peak as f32 - self.delta).abs() > NCP as f32
            || (offset - self.offset).abs() > 5.0;
        let there = self.corr[self.peak].norm() > T_SIG;
        self.count1 = if there && another { self.count1 + 1 } else { 0 };
        if self.count == HANGOVER || self.count1 == 5 {
            self.synced = false;
            self.count = 0;
            self.count1 = 0;
        }
        self.rho_sync = WK_SYNC_ALPHA * self.rho_sync + (1.0 - WK_SYNC_ALPHA) * self.rho;
        if self.rho_sync < WK_SYNC_T {
            self.synced = false;
            self.count = 0;
            self.count1 = 0;
            self.rho_sync = 0.0;
            self.dir_last = self.symbol;
            self.corr.fill(C32::ZERO);
        }
    }

    /// The newest whole symbol, on frequency.
    fn take_symbol(&mut self) {
        let at = SYM + self.delta as usize - NCP;
        let step = C32::cis(-TAU * self.offset / FS);
        self.on.copy_within(SYM.., 0);
        for (o, x) in self.on[SYM..].iter_mut().zip(&self.buf[at..]) {
            self.phase *= step;
            *o = self.phase * x;
        }
        self.phase /= self.phase.norm();
    }

    /// The frame that ends with this symbol, if one does.
    fn frame(&mut self) -> Option<[[f32; FEATURES]; FRAMES]> {
        let z = self.ofdm.demod(&self.on);
        let m = self.frame_sync.metric(&z);
        let (mine, other) = match self.symbol % 2 {
            0 => (&mut self.even, self.odd),
            _ => (&mut self.odd, self.even),
        };
        *mine = BETA * *mine + (1.0 - BETA) * m;
        if *mine <= other {
            return None;
        }
        let (f, bit) = self.decoder.decode(&z);
        self.bit = bit;
        Some(f)
    }

    /// Keeps the symbol's beginning in the middle of the buffer.
    fn adjust(&mut self) {
        if self.delta > (3 * SYM / 4) as f32 {
            self.delta -= SHIFT as f32;
            self.corr.rotate_left(SHIFT);
            self.need = SYM + SHIFT;
        } else if self.delta < (SYM / 4) as f32 {
            self.delta += SHIFT as f32;
            self.corr.rotate_right(SHIFT);
            self.need = SYM - SHIFT;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MODEL;

    /// 4 s of an over: 100 latent vectors as the receiver took them from a
    /// clean signal of rade_c's transmitter (its input_sample.wav; 0.6 a
    /// step), and the features that rade_c decoded from them (the first in
    /// steps of 1/7.5, the others of 1/16).
    const OVER: &[u8; 100 * (LATENT + FRAMES * FEATURES)] = include_bytes!("../tests/over.bin");

    fn over() -> (Vec<[f32; LATENT]>, Vec<[f32; FEATURES]>) {
        let (z, f) = OVER.split_at(100 * LATENT);
        let z = z.as_chunks::<LATENT>().0;
        let f = f.as_chunks::<FEATURES>().0;
        (
            z.iter().map(|z| z.map(|v| 0.6 * v as i8 as f32)).collect(),
            f.iter()
                .map(|f| {
                    let mut f = f.map(|v| v as i8 as f32 / 16.0);
                    f[0] *= 16.0 / 7.5;
                    f
                })
                .collect(),
        )
    }

    /// The over on the air, `hz` off, in noise, after a second of it, with
    /// its end: a real signal at 8 kHz.
    fn transmit(z: &[[f32; LATENT]], hz: f32, noise: f32) -> Vec<C32> {
        let o = Ofdm::new();
        let mut x = vec![0f32; 8000];
        let mut phase = 0f32;
        let mut symbol = |s: [C32; NC], x: &mut Vec<f32>| {
            let t: Vec<C32> = o
                .inv
                .iter()
                .map(|w| w.iter().zip(&s).map(|(a, b)| a * b).sum())
                .collect();
            for v in t[M - NCP..].iter().chain(&t) {
                x.push((v * C32::cis(phase)).re);
                phase = (phase + TAU * hz / FS) % TAU;
            }
        };
        for z in z {
            for z in z.as_chunks::<{ 2 * NC }>().0 {
                // the receiver's timing leaves 8 samples of delay in the phase
                let s = std::array::from_fn(|c| C32::new(z[2 * c], z[2 * c + 1]) * o.corr[c]);
                symbol(s, &mut x);
            }
        }
        for _ in 0..6 {
            symbol(std::array::from_fn(|c| C32::from(17.0 * o.pend[c])), &mut x);
        }
        x.resize(x.len() + 8000, 0.0);
        let mut seed = 1u32;
        let mut uniform = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
        };
        x.iter()
            .map(|v| C32::from(v + noise * (0..12).map(|_| uniform()).sum::<f32>()))
            .collect()
    }

    type Heard = (Vec<[f32; FEATURES]>, Vec<Status>, u32);

    fn receive(x: &[C32]) -> Heard {
        let mut m = Modem::new(&Blob::parse(MODEL).unwrap()).unwrap();
        let (mut f, mut st, mut eoo, mut at) = (Vec::new(), Vec::new(), 0, 0);
        while at + m.need() <= x.len() {
            let n = m.need();
            let b = m.push(&mut x[at..at + n].to_vec());
            at += n;
            f.extend(b.features.iter().flatten());
            eoo += b.eoo as u32;
            st.push(m.status());
        }
        (f, st, eoo)
    }

    /// The rms difference of the cepstrum and pitch from the end of an
    /// over, over the features' own spread.
    fn error(a: &[[f32; FEATURES]], b: &[[f32; FEATURES]]) -> f32 {
        let n = a.len() as f32;
        (0..19)
            .map(|k| {
                let mean = b.iter().map(|b| b[k]).sum::<f32>() / n;
                let var = b.iter().map(|b| (b[k] - mean).powi(2)).sum::<f32>();
                a.iter()
                    .zip(b)
                    .map(|(a, b)| (a[k] - b[k]).powi(2))
                    .sum::<f32>()
                    / var
            })
            .sum::<f32>()
            .sqrt()
            / 19f32.sqrt()
    }

    #[test]
    fn decodes_as_rade_c() {
        let (z, want) = over();
        let mut d = Decoder::new(&Blob::parse(MODEL).unwrap()).unwrap();
        let got: Vec<_> = z.iter().flat_map(|z| d.decode(z).0).collect();
        let e = error(&got, &want);
        // rade_c computes with float weights, here they are int8
        assert!(e < 0.15, "{e}");
    }

    #[test]
    fn receives_an_over() {
        let (z, want) = over();
        // SNR: none, 6 and 0 dB; rade_c has 0.36 at 6 dB and 0.62 at 0 dB
        for (hz, noise, limit) in [(0.0, 0.0, 0.4), (-22.0, 0.3, 0.5), (25.0, 0.6, 0.7)] {
            let (f, st, eoo) = receive(&transmit(&z, hz, noise));
            let synced = st.iter().find(|s| s.sync).expect("no sync");
            assert!(st.iter().all(|s| s.mistuned == 0), "{hz}");
            assert!((synced.offset - hz).abs() < 5.0, "{hz}: {synced:?}");
            assert_eq!(eoo, 1, "{hz}");
            assert!(!st.last().unwrap().sync);
            // the last 2 s before the end, wherever they are
            let best = (0..=f.len() - 200)
                .map(|at| error(&f[at..at + 200], &want[196..396]))
                .fold(f32::MAX, f32::min);
            assert!(best < limit, "{hz} Hz, noise {noise}: {best}");
        }
    }

    #[test]
    fn tells_which_way_to_tune() {
        let (z, _) = over();
        for (hz, noise) in [
            (62.0, 0.3),
            (80.0, 0.6),
            (-45.0, 0.6),
            (-62.0, 0.3),
            (125.0, 0.3),
            (-130.0, 0.3),
            (187.0, 0.6),
            (250.0, 0.3),
            (-500.0, 0.3),
        ] {
            let (f, st, _) = receive(&transmit(&z, hz, noise));
            // an even number of carriers off, it decodes, to garble
            assert!(f.is_empty() || hz.abs() > 100.0, "{hz}");
            let side = hz.signum() as i8;
            let of = |side| st.iter().filter(move |s| s.mistuned == side);
            assert!(of(side).count() > 20, "{hz}: no direction");
            // the first may be a guess of one carrier
            let s = of(side).next_back().unwrap();
            assert!((s.offset - hz).abs() < 3.0, "{hz}: {s:?}");
            assert_eq!(of(-side).count(), 0, "{hz}");
        }
    }

    #[test]
    fn silent_without_a_signal() {
        let tone: Vec<C32> = (0..40_000)
            .map(|i| {
                C32::from((TAU * 1500.0 * (i % 16) as f32 / FS).sin() + 0.01 * (i * i % 17) as f32)
            })
            .collect();
        for x in [
            transmit(&[], 0.0, 1.0).repeat(10),
            tone,
            vec![C32::from(f32::NAN); 20_000],
        ] {
            let (f, st, _) = receive(&x);
            assert!(f.is_empty());
            assert!(st.iter().all(|s| !s.sync && s.snr.is_finite()));
        }
    }
}
