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
        z.extend_from_slice(pairs(x));
        if !x.len().is_multiple_of(2) {
            z.push(C32::new(x[x.len() - 1], 0.0));
        }
        z.resize(h, C32::default());
        self.scratch.run(&*self.fwd, &mut z);
        out.clear();
        // bin 0: z[0] with itself
        out.push(C32::new(z[0].re + z[0].im, 0.0));
        // (fours of the bins from 1 on, and the rest below)
        #[cfg(target_arch = "arm")]
        let done = {
            let fours = (bins - 1).min(h - 1) / 4;
            out.resize(1 + 4 * fours, C32::default());
            if fours > 0 {
                // SAFETY: k = 1..=4 fours < h is read of z, h - k (>= 1) of
                // it too, k of the h twiddles, and written of out
                unsafe {
                    neon::untangle(
                        z.as_ptr().add(1),
                        z.as_ptr().add(h - 4),
                        self.tw.as_ptr().add(1),
                        out.as_mut_ptr().add(1),
                        fours,
                    );
                }
            }
            4 * fours
        };
        #[cfg(not(target_arch = "arm"))]
        let done = 0;
        out.extend(
            z[1..]
                .iter()
                .zip(z[1..].iter().rev())
                .zip(&self.tw[1..])
                .take(bins - 1)
                .skip(done)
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

/// Real samples two by two as complex ones (without the last of an odd
/// number).
pub(crate) fn pairs(x: &[f32]) -> &[C32] {
    // SAFETY: a C32 is two f32 (repr(C)), aligned as one
    unsafe { std::slice::from_raw_parts(x.as_ptr().cast(), x.len() / 2) }
}

#[cfg(target_arch = "arm")]
mod neon {
    use num_complex::Complex32 as C32;
    use std::arch::asm;

    /// `o[k] = ((a + b*) - i w (a - b*)) / 2` with a = z[k], b = z[n - k],
    /// w = tw[k], for 4 c values of k, four at a time.
    ///
    /// # Safety
    /// z, tw and o point at the first k's elements, 4 c of each; `last` at
    /// z[n - k - 3], and the 4 c elements down from z[n - k] can be read;
    /// c > 0.
    pub unsafe fn untangle(z: *const C32, last: *const C32, tw: *const C32, o: *mut C32, c: usize) {
        unsafe {
            asm!(
                ".fpu neon",
                "2:",
                "pld [{z}, #128]",
                "pld [{b}, #-128]",
                "pld [{w}, #128]",
                "vld2.32 {{d0-d3}}, [{z}]!",
                "vld2.32 {{d4-d7}}, [{b}], {back}",
                "vrev64.32 q2, q2",
                "vrev64.32 q3, q3",
                "vswp d4, d5",
                "vswp d6, d7",
                "vadd.f32 q4, q0, q2",
                "vsub.f32 q5, q1, q3",
                "vadd.f32 q6, q1, q3",
                "vsub.f32 q7, q2, q0",
                "vld2.32 {{d0-d3}}, [{w}]!",
                "vmov.f32 q3, #0.5",
                "vmul.f32 q2, q6, q0",
                "vmls.f32 q2, q7, q1",
                "vadd.f32 q4, q4, q2",
                "vmul.f32 q2, q6, q1",
                "vmla.f32 q2, q7, q0",
                "vadd.f32 q5, q5, q2",
                "vmul.f32 q4, q4, q3",
                "vmul.f32 q5, q5, q3",
                "vst2.32 {{d8-d11}}, [{o}]!",
                "subs {c}, {c}, #1",
                "bne 2b",
                back = in(reg) -32,
                z = inout(reg) z => _,
                b = inout(reg) last => _,
                w = inout(reg) tw => _,
                o = inout(reg) o => _,
                c = inout(reg) c => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d12") _, out("d13") _, out("d14") _, out("d15") _,
            );
        }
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
