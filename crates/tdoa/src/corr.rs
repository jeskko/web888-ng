// SPDX-License-Identifier: GPL-3.0-or-later
//! Cross-correlation of two receivers' signals on the common time grid.
//!
//! The grid is cut into blocks (1 s by default). Each block's complex
//! cross-correlation over the lags the geometry allows is interpolated to
//! fine lags (band-limited, from the integer lags) and its normalised
//! power `|r|^2 / (Ea Eb)` (1 for identical signals) is averaged over the
//! blocks. Adding powers, not complex values, makes the result immune to
//! the receivers' carrier phases, and tolerant of small frequency offsets
//! between them (their local oscillators, Doppler from a moving
//! ionosphere), which would rotate a long coherent sum away.

use crate::recording::{TAPS, kernel};
use num_complex::Complex32 as C32;

/// How the signals are compared.
#[derive(Clone, Debug)]
pub struct CorrParams {
    /// Block length (s). Longer blocks resolve weaker signals; a
    /// frequency offset `df` between the receivers costs the peak a factor
    /// `sinc^2(df * block)` (0.3 Hz over 1 s: 0.74), so GPS-locked
    /// receivers (offsets of hundredths of a hertz) can use long blocks.
    pub block: f64,
    /// Fine lag steps per sample.
    pub up: usize,
    /// Only frequencies in this band (Hz from the centre, lo < hi): leaves
    /// out other signals in the passband.
    pub band: Option<(f64, f64)>,
    /// Frequency ranges left out (Hz from the centre): carriers. A carrier
    /// has no timing in it but most of the power, so it buries what the
    /// modulation would show (DCF77's phase code, an AM station's audio).
    pub notches: Vec<(f64, f64)>,
    /// Whitened cross-spectrum (GCC-PHAT): every frequency counts the same,
    /// which sharpens the peak of a signal whose energy sits in a few
    /// frequencies (a carrier's sidebands) at the cost of noise.
    pub phat: bool,
}

impl Default for CorrParams {
    fn default() -> Self {
        CorrParams {
            block: 1.0,
            up: 16,
            band: None,
            notches: Vec::new(),
            phat: false,
        }
    }
}

/// The correlation of receivers `a` and `b` as a function of lag: how much
/// later the signal arrives at `b` than at `a` (s).
#[derive(Clone, Debug)]
pub struct PairCorr {
    pub a: usize,
    pub b: usize,
    /// Lag of `power[0]` (s) and the step between entries (s).
    pub lag0: f64,
    pub step: f64,
    /// Mean normalised power per lag, 0..1.
    pub power: Vec<f32>,
    /// Blocks averaged (both receivers had the whole block).
    pub blocks: usize,
    /// The highest peak: lag (s) and power.
    pub peak_lag: f64,
    pub peak: f32,
    /// Median power over the lags: what no alignment gives.
    pub floor: f32,
    /// The transmitters or paths seen: the peaks standing out of the
    /// floor, strongest first ([`detect`]).
    pub peaks: Vec<Peak>,
    /// One bump per peak (its own width, height its significance): what
    /// the map adds up, so that a weaker transmitter on the same frequency
    /// counts as much as the strongest one, and a peak's ripples don't.
    pub norm: Vec<f32>,
}

/// A peak of a pair's correlation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Peak {
    /// Lag (s), refined between entries.
    pub lag: f64,
    pub power: f32,
    /// Full width at half power (s).
    pub width: f64,
    /// 0..1: how far it stands out of the floor.
    pub sig: f32,
}

/// A peak counts from `thr` (where noise alone stays: [`threshold`]) and
/// fully from `SIG_SPAN` times that, logarithmically between.
const SIG_SPAN: f32 = 5.0;
/// At most this many peaks per pair.
const MAX_PEAKS: usize = 16;

