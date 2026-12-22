// SPDX-License-Identifier: GPL-3.0-or-later
//! A mixer at a fixed frequency: complex samples times a turning phasor.

use crate::C32;
use num_complex::Complex64;
use std::f64::consts::TAU;

/// Phasors in the table, at least.
const LEN: usize = 256;

/// The phasor comes from a table of its first few hundred values times a
/// base that turns once per table (f64: no drift). A frequency whose
/// phasor repeats within the table needs no base at all.
pub struct Mixer {
    table: Vec<C32>,
    at: usize,
    base: Complex64,
    /// The base's turn per table (none: the table is whole periods).
    turn: Option<Complex64>,
}

impl Mixer {
    /// Shift by `f` cycles per sample.
    pub fn new(f: f64) -> Self {
        let period = (1..=2 * LEN).find(|&p| {
            let c = f * p as f64;
            (c - c.round()).abs() < 1e-9
        });
        let n = period.map_or(LEN, |p| p * LEN.div_ceil(p));
        // of whole periods: the phase within one, so that they are equal
        let phase = |k: usize| TAU * f * period.map_or(k, |p| k % p) as f64;
        Mixer {
            table: (0..n)
                .map(|k| {
                    let z = Complex64::cis(phase(k));
                    C32::new(z.re as f32, z.im as f32)
                })
                .collect(),
            at: 0,
            base: Complex64::new(1.0, 0.0),
            turn: period.is_none().then(|| Complex64::cis(TAU * f * n as f64)),
        }
    }

    /// `out[k] = x[k] * phasor`, and on from there the next time.
    pub fn run(&mut self, x: &[C32], out: &mut [C32]) {
        assert_eq!(x.len(), out.len());
        let mut i = 0;
        while i < x.len() {
            let n = (x.len() - i).min(self.table.len() - self.at);
            let base = C32::new(self.base.re as f32, self.base.im as f32);
            mul(
                &x[i..i + n],
                &self.table[self.at..self.at + n],
                base,
                &mut out[i..i + n],
            );
            i += n;
            self.at += n;
            if self.at == self.table.len() {
                self.at = 0;
                if let Some(t) = self.turn {
                    self.base *= t;
                    self.base /= self.base.norm();
                }
            }
        }
    }
}

/// `out = x t b`. On 32-bit ARM eight samples a step in NEON (the scalar
/// loop with an f64 phasor took about 1 % of both cores of the unit).
fn mul(x: &[C32], t: &[C32], b: C32, out: &mut [C32]) {
    assert!(x.len() == t.len() && x.len() == out.len());
    #[allow(unused_mut)]
    let mut done = 0;
    #[cfg(target_arch = "arm")]
    if x.len() >= 8 {
        done = x.len() & !7;
        // SAFETY: the three slices hold at least `done` samples, a
        // multiple of 8 above 0.
        unsafe { neon::mul(x.as_ptr(), t.as_ptr(), &b, out.as_mut_ptr(), done) };
    }
    for ((o, x), t) in out[done..].iter_mut().zip(&x[done..]).zip(&t[done..]) {
        *o = x * t * b;
    }
}

#[cfg(target_arch = "arm")]
mod neon {
    use crate::C32;
    use std::arch::asm;

    /// # Safety
    /// `x` and `t` readable and `out` writable for `n` samples, n a
    /// multiple of 8 (> 0).
    pub unsafe fn mul(x: *const C32, t: *const C32, b: *const C32, out: *mut C32, n: usize) {
        // two fours interleaved: each result is used some cycles later
        unsafe {
            asm!(
                ".fpu neon",
                "vpush {{d16-d31}}",
                "vld1.32 {{d15}}, [{b}]",
                "2:",
                "pld [{x}, #96]",
                "vld2.32 {{d0-d3}}, [{x}]!",
                "vld2.32 {{d4-d7}}, [{t}]!",
                "vld2.32 {{d16-d19}}, [{x}]!",
                "vld2.32 {{d20-d23}}, [{t}]!",
                "vmul.f32 q4, q0, q2",
                "vmul.f32 q5, q0, q3",
                "vmul.f32 q12, q8, q10",
                "vmul.f32 q13, q8, q11",
                "vmls.f32 q4, q1, q3",
                "vmla.f32 q5, q1, q2",
                "vmls.f32 q12, q9, q11",
                "vmla.f32 q13, q9, q10",
                "vmul.f32 q0, q4, d15[0]",
                "vmul.f32 q1, q4, d15[1]",
                "vmul.f32 q8, q12, d15[0]",
                "vmul.f32 q9, q12, d15[1]",
                "vmls.f32 q0, q5, d15[1]",
                "vmla.f32 q1, q5, d15[0]",
                "vmls.f32 q8, q13, d15[1]",
                "vmla.f32 q9, q13, d15[0]",
                "subs {n}, {n}, #8",
                "vst2.32 {{d0-d3}}, [{o}]!",
                "vst2.32 {{d16-d19}}, [{o}]!",
                "bne 2b",
                "vpop {{d16-d31}}",
                b = in(reg) b,
                n = inout(reg) n => _,
                x = inout(reg) x => _,
                t = inout(reg) t => _,
                o = inout(reg) out => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d15") _,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the phase itself, in runs of odd lengths: a frequency that
    /// repeats within the table and two that don't.
    #[test]
    fn mixes_like_the_phasor() {
        for f in [0.25, -7.0 / 300.0, 0.012_345_678_9, -0.4321] {
            let mut m = Mixer::new(f);
            let mut k = 0usize;
            let mut worst = 0f64;
            for n in [1usize, 3, 128, 700, 5, 64, 1000, 2, 40_000] {
                let x: Vec<C32> = (k..k + n)
                    .map(|k| C32::new((k as f32 * 0.37).sin(), (k as f32 * 0.11).cos()))
                    .collect();
                let mut y = vec![C32::default(); n];
                m.run(&x, &mut y);
                for (i, (x, y)) in x.iter().zip(&y).enumerate() {
                    let w = Complex64::new(x.re as f64, x.im as f64)
                        * Complex64::cis(TAU * (f * (k + i) as f64).fract());
                    let d = Complex64::new(y.re as f64, y.im as f64) - w;
                    worst = worst.max(d.norm());
                }
                k += n;
            }
            assert!(worst < 1e-6, "{f}: {worst}");
        }
    }
}
