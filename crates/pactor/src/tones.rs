// SPDX-License-Identifier: GPL-3.0-or-later
//! The levels of a grid of tones 25 Hz apart, over 10 and over 5 ms, every
//! 2.5 ms; and which of two tones a shift (8 of them) apart is the stronger.
//!
//! A look's 30 samples are folded about their middle first: what is even
//! there meets the cosines, what is odd the sines, 15 products each for a tone
//! instead of 60. Tones go eight at a time, on 32-bit ARM by NEON.

use crate::RATE;

/// Between two tones (Hz).
pub const STEP: f64 = 25.0;
/// Samples between two looks (2.5 ms).
pub const HOP: usize = 30;
const HALF: usize = HOP / 2;
/// Looks after which every tone's phase is what it was.
const TURN: usize = 16;
/// Tones in a block; also in a shift: a place's two tones are at the same
/// index of two blocks in a row.
pub const BLOCK: usize = 8;

type Eight = [f32; BLOCK];
/// A complex number for each tone: real parts, imaginary parts.
type Complex = [Eight; 2];

/// A look's levels in a block, over 10 ms and over 5 ms.
pub type Levels = [Eight; 2];
/// A bit a place: whether its lower tone is the stronger one.
pub type Signs = [u32; 4];

#[repr(C, align(32))]
struct Wave {
    /// Of the k-th sample from the middle: the tones' cosines and sines.
    w: [Complex; HALF],
}

#[derive(Clone, Copy, Default)]
#[repr(C, align(32))]
struct Past {
    /// The last look's sums, and those of two looks added up, for even and
    /// for odd looks.
    one: Complex,
    two: [Complex; 2],
}

pub struct Tones {
    waves: Vec<Wave>,
    /// The tones' phases at a look, in even and in odd blocks.
    turns: [[Complex; TURN]; 2],
    past: Vec<Past>,
    looks: usize,
}

impl Tones {
    /// `blocks` of them from `first` times 25 Hz on.
    pub fn new(first: usize, blocks: usize) -> Tones {
        let angle = |tone: usize, samples: f64| {
            std::f64::consts::TAU * (tone as f64 * STEP) * samples / RATE
        };
        let of = |tone: usize, samples: &dyn Fn(usize) -> f64| -> Complex {
            let a = |i| angle(tone + i, samples(i));
            [
                std::array::from_fn(|i| a(i).cos() as f32),
                std::array::from_fn(|i| a(i).sin() as f32),
            ]
        };
        Tones {
            waves: (0..blocks)
                .map(|b| Wave {
                    w: std::array::from_fn(|k| of(first + b * BLOCK, &|_| k as f64 + 0.5)),
                })
                .collect(),
            turns: std::array::from_fn(|b| {
                std::array::from_fn(|h| of(first + b * BLOCK, &|_| (h * HOP) as f64))
            }),
            past: vec![Past::default(); blocks],
            looks: 0,
        }
    }

    /// The levels after another hop's samples, a block each.
    pub fn look(&mut self, x: &[f32; HOP], out: &mut [Levels]) {
        assert_eq!(out.len(), self.waves.len());
        let folded: [[f32; 2]; HALF] = std::array::from_fn(|k| {
            let (a, b) = (x[HALF + k], x[HALF - 1 - k]);
            [a + b, a - b]
        });
        let h = self.looks % TURN;
        self.looks += 1;
        for (b, ((w, past), out)) in self.waves.iter().zip(&mut self.past).zip(out).enumerate() {
            let turn = &self.turns[b % 2][h];
            block(&folded, w, turn, &mut past.one, &mut past.two[h % 2], out);
        }
    }
}

/// Less than any level's square (and more than what has no reciprocal root).
const TINY: f32 = 1e-30;