/// The power noise alone rarely exceeds, given the floor and the blocks
/// averaged: an average of `blocks` noise powers fluctuates by about
/// `floor / sqrt(blocks)`, so 5 of those above it, and never under twice
/// the floor.
pub fn threshold(floor: f32, blocks: usize) -> f32 {
    floor * (1.0 + 5.0 / (blocks.max(1) as f32).sqrt()).max(2.0)
}

fn significance(p: f32, thr: f32) -> f32 {
    if thr <= 0.0 || p <= thr {
        return 0.0;
    }
    ((p / thr).ln() / SIG_SPAN.ln()).clamp(0.0, 1.0)
}

/// The peaks of `power` (entries `step` s apart from `lag0`) above `thr`,
/// strongest first. A local maximum is left out when it lies within the
/// main lobe (one half-power width) of a stronger peak, or isn't three
/// times the sidelobe level a stronger peak has at its distance (a
/// band-limited peak's sidelobes fall as `(w / (pi d))^2`): those are the
/// stronger peak's ripples, not another transmitter.
pub fn detect(power: &[f32], thr: f32, lag0: f64, step: f64) -> Vec<Peak> {
    let n = power.len();
    let mut cand: Vec<usize> = (1..n.saturating_sub(1))
        .filter(|&i| {
            let x = power[i];
            x > thr && x >= power[i - 1] && x > power[i + 1]
        })
        .collect();
    cand.sort_by(|&a, &b| power[b].total_cmp(&power[a]));
    let width = |i: usize| -> f64 {
        let h = power[i] / 2.0;
        let mut l = i as f64;
        let mut k = i;
        while k > 0 && power[k - 1] >= h {
            k -= 1;
        }
        if k > 0 {
            l = k as f64 - (power[k] - h) as f64 / (power[k] - power[k - 1]).max(1e-30) as f64;
        }
        let mut r = i as f64;
        let mut k = i;
        while k + 1 < n && power[k + 1] >= h {
            k += 1;
        }
        if k + 1 < n {
            r = k as f64 + (power[k] - h) as f64 / (power[k] - power[k + 1]).max(1e-30) as f64;
        }
        (r - l).max(2.0)
    };
    let mut out: Vec<(usize, f64, Peak)> = Vec::new();
    for i in cand {
        let w = width(i);
        let ripple = out.iter().any(|&(j, wj, ref pj)| {
            let d = i.abs_diff(j) as f64;
            let side = pj.power as f64 * (wj / (std::f64::consts::PI * d)).powi(2);
            d < wj || (power[i] as f64) < 3.0 * side
        });
        if ripple {
            continue;
        }
        let mut lag = lag0 + i as f64 * step;
        let (y0, y1, y2) = (power[i - 1] as f64, power[i] as f64, power[i + 1] as f64);
        let d = y0 - 2.0 * y1 + y2;
        if d < 0.0 {
            lag += 0.5 * (y0 - y2) / d * step;
        }
        out.push((
            i,
            w,
            Peak {
                lag,
                power: power[i],
                width: w * step,
                sig: significance(power[i], thr),
            },
        ));
        if out.len() >= MAX_PEAKS {
            break;
        }
    }
    out.into_iter().map(|(_, _, p)| p).collect()
}

/// The map's curve: a Gaussian bump of each peak's width and height its
/// significance, the highest where they overlap.
pub fn bumps(peaks: &[Peak], n: usize, lag0: f64, step: f64) -> Vec<f32> {
    let mut v = vec![0.0f32; n];
    for p in peaks {
        let sigma = p.width / 2.3548;
        let reach = (4.0 * sigma / step).ceil() as i64;
        let c = ((p.lag - lag0) / step).round() as i64;
        for i in (c - reach).max(0)..=(c + reach).min(n as i64 - 1) {
            let t = lag0 + i as f64 * step - p.lag;
            let b = p.sig * (-0.5 * (t / sigma).powi(2)).exp() as f32;
            let slot = &mut v[i as usize];
            *slot = slot.max(b);
        }
    }
    v
}

