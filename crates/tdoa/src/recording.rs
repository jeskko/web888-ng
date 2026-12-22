// SPDX-License-Identifier: GPL-3.0-or-later
//! One receiver's timed IQ and its resampling onto a common time grid.

use crate::geo::Point;
use num_complex::Complex32 as C32;

/// A run of samples evenly spaced in time: the receiver's stream between
/// two gaps (a SigMF capture).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment {
    /// Index of the segment's first sample in [`Recording::iq`].
    pub start: usize,
    /// When that sample arrived at the antenna (UTC, s since 1970).
    pub t0: f64,
    /// True samples per second: the nominal rate corrected by the ADC
    /// clock's error (a web888 unit's `adc_ppm`: `fs * (1 + ppm * 1e-6)`),
    /// or a rate fitted to GPS stamps (a KiwiSDR's).
    pub rate: f64,
}

/// One receiver's recording.
#[derive(Clone, Debug)]
pub struct Recording {
    pub name: String,
    pub at: Point,
    /// Complex baseband at the common centre frequency.
    pub iq: Vec<C32>,
    /// Ascending by `start`; the first starts at 0. A segment ends where
    /// the next one starts (the last one at the end of `iq`).
    pub segments: Vec<Segment>,
    /// The receiver's own constant delay (s): subtracted from its stamps.
    /// 0 between identical receivers (it cancels); fitted for a receiver
    /// of another kind (a KiwiSDR's stamps run late by a constant).
    pub delay: f64,
}

/// Half the windowed-sinc interpolator's length (taps each side).
pub(crate) const TAPS: usize = 16;

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let p = std::f64::consts::PI * x;
        p.sin() / p
    }
}

/// Steps of a sample's fraction in the interpolator's table.
const STEPS: usize = 1024;

/// [`kernel`]'s `2 * TAPS` weights at each of `STEPS + 1` fractions: worked
/// out once, not a sine and two cosines per tap and sample. Between two
/// rows linear: within 2e-6 of the kernel (-114 dB).
fn table() -> &'static [[f64; 2 * TAPS]] {
    static T: std::sync::OnceLock<Vec<[f64; 2 * TAPS]>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        (0..=STEPS)
            .map(|k| {
                let frac = k as f64 / STEPS as f64;
                std::array::from_fn(|j| kernel(frac - (j as f64 + 1.0 - TAPS as f64), TAPS))
            })
            .collect()
    })
}

/// Blackman-windowed sinc weight at offset `x` (samples) for a kernel of
/// `half` taps each side; 0 outside.
pub(crate) fn kernel(x: f64, half: usize) -> f64 {
    let h = half as f64;
    if x.abs() >= h {
        return 0.0;
    }
    let u = (x + h) / (2.0 * h); // 0..1 across the window
    let w = 0.42 - 0.5 * (2.0 * std::f64::consts::PI * u).cos()
        + 0.08 * (4.0 * std::f64::consts::PI * u).cos();
    sinc(x) * w
}

impl Recording {
    fn seg_end(&self, k: usize) -> usize {
        self.segments.get(k + 1).map_or(self.iq.len(), |s| s.start)
    }

    /// The time span covered (first and last sample's true time).
    pub fn span(&self) -> Option<(f64, f64)> {
        let first = self.segments.first()?;
        let k = self.segments.len() - 1;
        let last = self.segments[k];
        let n = self.seg_end(k).checked_sub(last.start + 1)?;
        Some((
            first.t0 - self.delay,
            last.t0 + n as f64 / last.rate - self.delay,
        ))
    }

