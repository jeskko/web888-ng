// SPDX-License-Identifier: GPL-3.0-or-later
//! The channel from the reference cells: Wiener interpolation, first in
//! time on the carriers that have gain references, then over the carriers,
//! with what is known of the channel's delays, of its Doppler spread and of
//! each carrier's noise.

use crate::code::Soft;
use crate::phy::{Cell, Grid, Mode};
use num_complex::Complex32 as C32;
use std::collections::VecDeque;
use std::f32::consts::{PI, TAU};

/// References used before and after a cell, and carriers of the comb around
/// it.
const BEFORE: usize = 3;
const AROUND: usize = 12;
const NT: usize = 2 * BEFORE;
/// The part of the channel taken to have a Doppler spread this many times
/// the measured, but not over so many Hz.
const WIDE_PART: f32 = 0.05;
const WIDE: f32 = 5.0;
const WIDE_TOP: f32 = 1.0;
/// Points of the delay profile, over all delays that the comb tells apart.
const TAPS: usize = 64;

/// A received symbol: carriers -widest..=widest.
pub struct Symbol {
    pub y: Vec<C32>,
}

pub struct Estimator {
    mode: Mode,
    widest: i32,
    /// Noise power per carrier, smoothed.
    noise: Vec<f32>,
    /// Power of the channel, smoothed.
    power: f32,
    /// The delay profile, normalised, and the delays (samples) it is at.
    profile: [f32; TAPS],
    delays: [f32; TAPS],
    /// Correlation of a reference with the next on its carrier, and with the
    /// one after that. (Not with itself: that has the noise in it, whose
    /// estimate depends on this.)
    lag: (C32, C32),
    started: bool,
}

/// What a frame's estimate gives besides the cells.
pub struct Frame {
    /// The cells, symbol by symbol, kmin..=kmax of the grid.
    pub cells: Vec<Vec<Soft>>,
    /// Hz that the signal is off.
    pub offset: f32,
    /// Middle of the delay profile, samples.
    pub delay: f32,
    /// Signal to noise ratio, power.
    pub snr: f32,
}

/// Solves the Hermitian system a x = b (Cholesky), in place, n unknowns.
fn solve(a: &mut [C32], b: &mut [C32], n: usize) {
    for i in 0..n {
        for j in 0..=i {
            let mut s = a[i * n + j];
            for k in 0..j {
                s -= a[i * n + k] * a[j * n + k].conj();
            }
            a[i * n + j] = if i == j {
                C32::new(s.re.max(1e-9).sqrt(), 0.0)
            } else {
                s / a[j * n + j].re
            };
        }
    }
    for i in 0..n {
        for k in 0..i {
            let t = a[i * n + k] * b[k];
            b[i] -= t;
        }
        b[i] /= a[i * n + i].re;
    }
    for i in (0..n).rev() {
        for k in i + 1..n {
            let t = a[k * n + i].conj() * b[k];
            b[i] -= t;
        }
        b[i] /= a[i * n + i].re;
    }
}

impl Estimator {
    /// `snr`: a first guess.
    pub fn new(mode: Mode, symbols: &VecDeque<Symbol>, snr: f32) -> Self {
        let widest = mode.widest();
        let n = symbols.len().max(1) as f32;
        let mean: f32 = symbols
            .iter()
            .flat_map(|s| &s.y[widest as usize + 4..])
            .map(|y| y.norm_sqr())
            .sum::<f32>()
            / n
            / (widest - 3) as f32;
        let snr = snr.clamp(0.3, 100.0);
        let g = mode.useful() as f32 / mode.comb().0 as f32;
        Self {
            mode,
            widest,
            noise: vec![mean / (1.0 + snr); 2 * widest as usize + 1],
            power: mean * snr / (1.0 + snr),
            profile: [1.0 / TAPS as f32; TAPS],
            delays: std::array::from_fn(|i| g * ((i as f32 + 0.5) / TAPS as f32 - 0.5)),
            lag: (C32::ZERO, C32::ZERO),
            started: false,
        }
    }

    /// Symbols needed before and after a frame.
    pub fn margin(mode: Mode) -> usize {
        BEFORE * mode.comb().1 as usize
    }