impl PairCorr {
    fn interp(&self, v: &[f32], t: f64) -> f32 {
        let x = (t - self.lag0) / self.step;
        if x.is_nan() || x < 0.0 {
            return 0.0;
        }
        let i = x.floor() as usize;
        if i + 1 >= v.len() {
            return if i + 1 == v.len() && x == i as f64 {
                v[i]
            } else {
                0.0
            };
        }
        let f = (x - i as f64) as f32;
        v[i] * (1.0 - f) + v[i + 1] * f
    }

    /// Power at lag `t` (s), linear between entries; 0 outside.
    pub fn at(&self, t: f64) -> f32 {
        self.interp(&self.power, t)
    }

    /// [`PairCorr::norm`] at lag `t` (s).
    pub fn norm_at(&self, t: f64) -> f32 {
        self.interp(&self.norm, t)
    }

    /// The peak's contrast: 0 when it doesn't stand out of the floor,
    /// towards 1 when it does.
    pub fn quality(&self) -> f32 {
        if self.peak <= 0.0 {
            0.0
        } else {
            ((self.peak - self.floor) / self.peak).clamp(0.0, 1.0)
        }
    }
}

fn fft_len(n: usize) -> usize {
    n.next_power_of_two()
}

/// Correlates two resampled signals (same grid, rate `fs`) over lags
/// within `±max_lag` s. `ok_a`, `ok_b`: where each has data.
#[allow(clippy::too_many_arguments)]
pub fn correlate(
    ab: (usize, usize),
    xa: &[C32],
    ok_a: &[bool],
    xb: &[C32],
    ok_b: &[bool],
    fs: f64,
    max_lag: f64,
    p: &CorrParams,
) -> PairCorr {
    correlate_beyond(ab, xa, ok_a, xb, ok_b, fs, max_lag, None, p)
}