    /// The signal at the common grid's times `t0 + k / fs` for k < n,
    /// band-limited interpolation between this receiver's own samples.
    /// Grid points outside every segment, or too near a segment's edge for
    /// the interpolator, are 0 and false in the returned mask.
    pub fn resample(&self, t0: f64, fs: f64, n: usize) -> (Vec<C32>, Vec<bool>) {
        let mut out = vec![C32::new(0.0, 0.0); n];
        let mut ok = vec![false; n];
        let table = table();
        for (k, seg) in self.segments.iter().enumerate() {
            let (a, b) = (seg.start, self.seg_end(k));
            if b < a + 2 * TAPS + 2 {
                continue;
            }
            let ts = seg.t0 - self.delay;
            // the grid points whose source position lies inside [a+TAPS, b-TAPS)
            let pos = |i: usize| a as f64 + (t0 + i as f64 / fs - ts) * seg.rate;
            let lo_t = ts + TAPS as f64 / seg.rate;
            let hi_t = ts + (b - a - TAPS - 1) as f64 / seg.rate;
            let i0 = ((lo_t - t0) * fs).ceil().max(0.0) as usize;
            let i1 = (((hi_t - t0) * fs).floor() as i64 + 1).clamp(0, n as i64) as usize;
            for i in i0..i1 {
                let p = pos(i);
                let c = p.floor();
                let frac = p - c;
                let c = c as usize;
                let (mut re, mut im) = (0.0f64, 0.0f64);
                let x = frac * STEPS as f64;
                let k = (x as usize).min(STEPS - 1);
                let (a, b, x) = (&table[k], &table[k + 1], x - k as f64);
                let src = &self.iq[c + 1 - TAPS..=c + TAPS];
                for ((v, a), b) in src.iter().zip(a).zip(b) {
                    let w = a + x * (b - a);
                    re += w * v.re as f64;
                    im += w * v.im as f64;
                }
                out[i] = C32::new(re as f32, im as f32);
                ok[i] = true;
            }
        }
        (out, ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_the_kernel() {
        let t = table();
        let mut worst: f64 = 0.0;
        for n in 0..5000 {
            let frac = (n as f64 * 0.618_034).fract();
            let x = frac * STEPS as f64;
            let k = x as usize;
            for j in 0..2 * TAPS {
                let w = t[k][j] + (x - k as f64) * (t[k + 1][j] - t[k][j]);
                let want = kernel(frac - (j as f64 + 1.0 - TAPS as f64), TAPS);
                worst = worst.max((w - want).abs());
            }
        }
        assert!(worst < 2e-6, "{worst}");
    }

    fn tone(f: f64, fs: f64, n: usize, t0: f64) -> Vec<C32> {
        (0..n)
            .map(|i| {
                let ph = 2.0 * std::f64::consts::PI * f * (t0 + i as f64 / fs);
                C32::new(ph.cos() as f32, ph.sin() as f32)
            })
            .collect()
    }

    #[test]
    fn resample_tone_across_rates_and_offsets() {
        // a 1.7 kHz tone sampled at 11999.3 S/s from t = 100.000_037 s,
        // read at 12000 S/s from t = 100.01: should be the same tone
        let (fs_in, f) = (11_999.3, 1_700.0);
        let t_in = 100.000_037;
        let rec = Recording {
            name: "a".into(),
            at: Point::new(0.0, 0.0),
            iq: tone(f, fs_in, 24_000, t_in),
            segments: vec![Segment {
                start: 0,
                t0: t_in,
                rate: fs_in,
            }],
            delay: 0.0,
        };
        let (y, ok) = rec.resample(100.01, 12_000.0, 20_000);
        let want = tone(f, 12_000.0, 20_000, 100.01);
        let mut worst = 0.0f32;
        for i in 0..20_000 {
            assert!(ok[i], "sample {i} missing");
            worst = worst.max((y[i] - want[i]).norm());
        }
        assert!(worst < 2e-3, "worst error {worst}");
    }

    #[test]
    fn gaps_and_delay() {
        let fs = 12_000.0;
        let mut iq = tone(500.0, fs, 6_000, 10.0);
        iq.extend(tone(500.0, fs, 6_000, 11.0));
        let rec = Recording {
            name: "a".into(),
            at: Point::new(0.0, 0.0),
            iq,
            segments: vec![
                Segment {
                    start: 0,
                    t0: 10.0,
                    rate: fs,
                },
                // a 0.5 s gap
                Segment {
                    start: 6_000,
                    t0: 11.0,
                    rate: fs,
                },
            ],
            delay: 0.25,
        };
        let (_, ok) = rec.resample(9.75, fs, 24_000);
        // true time = stamp - 0.25: first segment 9.75..10.25, gap, 10.75..
        assert!(!ok[0] && ok[100] && ok[5_000]);
        assert!(!ok[6_100] && !ok[8_000]);
        assert!(ok[12_100] && !ok[18_000]);
        assert_eq!(rec.span(), Some((9.75, 11.0 + 5_999.0 / fs - 0.25)));
    }
}