    /// The delay profile moves by this many samples (the FFT's window did).
    pub fn shift(&mut self, by: f32) {
        let step = self.delays[1] - self.delays[0];
        let old = self.profile;
        for (i, p) in self.profile.iter_mut().enumerate() {
            let j = (i as f32 - by / step).round();
            *p = if j >= 0.0 && j < TAPS as f32 {
                old[j as usize]
            } else {
                0.0
            };
        }
    }

    /// Doppler spread (Hz, one sigma) as the references' correlation says.
    pub fn doppler(&self) -> f32 {
        let (_, y, _) = self.mode.comb();
        let t = y as f32 * self.mode.symbol() as f32 / crate::phy::FS;
        if self.lag.0 == C32::ZERO {
            return 1.0;
        }
        // Gaussian: ln r(1) = -a, ln r(2) = -4 a
        let r = (self.lag.1.norm() / self.lag.0.norm()).clamp(0.01, 0.9999);
        ((-r.ln() / 6.0).sqrt() / (PI * t)).clamp(0.02, 5.0)
    }

    /// Delay spread, samples: the profile's width at a hundredth of its top.
    pub fn spread(&self) -> f32 {
        let (a, b) = self.edges();
        self.delays[b] - self.delays[a]
    }

    fn edges(&self) -> (usize, usize) {
        let top = self.profile.iter().fold(0f32, |a, b| a.max(*b)) * 0.03;
        let a = self.profile.iter().position(|p| *p > top).unwrap_or(0);
        let b = self.profile.iter().rposition(|p| *p > top).unwrap_or(0);
        (a, b)
    }

