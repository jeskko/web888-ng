// SPDX-License-Identifier: GPL-3.0-or-later
//! Kaiser-window FIR design.

use std::f64::consts::PI;

/// Zeroth-order modified Bessel function of the first kind.
pub fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let q = x * x / 4.0;
    for k in 1..200 {
        term *= q / (k * k) as f64;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// Kaiser beta for a stopband attenuation in dB.
pub fn kaiser_beta(atten_db: f64) -> f64 {
    if atten_db > 50.0 {
        0.1102 * (atten_db - 8.7)
    } else if atten_db >= 21.0 {
        0.5842 * (atten_db - 21.0).powf(0.4) + 0.07886 * (atten_db - 21.0)
    } else {
        0.0
    }
}

/// Number of taps for attenuation `atten_db` and transition width `tw`
/// (cycles/sample), rounded up to odd.
pub fn kaiser_len(atten_db: f64, tw: f64) -> usize {
    let n = ((atten_db - 7.95) / (14.36 * tw)).ceil() as usize + 1;
    n | 1
}

/// Kaiser window of length `n`.
pub fn kaiser_window(n: usize, beta: f64) -> Vec<f64> {
    let m = (n - 1) as f64;
    let d = bessel_i0(beta);
    (0..n)
        .map(|i| {
            let r = 2.0 * i as f64 / m - 1.0;
            bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / d
        })
        .collect()
}

/// Real lowpass, cutoff `fc` (cycles/sample, -6 dB point), unity DC gain.
pub fn lowpass(n: usize, fc: f64, atten_db: f64) -> Vec<f64> {
    let w = kaiser_window(n, kaiser_beta(atten_db));
    let m = (n - 1) as f64 / 2.0;
    let mut h: Vec<f64> = (0..n)
        .map(|i| {
            let t = i as f64 - m;
            let s = if t == 0.0 {
                2.0 * fc
            } else {
                (2.0 * PI * fc * t).sin() / (PI * t)
            };
            s * w[i]
        })
        .collect();
    let g: f64 = h.iter().sum();
    h.iter_mut().for_each(|x| *x /= g);
    h
}

/// `Σ w[k] taps[k]`: complex samples by real taps (the same length), the
/// inner loop of a decimating filter. On 32-bit ARM, lengths that are a
/// multiple of 8 run NEON code (eight taps a step in four sums: about a
/// quarter of the scalar VFP code's time on the unit's Cortex-A9; the
/// armv7 target leaves NEON off for the compiler, as in `web888-fft`).
/// Other lengths and targets: four scalar sums.
pub fn dot_real(w: &[crate::C32], taps: &[f32]) -> crate::C32 {
    assert_eq!(w.len(), taps.len());
    #[cfg(target_arch = "arm")]
    if !w.is_empty() && w.len().is_multiple_of(8) {
        // SAFETY: both slices hold w.len() elements, a multiple of 8.
        return unsafe { neon::dot_real(w.as_ptr(), taps.as_ptr(), w.len()) };
    }
    let mut a = [0f32; 8];
    let (wc, wr) = w.as_chunks::<4>();
    let (tc, tr) = taps.as_chunks::<4>();
    for (h, t) in wc.iter().zip(tc) {
        a[0] += h[0].re * t[0];
        a[1] += h[0].im * t[0];
        a[2] += h[1].re * t[1];
        a[3] += h[1].im * t[1];
        a[4] += h[2].re * t[2];
        a[5] += h[2].im * t[2];
        a[6] += h[3].re * t[3];
        a[7] += h[3].im * t[3];
    }
    for (h, t) in wr.iter().zip(tr) {
        a[0] += h.re * t;
        a[1] += h.im * t;
    }
    crate::C32::new((a[0] + a[2]) + (a[4] + a[6]), (a[1] + a[3]) + (a[5] + a[7]))
}

/// A real filter for runs of real samples, sixteen outputs or a multiple.
///
/// On 32-bit ARM it is NEON code that keeps the taps in registers (eight
/// samples' worth, in as many passes over the outputs as there are): the
/// A9 spends its time on loads otherwise, and a [`dot_real`] takes more
/// than twice as long for its two outputs.
pub struct RealFir {
    taps: Vec<f32>,
    /// Per pass and sample i of its 8: that sample's weights in four
    /// outputs in a row (the second four samples are for the outputs one
    /// group on). One more pass, empty: the NEON code reads ahead.
    passes: Vec<[[f32; 4]; 8]>,
}

impl RealFir {
    pub fn new(taps: &[f32]) -> Self {
        assert!(!taps.is_empty());
        let n = (taps.len() + 3).div_ceil(8);
        // the last tap at the end: weights of the samples 0.. of output 0
        let pad = 8 * n - 3 - taps.len();
        let passes = (0..n + 1)
            .map(|p| {
                std::array::from_fn(|i| {
                    std::array::from_fn(|out| {
                        let t = (8 * p + i).checked_sub(out + pad).filter(|_| p < n);
                        t.and_then(|t| taps.get(t)).copied().unwrap_or(0.0)
                    })
                })
            })
            .collect();
        RealFir {
            taps: taps.to_vec(),
            passes,
        }
    }

    /// Samples in front of an output's own that [`RealFir::run`] reads.
    pub fn before(&self) -> usize {
        8 * self.passes.len() - 12
    }

    /// `out[k]` = the last taps.len() samples up to `x[before + k]`, the
    /// oldest by `taps[0]`, for `out.len()` outputs, a multiple of 16; `x`
    /// holds `before()` more, and 4 at the end that don't matter.
    pub fn run(&self, x: &[f32], out: &mut [f32]) {
        assert!(x.len() == out.len() + self.before() + 4 && out.len().is_multiple_of(16));
        #[cfg(target_arch = "arm")]
        // SAFETY: x holds out.len() + 8 passes samples (without the empty
        // one), the weights that one more
        unsafe {
            if !out.is_empty() {
                neon::fir(
                    x.as_ptr(),
                    self.passes.as_ptr().cast(),
                    self.passes.len() - 1,
                    out.as_mut_ptr(),
                    out.len() / 16,
                );
            }
        }
        #[cfg(not(target_arch = "arm"))]
        {
            let first = self.before() + 1 - self.taps.len();
            // (as many as outputs, and those the 4 at the end would give)
            for (o, w) in out.iter_mut().zip(x[first..].windows(self.taps.len())) {
                let mut a = [0f32; 4];
                let ((wc, wr), (tc, tr)) = (w.as_chunks::<4>(), self.taps.as_chunks::<4>());
                for (w, t) in wc.iter().zip(tc) {
                    for i in 0..4 {
                        a[i] += w[i] * t[i];
                    }
                }
                let rest: f32 = wr.iter().zip(tr).map(|(w, t)| w * t).sum();
                *o = (a[0] + a[1]) + (a[2] + a[3]) + rest;
            }
        }
    }

    pub fn taps(&self) -> &[f32] {
        &self.taps
    }
}

#[cfg(target_arch = "arm")]
mod neon {
    use std::arch::asm;

    /// `RealFir::run`: `n` times 16 outputs of `passes` times 32 weights.
    /// Sums in q4-q7, weights in q8-q15 (the next pass's loaded early), and
    /// in q0-q3 the four groups of four samples in use; the next pass is two
    /// groups on, so passes come in pairs.
    ///
    /// # Safety
    /// `x` holds 8 passes + 16 n floats less 4 (and 4 more can be read),
    /// `w` 32 passes + 16, `o` 16 n; passes and n > 0.
    pub unsafe fn fir(x: *const f32, w: *const f32, passes: usize, o: *mut f32, n: usize) {
        unsafe {
            asm!(
                ".fpu neon",
                "vpush {{d16-d31}}",
                "3:",
                "mov {p}, {x}",
                "mov {t}, {w}",
                "mov {k}, {passes}",
                "vld1.32 {{d0-d3}}, [{p}]!",
                "vld1.32 {{d16-d19}}, [{t}]!",
                "vld1.32 {{d4-d7}}, [{p}]!",
                "vld1.32 {{d20-d23}}, [{t}]!",
                "vmov.i32 q4, #0",
                "vmov.i32 q5, #0",
                "vmov.i32 q6, #0",
                "vmov.i32 q7, #0",
                "2:",
                "vmla.f32 q4, q8, d0[0]",
                "vmla.f32 q5, q8, d2[0]",
                "vmla.f32 q6, q8, d4[0]",
                "vmla.f32 q7, q8, d6[0]",
                "vld1.32 {{d24-d27}}, [{t}]!",
                "vmla.f32 q4, q9, d0[1]",
                "vmla.f32 q5, q9, d2[1]",
                "vmla.f32 q6, q9, d4[1]",
                "vmla.f32 q7, q9, d6[1]",
                "vld1.32 {{d28-d31}}, [{t}]!",
                "vmla.f32 q4, q10, d1[0]",
                "vmla.f32 q5, q10, d3[0]",
                "vmla.f32 q6, q10, d5[0]",
                "vmla.f32 q7, q10, d7[0]",
                "vmla.f32 q4, q11, d1[1]",
                "vmla.f32 q5, q11, d3[1]",
                "vmla.f32 q6, q11, d5[1]",
                "vmla.f32 q7, q11, d7[1]",
                "vld1.32 {{d0-d1}}, [{p}]!",
                "vmla.f32 q4, q12, d2[0]",
                "vmla.f32 q5, q12, d4[0]",
                "vmla.f32 q6, q12, d6[0]",
                "vmla.f32 q7, q12, d0[0]",
                "vld1.32 {{d16-d19}}, [{t}]!",
                "vmla.f32 q4, q13, d2[1]",
                "vmla.f32 q5, q13, d4[1]",
                "vmla.f32 q6, q13, d6[1]",
                "vmla.f32 q7, q13, d0[1]",
                "vld1.32 {{d20-d23}}, [{t}]!",
                "vmla.f32 q4, q14, d3[0]",
                "vmla.f32 q5, q14, d5[0]",
                "vmla.f32 q6, q14, d7[0]",
                "vmla.f32 q7, q14, d1[0]",
                "vmla.f32 q4, q15, d3[1]",
                "vmla.f32 q5, q15, d5[1]",
                "vmla.f32 q6, q15, d7[1]",
                "vmla.f32 q7, q15, d1[1]",
                "vld1.32 {{d2-d3}}, [{p}]!",
                "subs {k}, {k}, #1",
                "beq 4f",
                "vmla.f32 q4, q8, d4[0]",
                "vmla.f32 q5, q8, d6[0]",
                "vmla.f32 q6, q8, d0[0]",
                "vmla.f32 q7, q8, d2[0]",
                "vld1.32 {{d24-d27}}, [{t}]!",
                "vmla.f32 q4, q9, d4[1]",
                "vmla.f32 q5, q9, d6[1]",
                "vmla.f32 q6, q9, d0[1]",
                "vmla.f32 q7, q9, d2[1]",
                "vld1.32 {{d28-d31}}, [{t}]!",
                "vmla.f32 q4, q10, d5[0]",
                "vmla.f32 q5, q10, d7[0]",
                "vmla.f32 q6, q10, d1[0]",
                "vmla.f32 q7, q10, d3[0]",
                "vmla.f32 q4, q11, d5[1]",
                "vmla.f32 q5, q11, d7[1]",
                "vmla.f32 q6, q11, d1[1]",
                "vmla.f32 q7, q11, d3[1]",
                "vld1.32 {{d4-d5}}, [{p}]!",
                "vmla.f32 q4, q12, d6[0]",
                "vmla.f32 q5, q12, d0[0]",
                "vmla.f32 q6, q12, d2[0]",
                "vmla.f32 q7, q12, d4[0]",
                "vld1.32 {{d16-d19}}, [{t}]!",
                "vmla.f32 q4, q13, d6[1]",
                "vmla.f32 q5, q13, d0[1]",
                "vmla.f32 q6, q13, d2[1]",
                "vmla.f32 q7, q13, d4[1]",
                "vld1.32 {{d20-d23}}, [{t}]!",
                "vmla.f32 q4, q14, d7[0]",
                "vmla.f32 q5, q14, d1[0]",
                "vmla.f32 q6, q14, d3[0]",
                "vmla.f32 q7, q14, d5[0]",
                "vmla.f32 q4, q15, d7[1]",
                "vmla.f32 q5, q15, d1[1]",
                "vmla.f32 q6, q15, d3[1]",
                "vmla.f32 q7, q15, d5[1]",
                "vld1.32 {{d6-d7}}, [{p}]!",
                "subs {k}, {k}, #1",
                "bne 2b",
                "4:",
                "add {x}, {x}, #64",
                "subs {n}, {n}, #1",
                "vst1.32 {{d8-d11}}, [{o}]!",
                "vst1.32 {{d12-d15}}, [{o}]!",
                "bne 3b",
                "vpop {{d16-d31}}",
                w = in(reg) w,
                passes = in(reg) passes,
                p = out(reg) _,
                t = out(reg) _,
                k = out(reg) _,
                x = inout(reg) x => _,
                o = inout(reg) o => _,
                n = inout(reg) n => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d12") _, out("d13") _, out("d14") _, out("d15") _,
            );
        }
    }

    /// # Safety
    /// `w` (complex: 2n floats) and `t` (n floats) readable, n a multiple
    /// of 8 (> 0).
    pub unsafe fn dot_real(w: *const crate::C32, t: *const f32, n: usize) -> crate::C32 {
        // q8/q9: re/im sums of taps 0-3 of each step, q10/q11 of taps 4-7;
        // out: re sums (4) then im sums (4)
        let mut out = [0f32; 8];
        unsafe {
            asm!(
                ".fpu neon",
                "vpush {{d16-d31}}",
                "vmov.i32 q8, #0",
                "vmov.i32 q9, #0",
                "vmov.i32 q10, #0",
                "vmov.i32 q11, #0",
                "2:",
                "vld2.32 {{d0-d3}}, [{w}]!",
                "vld1.32 {{d4-d5}}, [{t}]!",
                "vld2.32 {{d6-d9}}, [{w}]!",
                "vld1.32 {{d10-d11}}, [{t}]!",
                "vmla.f32 q8, q0, q2",
                "vmla.f32 q9, q1, q2",
                "vmla.f32 q10, q3, q5",
                "vmla.f32 q11, q4, q5",
                "subs {c}, {c}, #1",
                "bne 2b",
                "vadd.f32 q8, q8, q10",
                "vadd.f32 q9, q9, q11",
                "vst1.32 {{d16-d19}}, [{o}]",
                "vpop {{d16-d31}}",
                c = inout(reg) n / 8 => _,
                w = inout(reg) w => _,
                t = inout(reg) t => _,
                o = in(reg) out.as_mut_ptr(),
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
            );
        }
        crate::C32::new(
            (out[0] + out[1]) + (out[2] + out[3]),
            (out[4] + out[5]) + (out[6] + out[7]),
        )
    }
}

#[cfg(test)]
mod dot_tests {
    use super::*;
    use crate::C32;

    #[test]
    fn real_fir_is_the_sum() {
        for (n, taps) in [(16usize, 48usize), (256, 48), (32, 1), (48, 7), (16, 50)] {
            let t: Vec<f32> = (0..taps).map(|k| 1.0 / (1.0 + k as f32)).collect();
            let f = RealFir::new(&t);
            assert!(f.before() + 1 >= taps && f.before() < taps + 7);
            let x: Vec<f32> = (0..n + f.before() + 4)
                .map(|k| (k as f32 * 0.37).sin())
                .collect();
            let mut out = vec![9.0; n];
            f.run(&x, &mut out);
            for (k, o) in out.iter().enumerate() {
                let from = f.before() + 1 - taps + k;
                let want: f64 = (0..taps).map(|i| (x[from + i] * t[i]) as f64).sum();
                assert!(
                    (*o as f64 - want).abs() < 1e-5,
                    "{n} {taps} {k}: {o} {want}"
                );
            }
        }
    }

    /// Against a plain sum, for lengths on and off the fast path.
    #[test]
    fn dot_real_is_the_sum() {
        for n in [1usize, 7, 8, 16, 61, 128] {
            let w: Vec<C32> = (0..n)
                .map(|k| C32::new((k as f32 * 0.37).sin(), (k as f32 * 0.11).cos()))
                .collect();
            let t: Vec<f32> = (0..n).map(|k| 1.0 / (1.0 + k as f32)).collect();
            let want = w
                .iter()
                .zip(&t)
                .fold(C32::new(0.0, 0.0), |a, (x, y)| a + x * y);
            let got = dot_real(&w, &t);
            assert!((got - want).norm() < 1e-5, "{n}: {got} vs {want}");
        }
    }
}