#[cfg(any(test, not(target_arch = "arm")))]
fn block_plain(
    x: &[[f32; 2]; HALF],
    w: &Wave,
    turn: &Complex,
    one: &mut Complex,
    two: &mut Complex,
    out: &mut Levels,
) {
    let mut s = Complex::default();
    for ([even, odd], [cos, sin]) in x.iter().zip(&w.w) {
        for i in 0..BLOCK {
            s[0][i] += even * cos[i];
            s[1][i] += odd * sin[i];
        }
    }
    for i in 0..BLOCK {
        let (re, im, c, d) = (s[0][i], s[1][i], turn[0][i], turn[1][i]);
        let new = [re * c - im * d, re * d + im * c];
        let half = [new[0] + one[0][i], new[1] + one[1][i]];
        let all = [half[0] + two[0][i], half[1] + two[1][i]];
        (one[0][i], one[1][i]) = (new[0], new[1]);
        (two[0][i], two[1][i]) = (half[0], half[1]);
        let abs = |a: [f32; 2]| (a[0] * a[0] + a[1] * a[1]).max(TINY).sqrt();
        (out[0][i], out[1][i]) = (abs(all), abs(half));
    }
}
#[cfg(not(target_arch = "arm"))]
use block_plain as block;

#[cfg(target_arch = "arm")]
fn block(
    x: &[[f32; 2]; HALF],
    w: &Wave,
    turn: &Complex,
    one: &mut Complex,
    two: &mut Complex,
    out: &mut Levels,
) {
    // SAFETY: they are as long as it says
    unsafe {
        neon::block(
            x.as_ptr().cast(),
            w.w.as_ptr().cast(),
            turn.as_ptr().cast(),
            one.as_mut_ptr().cast(),
            two.as_mut_ptr().cast(),
            out.as_mut_ptr().cast(),
        );
    }
}

/// Of the places that begin in each block but the last: over 10 ms and over
/// 5 ms.
#[cfg(any(test, not(target_arch = "arm")))]
pub fn signs_plain(l: &[Levels]) -> [Signs; 2] {
    let mut out = [Signs::default(); 2];
    for (b, l) in l.windows(2).enumerate() {
        for (k, out) in out.iter_mut().enumerate() {
            for i in 0..BLOCK {
                out[b / 4] |= u32::from(l[0][k][i] > l[1][k][i]) << (b % 4 * BLOCK + i);
            }
        }
    }
    out
}
#[cfg(not(target_arch = "arm"))]
pub use signs_plain as signs;

#[cfg(target_arch = "arm")]
pub fn signs(l: &[Levels]) -> [Signs; 2] {
    let mut out = [Signs::default(); 2];
    assert!((2..=17).contains(&l.len()));
    let [a, b] = &mut out;
    // SAFETY: a byte for each block but the last, of 16
    unsafe {
        neon::signs(
            l.as_ptr().cast(),
            a.as_mut_ptr().cast(),
            b.as_mut_ptr().cast(),
            l.len() - 1,
        );
    }
    out
}

#[cfg(target_arch = "arm")]
mod neon {
    use std::arch::asm;