    /// The frame that begins at `at` in `symbols`, with `margin` symbols
    /// before and after it. `keep`: learn from it.
    pub fn frame(
        &mut self,
        symbols: &VecDeque<Symbol>,
        at: usize,
        grid: &Grid,
        keep: bool,
    ) -> Frame {
        let ns = self.mode.symbols();
        let (_, y, _) = self.mode.comb();
        let y = y as usize;
        let ts = self.mode.symbol() as f32 / crate::phy::FS;
        let w = self.widest;
        let col = |k: i32| (k + w) as usize;
        let comb: Vec<i32> = grid.comb().collect();
        let nc = comb.len();

        // the references' own estimates; which symbols of the comb have them
        let first = at - Self::margin(self.mode);
        let total = ns + 2 * Self::margin(self.mode);
        let phase = |i: usize| (i + first + ns * 8 - at) % ns;
        let mut raw = vec![None; total * nc];
        for i in 0..total {
            for (c, k) in comb.iter().enumerate() {
                if let Cell::Pilot(p) = grid.at(phase(i), *k) {
                    let h = symbols[first + i].y[col(*k)] / p;
                    raw[i * nc + c] = Some((h, p.norm_sqr()));
                }
            }
        }

        // in time
        let sigma = self.doppler();
        let gauss = |d: f32, s: f32| (-2.0 * (PI * s * sigma * d * ts).powi(2)).exp();
        // paths may move at different speeds: a small part faster
        let wide = (WIDE_TOP / sigma).clamp(1.0, WIDE);
        let rt = |d: f32| (1.0 - WIDE_PART) * gauss(d, 1.0) + WIDE_PART * gauss(d, wide);
        let rot = self.lag.0.arg() / y as f32;
        // (value, error, weight of the reference in the cell itself)
        let mut line = vec![(C32::ZERO, 0f32, 0f32); ns * nc];
        for (c, k) in comb.iter().enumerate() {
            let noise = self.noise[col(*k)] / self.power / 2.0;
            // the symbols with a reference on this carrier: every y-th
            let start = (0..y)
                .find(|i| (*i..total).step_by(y).all(|i| raw[i * nc + c].is_some()))
                .expect("a carrier of the comb");
            for r in 0..y {
                // places relative to the cell
                let s0 = Self::margin(self.mode) + r;
                let mut from = start + (s0 - start) / y * y;
                from -= (BEFORE - 1) * y;
                let place: [f32; NT] = std::array::from_fn(|i| (from + i * y) as f32 - s0 as f32);
                let mut a = [C32::ZERO; NT * NT];
                let mut b = [C32::ZERO; NT];
                for i in 0..NT {
                    for j in 0..NT {
                        a[i * NT + j].re = rt(place[i] - place[j]);
                    }
                    a[i * NT + i].re += noise;
                    b[i].re = rt(place[i]);
                }
                let ask = b;
                solve(&mut a, &mut b, NT);
                let error = 1.0 - ask.iter().zip(&b).map(|(a, b)| a.re * b.re).sum::<f32>();
                let mut s = r;
                while s < ns {
                    let v: C32 = (0..NT)
                        .map(|i| {
                            let at = from + i * y + s - r;
                            let h = raw[at * nc + c].map_or(C32::ZERO, |h| h.0);
                            h * C32::cis(-rot * place[i]) * b[i].re
                        })
                        .sum();
                    let own = (0..NT).find(|i| place[*i] == 0.0).map_or(0.0, |i| b[i].re);
                    line[s * nc + c] = (v, error.max(1e-5), own);
                    s += y;
                }
            }
        }

        // over the carriers: the profile's transform is their correlation
        let n = self.mode.useful() as f32;
        let floor = 0.03 / TAPS as f32;
        let reach = (2 * AROUND as i32 + 2) * self.mode.comb().0;
        let rf: Vec<C32> = (0..=reach)
            .map(|d| {
                self.profile
                    .iter()
                    .zip(&self.delays)
                    .map(|(p, t)| C32::cis(-TAU * d as f32 * t / n) * (0.97 * p + floor))
                    .sum()
            })
            .collect();
        let rf = |d: i32| {
            if d >= 0 {
                rf[d as usize]
            } else {
                rf[(-d) as usize].conj()
            }
        };
        let mut h = vec![(C32::ZERO, 0f32, 0f32); ns * grid.cells[0].len()];
        let width = grid.cells[0].len();
        let around = AROUND.min(nc);
        let mut a = vec![C32::ZERO; around * around];
        let mut b = vec![C32::ZERO; around];
        for (i, k) in (grid.kmin..=grid.kmax).enumerate() {
            let near = comb.partition_point(|c| *c < k);
            let from = near.saturating_sub(around / 2).min(nc - around);
            let ks = &comb[from..from + around];
            // the errors of the first step depend on the place among the
            // references: every y-th symbol alike
            for r in 0..y {
                for (u, ku) in ks.iter().enumerate() {
                    for (v, kv) in ks.iter().enumerate() {
                        a[u * around + v] = rf(ku - kv);
                    }
                    a[u * around + u].re += line[r * nc + from + u].1;
                    // what the weights multiply is H at ks
                    b[u] = rf(k - ku).conj();
                }
                let ask = b.clone();
                solve(&mut a, &mut b, around);
                let error = 1.0
                    - ask
                        .iter()
                        .zip(&b)
                        .map(|(a, b)| (a.conj() * b).re)
                        .sum::<f32>();
                let mut s = r;
                while s < ns {
                    let l = &line[s * nc + from..s * nc + from + around];
                    let v: C32 = l.iter().zip(&b).map(|(l, b)| l.0 * b.conj()).sum();
                    let own = ks
                        .iter()
                        .position(|c| *c == k)
                        .map_or(0.0, |u| b[u].re * l[u].2);
                    h[s * width + i] = (v, error.max(1e-5) * self.power, own);
                    s += y;
                }
            }
        }

        // the noise: what the references are off by, carrier by carrier and
        // symbol by symbol
        let mut by_carrier = vec![(0f32, 0f32); self.noise.len()];
        let mut by_symbol = vec![(0f32, 0f32); ns];
        for s in 0..ns {
            for (i, k) in (grid.kmin..=grid.kmax).enumerate() {
                if let Cell::Pilot(p) = grid.cells[s][i] {
                    let (v, _, own) = h[s * width + i];
                    let e = symbols[at + s].y[col(k)] - v * p;
                    // the noise's part that the estimate has not taken in
                    let (e, part) = (e.norm_sqr(), 1.0 - own.min(0.99));
                    by_carrier[col(k)].0 += e;
                    by_carrier[col(k)].1 += part;
                    by_symbol[s].0 += e / self.noise[col(k)];
                    by_symbol[s].1 += part;
                }
            }
        }
        let (e, m) = by_carrier
            .iter()
            .fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        let mean = e / m;
        let around_k = |k: usize| {
            let (a, b) = (k.saturating_sub(4), (k + 5).min(by_carrier.len()));
            let (e, m) = by_carrier[a..b]
                .iter()
                .fold((mean * 5.0, 5.0), |a, b| (a.0 + b.0, a.1 + b.1));
            e / m
        };
        let mut noise = self.noise.clone();
        let rate = if self.started { 0.25 } else { 0.8 };
        for (k, n) in noise.iter_mut().enumerate() {
            let i = k as i32 - w;
            if i < grid.kmin || i > grid.kmax {
                continue;
            }
            let (e, m) = by_carrier[k];
            let new = (e + around_k(k) * 3.0) / (m + 3.0);
            *n += rate * (new - *n);
        }

        // the channel's power, its correlation in time and its delays
        let (mut power, mut count) = (0f32, 0f32);
        let mut lag = (C32::ZERO, C32::ZERO);
        let mut twos = 0f32;
        for i in 0..total - y {
            for (c, k) in comb.iter().enumerate() {
                let (Some(a), Some(b)) = (raw[i * nc + c], raw[(i + y) * nc + c]) else {
                    continue;
                };
                let n = noise[col(*k)];
                lag.0 += b.0 * a.0.conj();
                if let Some(Some(b)) = raw.get((i + 2 * y) * nc + c) {
                    lag.1 += b.0 * a.0.conj();
                    twos += 1.0;
                }
                power += a.0.norm_sqr() - n / a.1;
                count += 1.0;
            }
        }
        let power = (power / count).max(0.05 * mean);
        let mut profile = [0f32; TAPS];
        let x = self.mode.comb().0;
        for s in (0..ns).step_by(3) {
            for (p, t) in profile.iter_mut().zip(&self.delays) {
                let step = C32::cis(TAU * (x as f32) * t / n);
                let mut r = C32::cis(TAU * comb[0] as f32 * t / n);
                let mut at = comb[0];
                let v: C32 = comb
                    .iter()
                    .enumerate()
                    .map(|(c, k)| {
                        while at < *k {
                            r *= step;
                            at += x;
                        }
                        let win = (PI * (c as f32 + 1.0) / (nc as f32 + 1.0)).sin();
                        line[s * nc + c].0 * r * win * win
                    })
                    .sum();
                *p += v.norm_sqr();
            }
        }
        let mut sorted = profile;
        sorted.sort_by(f32::total_cmp);
        let quiet = sorted[TAPS / 6] * 2.0;
        for p in &mut profile {
            *p = (*p - quiet).max(0.0);
        }
        let sum: f32 = profile.iter().sum();

        // each cell: its value, and how far to trust it
        let snr = power / mean;
        let mean_symbol: f32 = by_symbol.iter().map(|b| b.0 / b.1).sum::<f32>() / ns as f32;
        let cells = (0..ns)
            .map(|s| {
                // a burst of noise in one symbol: the references show it
                let burst = (by_symbol[s].0 / by_symbol[s].1 / mean_symbol).clamp(0.7, 100.0);
                let burst = if burst > 2.0 { burst } else { 1.0 };
                (0..width)
                    .map(|i| {
                        let k = grid.kmin + i as i32;
                        let (v, error, _) = h[s * width + i];
                        let p = v.norm_sqr().max(1e-20);
                        Soft {
                            z: symbols[at + s].y[col(k)] / v,
                            w: p / (noise[col(k)] * burst + error),
                        }
                    })
                    .collect()
            })
            .collect();

        let offset = lag.0.arg() / (TAU * y as f32 * ts);
        if keep {
            self.noise = noise;
            self.power += rate * (power - self.power);
            let r = if self.started { 0.15 } else { 1.0 };
            self.lag.0 += (lag.0 / count - self.lag.0) * r;
            self.lag.1 += (lag.1 / twos - self.lag.1) * r;
            if sum > 0.0 {
                let r = if self.started { 0.2 } else { 1.0 };
                for (o, p) in self.profile.iter_mut().zip(&profile) {
                    *o += r * (p / sum - *o);
                }
            }
            self.started = true;
        }
        let (a, b) = self.edges();
        Frame {
            cells,
            offset,
            delay: (self.delays[a] + self.delays[b]) / 2.0,
            snr,
        }
    }

    /// The correlation's phase after the oscillator moved by `hz`.
    pub fn retuned(&mut self, hz: f32) {
        let (_, y, _) = self.mode.comb();
        let t = (y as usize * self.mode.symbol()) as f32 / crate::phy::FS;
        self.lag.0 *= C32::cis(-TAU * hz * t);
        self.lag.1 *= C32::cis(-2.0 * TAU * hz * t);
    }
}