/// [`correlate`], with the floor taken from the lags beyond `±inner` s
/// (the receivers' distance over the speed: where no transmitter on the
/// ground can put a peak) when at least a quarter of the lags searched lie
/// there. A sky-wave peak can be wider than the window the geometry
/// allows (1-2 ms on HF), and the median over the window then sits on
/// the peak itself, which then never stands out of it.
#[allow(clippy::too_many_arguments)]
pub fn correlate_beyond(
    (a, b): (usize, usize),
    xa: &[C32],
    ok_a: &[bool],
    xb: &[C32],
    ok_b: &[bool],
    fs: f64,
    max_lag: f64,
    inner: Option<f64>,
    p: &CorrParams,
) -> PairCorr {
    let n = xa.len().min(xb.len());
    let l = ((p.block * fs).round() as usize).max(64);
    // integer lags computed: the allowed ones plus the interpolator's reach
    let w = (max_lag * fs).ceil() as usize + TAPS + 1;
    let nf = fft_len(l + 2 * w);
    let fwd = web888_fft::plan(nf, false);
    let inv = web888_fft::plan(nf, true);
    let up = p.up.max(1);
    // fine lags (in samples): -(w - TAPS - 1) ..= +(w - TAPS - 1)
    let half = (w - TAPS - 1) * up;
    let nfine = 2 * half + 1;
    let mut acc = vec![0.0f64; nfine];
    // the frequency mask
    let mask: Vec<bool> = (0..nf)
        .map(|k| {
            let f = if k <= nf / 2 {
                k as f64
            } else {
                k as f64 - nf as f64
            } * fs
                / nf as f64;
            p.band.is_none_or(|(lo, hi)| f >= lo && f <= hi)
                && !p.notches.iter().any(|&(lo, hi)| f >= lo && f <= hi)
        })
        .collect();
    let in_band = mask.iter().filter(|&&m| m).count().max(1);

    let mut fa = vec![C32::new(0.0, 0.0); nf];
    let mut fb = vec![C32::new(0.0, 0.0); nf];
    let mut blocks = 0;
    let mut s = w;
    let all = |ok: &[bool], r: std::ops::Range<usize>| ok[r].iter().all(|&v| v);
    while s + l + w <= n {
        if all(ok_a, s..s + l) && all(ok_b, s - w..s + l + w) {
            fa.iter_mut().for_each(|v| *v = C32::new(0.0, 0.0));
            fb.iter_mut().for_each(|v| *v = C32::new(0.0, 0.0));
            fa[..l].copy_from_slice(&xa[s..s + l]);
            fb[..l + 2 * w].copy_from_slice(&xb[s - w..s + l + w]);
            fwd.process(&mut fa);
            fwd.process(&mut fb);
            let (mut ea, mut eb) = (0.0f64, 0.0f64);
            for k in 0..nf {
                if mask[k] {
                    ea += fa[k].norm_sqr() as f64;
                    eb += fb[k].norm_sqr() as f64;
                    let mut r = fa[k].conj() * fb[k];
                    if p.phat {
                        let m = r.norm();
                        r = if m > 0.0 { r / m } else { C32::new(0.0, 0.0) };
                    }
                    fa[k] = r;
                } else {
                    fa[k] = C32::new(0.0, 0.0);
                }
            }
            inv.process(&mut fa);
            // r[m'] at lag m' - w (samples); scale: the inverse is unnormalised
            let norm = if p.phat {
                // a perfect match gives in_band / nf at its peak... times nf
                (in_band as f64).powi(2)
            } else {
                // energies from the spectra (Parseval: sum |X|^2 = nf sum |x|^2);
                // b's window is longer than a's: count only a's length of it
                let ea = ea / nf as f64;
                let eb = eb / nf as f64 * l as f64 / (l + 2 * w) as f64;
                ea * eb * (nf as f64).powi(2)
            };
            if norm > 0.0 {
                for (i, slot) in acc.iter_mut().enumerate() {
                    let tau = (i as f64 - half as f64) / up as f64; // samples
                    let c = tau.floor() as i64;
                    let (mut re, mut im) = (0.0f64, 0.0f64);
                    for m in c - TAPS as i64 + 1..=c + TAPS as i64 {
                        let wt = kernel(tau - m as f64, TAPS);
                        let v = fa[(m + w as i64) as usize];
                        re += wt * v.re as f64;
                        im += wt * v.im as f64;
                    }
                    *slot += (re * re + im * im) / norm;
                }
                blocks += 1;
            }
        }
        s += l;
    }
    let power: Vec<f32> = acc
        .iter()
        .map(|&v| {
            if blocks > 0 {
                (v / blocks as f64) as f32
            } else {
                0.0
            }
        })
        .collect();
    let step = 1.0 / (fs * up as f64);
    let lag0 = -(half as f64) * step;
    // the peak within the allowed lags, refined by a parabola
    let lim = (max_lag / step).floor() as usize;
    let (lo, hi) = (half.saturating_sub(lim), (half + lim).min(nfine - 1));
    let mut j = lo;
    for i in lo..=hi {
        if power[i] > power[j] {
            j = i;
        }
    }
    let mut peak_lag = lag0 + j as f64 * step;
    if j > 0 && j + 1 < nfine {
        let (y0, y1, y2) = (power[j - 1] as f64, power[j] as f64, power[j + 1] as f64);
        let d = y0 - 2.0 * y1 + y2;
        if d < 0.0 {
            peak_lag += 0.5 * (y0 - y2) / d * step;
        }
    }
    let mut sorted: Vec<f32> = power[lo..=hi].to_vec();
    if let Some(g) = inner {
        let gi = (g / step).ceil() as usize;
        let outer: Vec<f32> = (lo..=hi)
            .filter(|&i| i.abs_diff(half) > gi)
            .map(|i| power[i])
            .collect();
        if outer.len() * 4 > hi - lo {
            sorted = outer;
        }
    }
    sorted.sort_by(|x, y| x.total_cmp(y));
    let floor = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    let peaks = detect(
        &power[lo..=hi],
        threshold(floor, blocks),
        lag0 + lo as f64 * step,
        step,
    );
    let norm = bumps(&peaks, nfine, lag0, step);
    PairCorr {
        a,
        b,
        lag0,
        step,
        peak: power[j],
        power,
        blocks,
        peak_lag,
        floor,
        peaks,
        norm,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Deterministic complex noise.
    pub(crate) fn noise(n: usize, seed: u64) -> Vec<C32> {
        let mut s = seed;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f64 / (1u64 << 53) as f64 - 0.5
        };
        (0..n)
            .map(|_| C32::new(next() as f32, next() as f32))
            .collect()
    }

    /// Complex noise band-limited to `|f| < frac * fs / 2` (the receivers'
    /// IQ is filtered well inside Nyquist; full-band noise would test the
    /// interpolators' edge instead).
    pub(crate) fn bandlimited(n: usize, seed: u64, frac: f64) -> Vec<C32> {
        let nf = n.next_power_of_two();
        let mut x = noise(nf, seed);
        web888_fft::plan(nf, false).process(&mut x);
        let keep = (frac * nf as f64 / 2.0) as usize;
        for (k, v) in x.iter_mut().enumerate() {
            let f = if k <= nf / 2 { k } else { nf - k };
            if f >= keep {
                *v = C32::new(0.0, 0.0);
            }
        }
        web888_fft::plan(nf, true).process(&mut x);
        let s = 1.0 / (nf as f32 * frac.sqrt() as f32);
        x.truncate(n);
        x.iter_mut().for_each(|v| *v *= s);
        x
    }

    /// Delays a band-limited signal by `d` samples (fractional) by the
    /// same interpolator; edges zero.
    fn delayed(x: &[C32], d: f64) -> Vec<C32> {
        (0..x.len())
            .map(|i| {
                let p = i as f64 - d;
                let c = p.floor() as i64;
                let mut v = C32::new(0.0, 0.0);
                for m in c - TAPS as i64 + 1..=c + TAPS as i64 {
                    if m >= 0 && (m as usize) < x.len() {
                        v += x[m as usize] * kernel(p - m as f64, TAPS) as f32;
                    }
                }
                v
            })
            .collect()
    }

    #[test]
    fn finds_a_fractional_delay() {
        let fs = 12_000.0;
        let n = 12_000 * 6;
        // noise low-passed a little so it is band-limited
        let x = bandlimited(n, 7, 0.75);
        let d = 13.37; // samples: 1114.2 µs
        let mut y = delayed(&x, d);
        // plus independent noise at 0 dB
        for (v, e) in y.iter_mut().zip(noise(n, 99)) {
            *v += e * 0.6;
        }
        let ok = vec![true; n];
        let c = correlate((0, 1), &x, &ok, &y, &ok, fs, 3e-3, &CorrParams::default());
        let want = d / fs;
        assert!(c.blocks >= 4, "{} blocks", c.blocks);
        assert!(
            (c.peak_lag - want).abs() < 0.5e-6,
            "lag {} µs, want {} µs",
            c.peak_lag * 1e6,
            want * 1e6
        );
        assert!(
            c.peak > 0.3 && c.quality() > 0.9,
            "peak {} floor {}",
            c.peak,
            c.floor
        );
        // the sign: b later is positive; swapped, negative
        let c2 = correlate((1, 0), &y, &ok, &x, &ok, fs, 3e-3, &CorrParams::default());
        assert!((c2.peak_lag + want).abs() < 0.5e-6);
    }

    #[test]
    fn tolerates_a_frequency_offset() {
        // b's oscillator 0.3 Hz off: a coherent 6 s sum would cancel
        let fs = 12_000.0;
        let n = 12_000 * 6;
        let x = bandlimited(n, 3, 0.75);
        let mut y = delayed(&x, -5.25);
        for (i, v) in y.iter_mut().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * 0.3 * i as f64 / fs;
            *v *= C32::new(ph.cos() as f32, ph.sin() as f32);
        }
        let ok = vec![true; n];
        let c = correlate((0, 1), &x, &ok, &y, &ok, fs, 2e-3, &CorrParams::default());
        assert!(
            (c.peak_lag + 5.25 / fs).abs() < 0.5e-6,
            "{}",
            c.peak_lag * 1e6
        );
        // sinc^2(0.3) = 0.737 of a perfect match
        assert!((c.peak - 0.737).abs() < 0.03, "{}", c.peak);
    }

    #[test]
    fn band_and_phat() {
        let fs = 12_000.0;
        let n = 12_000 * 4;
        let x = bandlimited(n, 5, 0.75);
        let y = delayed(&x, 2.5);
        let ok = vec![true; n];
        for p in [
            CorrParams {
                band: Some((-1000.0, 2000.0)),
                ..Default::default()
            },
            // whitened within the signal's band (outside it, noise alone
            // would count as much as the signal)
            CorrParams {
                phat: true,
                band: Some((-4400.0, 4400.0)),
                ..Default::default()
            },
        ] {
            let c = correlate((0, 1), &x, &ok, &y, &ok, fs, 1e-3, &p);
            assert!(
                (c.peak_lag - 2.5 / fs).abs() < 0.5e-6,
                "{p:?}: {}",
                c.peak_lag * 1e6
            );
            assert!(c.peak > 0.9 && c.peak < 1.05, "{p:?}: {}", c.peak);
        }
    }

    #[test]
    fn gaps_skip_blocks() {
        let fs = 12_000.0;
        let n = 12_000 * 5;
        let x = bandlimited(n, 11, 0.75);
        let y = delayed(&x, 1.0);
        let ok = vec![true; n];
        let mut okb = ok.clone();
        okb[30_000..31_000].iter_mut().for_each(|v| *v = false);
        let full = correlate((0, 1), &x, &ok, &y, &ok, fs, 1e-3, &CorrParams::default());
        let gap = correlate((0, 1), &x, &ok, &y, &okb, fs, 1e-3, &CorrParams::default());
        assert_eq!(gap.blocks + 1, full.blocks);
    }

    /// A peak wider than the window the geometry allows (a narrow signal,
    /// a sky-wave path): the median of the window sits on the peak and it
    /// never counts; the floor from the lags beyond the window finds it.
    #[test]
    fn floor_beyond_a_wide_peak() {
        let fs = 12_000.0;
        let n = 12_000 * 10;
        // 300 Hz of noise: a peak about 3 ms wide
        let x = bandlimited(n, 5, 0.05);
        let y = delayed(&x, 2.0);
        let ok = vec![true; n];
        let p = CorrParams::default();
        let (inner, margin) = (0.5e-3, 4e-3);
        let plain = correlate((0, 1), &x, &ok, &y, &ok, fs, inner + margin, &p);
        let beyond = correlate_beyond(
            (0, 1),
            &x,
            &ok,
            &y,
            &ok,
            fs,
            inner + margin,
            Some(inner),
            &p,
        );
        assert!(
            beyond.floor < plain.floor,
            "{} vs {}",
            beyond.floor,
            plain.floor
        );
        assert!(!beyond.peaks.is_empty());
        assert!(
            (beyond.peaks[0].lag - 2.0 / fs).abs() < 40e-6,
            "{}",
            beyond.peaks[0].lag
        );
        // too little beyond the window: the whole window's median as before
        let small = correlate_beyond(
            (0, 1),
            &x,
            &ok,
            &y,
            &ok,
            fs,
            inner + 0.05e-3,
            Some(inner),
            &p,
        );
        let small_plain = correlate((0, 1), &x, &ok, &y, &ok, fs, inner + 0.05e-3, &p);
        assert_eq!(small.floor, small_plain.floor);
    }
}