    /// # Safety
    /// `x` holds 30 floats, `w` 240 (at a multiple of 16 bytes), the others 16.
    pub unsafe fn block(
        x: *const f32,
        w: *const f32,
        turn: *const f32,
        one: *mut f32,
        two: *mut f32,
        out: *mut f32,
    ) {
        // sums: q4, q5 of the cosines, q6, q7 of the sines
        macro_rules! sample {
            ($even:literal, $odd:literal) => {
                concat!(
                    "vld1.32 {{d16-d19}}, [{w}:128]!\n",
                    "vld1.32 {{d20-d23}}, [{w}:128]!\n",
                    "vmla.f32 q4, q8, ",
                    $even,
                    "\n",
                    "vmla.f32 q5, q9, ",
                    $even,
                    "\n",
                    "vmla.f32 q6, q10, ",
                    $odd,
                    "\n",
                    "vmla.f32 q7, q11, ",
                    $odd,
                    "\n",
                )
            };
        }
        unsafe {
            asm!(
                ".fpu neon",
                "vpush {{d16-d31}}",
                "vld1.32 {{d0-d3}}, [{x}]!",
                "vmov.i32 q4, #0",
                "vmov.i32 q5, #0",
                "vld1.32 {{d4-d7}}, [{x}]!",
                "vmov.i32 q6, #0",
                "vmov.i32 q7, #0",
                sample!("d0[0]", "d0[1]"),
                sample!("d1[0]", "d1[1]"),
                sample!("d2[0]", "d2[1]"),
                sample!("d3[0]", "d3[1]"),
                sample!("d4[0]", "d4[1]"),
                sample!("d5[0]", "d5[1]"),
                sample!("d6[0]", "d6[1]"),
                sample!("d7[0]", "d7[1]"),
                "vld1.32 {{d0-d3}}, [{x}]!",
                "vld1.32 {{d4-d6}}, [{x}]",
                sample!("d0[0]", "d0[1]"),
                sample!("d1[0]", "d1[1]"),
                sample!("d2[0]", "d2[1]"),
                sample!("d3[0]", "d3[1]"),
                sample!("d4[0]", "d4[1]"),
                sample!("d5[0]", "d5[1]"),
                sample!("d6[0]", "d6[1]"),
                // turned: q12, q13 real, q14, q15 imaginary parts
                "vld1.32 {{d16-d19}}, [{turn}]!",
                "vld1.32 {{d20-d23}}, [{turn}]",
                "vmul.f32 q12, q4, q8",
                "vmul.f32 q13, q5, q9",
                "vmul.f32 q14, q4, q10",
                "vmul.f32 q15, q5, q11",
                "vmls.f32 q12, q6, q10",
                "vmls.f32 q13, q7, q11",
                "vmla.f32 q14, q6, q8",
                "vmla.f32 q15, q7, q9",
                // with the last look's: q0-q3; with the two before: q8-q11
                "mov {p}, {one}",
                "vld1.32 {{d0-d3}}, [{p}]!",
                "vld1.32 {{d4-d7}}, [{p}]",
                "mov {p}, {two}",
                "vld1.32 {{d16-d19}}, [{p}]!",
                "vld1.32 {{d20-d23}}, [{p}]",
                "vadd.f32 q0, q12, q0",
                "vadd.f32 q1, q13, q1",
                "vadd.f32 q2, q14, q2",
                "vadd.f32 q3, q15, q3",
                "vst1.32 {{d24-d27}}, [{one}]!",
                "vst1.32 {{d28-d31}}, [{one}]",
                "vadd.f32 q8, q0, q8",
                "vadd.f32 q9, q1, q9",
                "vadd.f32 q10, q2, q10",
                "vadd.f32 q11, q3, q11",
                "vst1.32 {{d0-d3}}, [{two}]!",
                "vst1.32 {{d4-d7}}, [{two}]",
                // squares: q4, q5 of the 10 ms, q6, q7 of the 5 ms
                "vmul.f32 q4, q8, q8",
                "vmul.f32 q5, q9, q9",
                "vmul.f32 q6, q0, q0",
                "vmul.f32 q7, q1, q1",
                "vdup.32 q15, {tiny}",
                "vmla.f32 q4, q10, q10",
                "vmla.f32 q5, q11, q11",
                "vmla.f32 q6, q2, q2",
                "vmla.f32 q7, q3, q3",
                "vmax.f32 q4, q4, q15",
                "vmax.f32 q5, q5, q15",
                "vmax.f32 q6, q6, q15",
                "vmax.f32 q7, q7, q15",
                // roots: p e (3 - p e e) / 2 of the estimate e of 1 / root
                "vrsqrte.f32 q0, q4",
                "vrsqrte.f32 q1, q5",
                "vrsqrte.f32 q2, q6",
                "vrsqrte.f32 q3, q7",
                "vmul.f32 q4, q4, q0",
                "vmul.f32 q5, q5, q1",
                "vmul.f32 q6, q6, q2",
                "vmul.f32 q7, q7, q3",
                "vrsqrts.f32 q0, q4, q0",
                "vrsqrts.f32 q1, q5, q1",
                "vrsqrts.f32 q2, q6, q2",
                "vrsqrts.f32 q3, q7, q3",
                "vmul.f32 q4, q4, q0",
                "vmul.f32 q5, q5, q1",
                "vmul.f32 q6, q6, q2",
                "vmul.f32 q7, q7, q3",
                "vst1.32 {{d8-d11}}, [{out}]!",
                "vst1.32 {{d12-d15}}, [{out}]",
                "vpop {{d16-d31}}",
                x = inout(reg) x => _,
                w = inout(reg) w => _,
                turn = inout(reg) turn => _,
                one = inout(reg) one => _,
                two = inout(reg) two => _,
                out = inout(reg) out => _,
                tiny = in(reg) super::TINY.to_bits(),
                p = out(reg) _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d12") _, out("d13") _, out("d14") _, out("d15") _,
            );
        }
    }

