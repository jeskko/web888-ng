// SPDX-License-Identifier: GPL-3.0-or-later
//! Real-input FFT of even length N through a complex FFT of length N/2,
//! and its inverse: half the work of a complex FFT of the zero-imaginary
//! signal.

use crate::FftScratch;
use num_complex::Complex32 as C32;
use rustfft::Fft;
use std::cell::RefCell;
use std::sync::Arc;

pub struct RealFft {
    n: usize,
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
    /// exp(-j 2 pi k / N), k < N/2.
    tw: Vec<C32>,
    scratch: FftScratch,
    z: RefCell<Vec<C32>>,
}

impl RealFft {
    pub fn new(n: usize) -> Self {
        assert!(n.is_multiple_of(2));
        let tw = (0..n / 2)
            .map(|k| {
                let a = -2.0 * std::f64::consts::PI * k as f64 / n as f64;
                C32::new(a.cos() as f32, a.sin() as f32)
            })
            .collect();
        RealFft {
            n,
            fwd: web888_fft::plan(n / 2, false),
            inv: web888_fft::plan(n / 2, true),
            tw,
            scratch: FftScratch::default(),
            z: RefCell::default(),
        }
    }

    /// Bins 0..=N/2 of the (unnormalised) DFT of `x`, zero-padded to N.
    pub fn forward(&self, x: &[f32]) -> Vec<C32> {
        let mut out = vec![];
        self.forward_into(x, self.n / 2 + 1, &mut out);
        out
    }

    /// The first `bins` of them (> 0), into `out`.
    pub fn forward_into(&self, x: &[f32], bins: usize, out: &mut Vec<C32>) {
        let h = self.n / 2;
        assert!((1..=h + 1).contains(&bins) && x.len() <= self.n);
        let mut z = self.z.borrow_mut();
        z.clear();
        let (pairs, last) = x.as_chunks::<2>();
        z.extend(pairs.iter().map(|&[a, b]| C32::new(a, b)));
        z.extend(last.iter().map(|&a| C32::new(a, 0.0)));
        z.resize(h, C32::default());
        self.scratch.run(&*self.fwd, &mut z);
        out.clear();
        // bin 0: z[0] with itself
        out.push(C32::new(z[0].re + z[0].im, 0.0));
        out.extend(
            z[1..]
                .iter()
                .zip(z[1..].iter().rev())
                .zip(&self.tw[1..])
                .take(bins - 1)
                .map(|((&a, b), tw)| {
                    // ((a + b*) - i tw (a - b*)) / 2
                    let s = C32::new(a.re + b.re, a.im - b.im);
                    let d = C32::new(a.im + b.im, b.re - a.re);
                    (s + d * tw) * 0.5
                }),
        );
        if bins == h + 1 {
            // Nyquist: the even part minus the odd part at bin 0.
            out.push(C32::new(z[0].re - z[0].im, 0.0));
        }
    }

    /// The real signal (length N, scaled by N like an unnormalised
    /// inverse) whose bins 0..=N/2 are `spectrum` (missing ones are 0).
    pub fn inverse(&self, spectrum: &[C32]) -> Vec<f32> {
        let h = self.n / 2;
        let at = |k: usize| spectrum.get(k).copied().unwrap_or_default();
        let mut z: Vec<C32> = (0..h)
            .map(|k| {
                let a = at(k);
                let b = at(h - k).conj();
                let even = a + b;
                let odd = (a - b) * self.tw[k].conj();
                even + odd * C32::new(0.0, 1.0)
            })
            .collect();
        self.scratch.run(&*self.inv, &mut z);
        let mut x = Vec::with_capacity(self.n);
        for v in z {
            x.push(v.re);
            x.push(v.im);
        }
        x
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustfft::FftPlanner;

    #[test]
    fn matches_complex_fft() {
        let n = 1200;
        let x: Vec<f32> = (0..1000)
            .map(|i| ((i * 7919) % 1013) as f32 / 1013.0 - 0.5)
            .collect();
        let r = RealFft::new(n);
        let got = r.forward(&x);
        let mut full: Vec<C32> = (0..n)
            .map(|i| C32::new(x.get(i).copied().unwrap_or(0.0), 0.0))
            .collect();
        FftPlanner::new().plan_fft_forward(n).process(&mut full);
        for k in 0..=n / 2 {
            assert!(
                (got[k] - full[k]).norm() < 1e-3,
                "bin {k}: {} vs {}",
                got[k],
                full[k]
            );
        }
        let mut some = vec![];
        r.forward_into(&x, 100, &mut some);
        assert_eq!(some, got[..100]);
        let back = r.inverse(&got);
        for (i, b) in back.iter().enumerate() {
            let want = x.get(i).copied().unwrap_or(0.0);
            assert!((b / n as f32 - want).abs() < 1e-4, "sample {i}");
        }
    }
}