    /// # Safety
    /// `l` holds 16 (n + 1) floats, `a` and `b` n bytes; n > 0.
    pub unsafe fn signs(l: *const f32, a: *mut u8, b: *mut u8, n: usize) {
        static BITS: [u8; 8] = [1, 2, 4, 8, 16, 32, 64, 128];
        unsafe {
            asm!(
                ".fpu neon",
                "vpush {{d16-d31}}",
                "vld1.8 {{d31}}, [{bits}]",
                "vld1.32 {{d0-d3}}, [{l}]!",
                "vld1.32 {{d4-d7}}, [{l}]!",
                "2:",
                "vld1.32 {{d16-d19}}, [{l}]!",
                "vld1.32 {{d20-d23}}, [{l}]!",
                "vcgt.f32 q4, q0, q8",
                "vcgt.f32 q5, q1, q9",
                "vcgt.f32 q6, q2, q10",
                "vcgt.f32 q7, q3, q11",
                "vmov q0, q8",
                "vmov q1, q9",
                "vmov q2, q10",
                "vmov q3, q11",
                "vmovn.i32 d8, q4",
                "vmovn.i32 d9, q5",
                "vmovn.i32 d12, q6",
                "vmovn.i32 d13, q7",
                "vmovn.i16 d8, q4",
                "vmovn.i16 d12, q6",
                "vand d8, d8, d31",
                "vand d12, d12, d31",
                "vpadd.i8 d8, d8, d12",
                "vpadd.i8 d8, d8, d8",
                "vpadd.i8 d8, d8, d8",
                "vst1.8 {{d8[0]}}, [{a}]!",
                "vst1.8 {{d8[1]}}, [{b}]!",
                "subs {n}, {n}, #1",
                "bne 2b",
                "vpop {{d16-d31}}",
                bits = in(reg) BITS.as_ptr(),
                l = inout(reg) l => _,
                a = inout(reg) a => _,
                b = inout(reg) b => _,
                n = inout(reg) n => _,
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

    fn noise(n: usize) -> Vec<f32> {
        let mut s = 1u32;
        let mut next = || {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            s as i32 as f32 / 2f32.powi(31)
        };
        (0..n).map(|_| next()).collect()
    }

    /// Against the sums over all samples, one by one.
    #[test]
    fn levels_are_the_sums() {
        let (first, blocks, looks) = (12, 13, 40);
        let x = noise(looks * HOP);
        let mut t = Tones::new(first, blocks);
        let mut out = vec![Levels::default(); blocks];
        for (n, h) in x.as_chunks::<HOP>().0.iter().enumerate() {
            t.look(h, &mut out);
            let end = (n + 1) * HOP;
            for (i, tone) in (first..first + 8 * blocks).enumerate() {
                for (k, long) in [4 * HOP, 2 * HOP].into_iter().enumerate() {
                    let from = end.saturating_sub(long);
                    let (mut re, mut im) = (0.0, 0.0);
                    for (j, x) in x[from..end].iter().enumerate() {
                        let a = std::f64::consts::TAU * tone as f64 * STEP * j as f64 / RATE;
                        re += *x as f64 * a.cos();
                        im += *x as f64 * a.sin();
                    }
                    let (want, got) = (re.hypot(im), out[i / 8][k][i % 8] as f64);
                    assert!((want - got).abs() < 2e-4 * (want + 0.1), "{want} {got}");
                }
            }
        }
        t.look(&[0.0; HOP], &mut out);
        assert!(out.iter().flatten().flatten().all(|l| l.is_finite()));
        // (on the A9: what the plain code says)
        assert_eq!(signs(&out), signs_plain(&out));
        assert!(signs(&out)[0][..3].iter().all(|&s| s != 0));
    }
}
