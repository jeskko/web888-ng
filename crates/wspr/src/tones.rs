// SPDX-License-Identifier: GPL-3.0-or-later
//! The correlation of each symbol with the four tones, at many lags and
//! frequencies: wsprd sums a symbol's 256 samples anew for each one it
//! tries. Here the sums over runs of [`RUN`] samples are made once per
//! candidate ([`Runs`]); a symbol at any lag on their grid is 32 of them
//! added up, and a frequency a little beside theirs the same with a
//! rotation from run to run (the phase within a run, up to 0.05 rad at the
//! 0.9 Hz the refinement goes, is left out: 0.04 % of the amplitude, the
//! same for all four tones).

use crate::decode::{DF, DT};
use crate::msg::PR3;

/// Samples in a run (at 375 S/s), and runs in a symbol.
pub const RUN: usize = 8;
const PER_SYMBOL: usize = 256 / RUN;
const NSYM: usize = 162;

/// Per symbol, the correlation with each of the four tones: sum over
/// the symbol's 256 samples of z e^(-i w j), as (re, im).
pub type Sums = Vec<[(f32, f32); 4]>;

/// Four tones' complex values: re, then im.
type Four = [f32; 8];

/// The angle per sample (375 S/s) of a frequency.
fn step(f: f32) -> f64 {
    2.0 * std::f64::consts::PI * DT as f64 * f as f64
}

/// The frequency of symbol `i` with a linear drift (0 at the centre).
fn drifted(f0: f32, drift: f32, i: usize) -> f32 {
    (f0 as f64 + (drift as f64 / 2.0) * (i as f64 - 81.0) / 81.0) as f32
}

/// e^(i n w) of the tones around a frequency, w their angle per sample.
struct Phasors {
    n: f64,
    /// The tones' offsets' (sin, cos), the same for every symbol: trig is
    /// slow on the unit's CPU.
    offsets: [(f64, f64); 4],
}

impl Phasors {
    fn new(n: f64) -> Phasors {
        let offsets = [-1.5, -0.5, 0.5, 1.5].map(|k| (n * step(k * DF)).sin_cos());
        Phasors { n, offsets }
    }

    fn at(&self, fp: f32) -> Four {
        let (s, c) = (self.n * step(fp)).sin_cos();
        let mut out = [0f32; 8];
        for (t, (so, co)) in self.offsets.into_iter().enumerate() {
            out[t] = (c * co - s * so) as f32;
            out[t + 4] = (s * co + c * so) as f32;
        }
        out
    }
}

/// The run sums of every symbol around one frequency and drift, for lags
/// from `first` on.
pub struct Runs {
    f0: f32,
    drift: f32,
    first: i32,
    /// Runs per symbol: a symbol's own and those of the lags.
    per: usize,
    /// `NSYM * per`: phases from the symbol's sample at lag `first`.
    sums: Vec<Four>,
}

impl Runs {
    /// For lags `first`, `first + RUN`, ... `last` (samples).
    pub fn new(
        id: &[f32],
        qd: &[f32],
        np: usize,
        (f0, drift): (f32, f32),
        first: i32,
        last: i32,
    ) -> Runs {
        let per = PER_SYMBOL + (last - first) as usize / RUN;
        let len = per * RUN;
        let mut sums = vec![[0f32; 8]; NSYM * per];
        let (mut xs, mut ys) = (vec![0f32; len], vec![0f32; len]);
        // e^(i w j) for j < RUN, and e^(-i w RUN)
        let mut table = [[0f32; 8]; RUN];
        let mut rot = [0f32; 8];
        let mut last_fp = f32::NAN;
        let per_sample = Phasors::new(1.0);
        for (i, out) in sums.chunks_exact_mut(per).enumerate() {
            let fp = drifted(f0, drift, i);
            if fp != last_fp {
                last_fp = fp;
                let w = per_sample.at(fp);
                table[0] = [1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0];
                for j in 1..RUN {
                    table[j] = mul(&table[j - 1], &w);
                }
                rot = mul(&table[RUN - 1], &w);
                rot[4..].iter_mut().for_each(|v| *v = -*v);
            }
            let k0 = first + (i * 256) as i32;
            // (sample 0 doesn't count, as in wsprd)
            let (x, y) = if k0 > 0 && k0 as usize + len <= np {
                let k0 = k0 as usize;
                (&id[k0..k0 + len], &qd[k0..k0 + len])
            } else {
                for (j, (x, y)) in xs.iter_mut().zip(ys.iter_mut()).enumerate() {
                    let k = k0 + j as i32;
                    (*x, *y) = if k > 0 && (k as usize) < np {
                        (id[k as usize], qd[k as usize])
                    } else {
                        (0.0, 0.0)
                    };
                }
                (&xs[..], &ys[..])
            };
            run_sums(x, y, &table, &rot, out);
        }
        Runs {
            f0,
            drift,
            first,
            per,
            sums,
        }
    }

    /// A symbol's runs at `lag`.
    fn at(&self, i: usize, lag: i32) -> &[Four] {
        let m = (lag - self.first) as usize / RUN;
        &self.sums[i * self.per + m..][..PER_SYMBOL]
    }

    /// The sync at some (frequency, lag, drift): how much stronger each
    /// symbol's two tones that agree with the sync vector are than the
    /// other two (wsprd's `sync_and_demodulate`, modes 0 and 1). All of
    /// them symbol by symbol: a symbol's runs fit the unit's L1 cache, a
    /// candidate's don't.
    pub fn syncs<const N: usize>(&self, tries: [(f32, i32, f32); N]) -> [f32; N] {
        let mut ss = [0f32; N];
        let mut totp = [0f32; N];
        let mut turn = [[[0f32; 2]; PER_SYMBOL]; N];
        let mut last = [f32::NAN; N];
        for (i, &pr) in PR3.iter().enumerate() {
            for (n, &(f0, lag, drift)) in tries.iter().enumerate() {
                let runs = self.at(i, lag);
                let s = if f0 == self.f0 && drift == self.drift {
                    add(runs)
                } else {
                    // (constant when only the frequency differs)
                    let off = if drift == self.drift {
                        f0 - self.f0
                    } else {
                        drifted(f0, drift, i) - drifted(self.f0, self.drift, i)
                    };
                    if off != last[n] {
                        last[n] = off;
                        turns(off, &mut turn[n]);
                    }
                    add_turned(runs, &turn[n])
                };
                let p: [f32; 4] =
                    std::array::from_fn(|t| (s[t] * s[t] + s[t + 4] * s[t + 4]).sqrt());
                totp[n] = totp[n] + p[0] + p[1] + p[2] + p[3];
                let cmet = (p[1] + p[3]) - (p[0] + p[2]);
                ss[n] = if pr == 1 { ss[n] + cmet } else { ss[n] - cmet };
            }
        }
        std::array::from_fn(|n| ss[n] / totp[n])
    }

    /// Every symbol's sums at `lag`, phases from its first sample there.
    pub fn sums(&self, lag: i32) -> Sums {
        let back = Phasors::new((lag - self.first) as f64);
        let mut turn = [0f32; 8];
        let mut last = f32::NAN;
        (0..NSYM)
            .map(|i| {
                let fp = drifted(self.f0, self.drift, i);
                if fp != last {
                    last = fp;
                    turn = back.at(fp);
                }
                let s = mul(&add(self.at(i, lag)), &turn);
                std::array::from_fn(|t| (s[t], s[t + 4]))
            })
            .collect()
    }

    /// Each tone's phase step over a symbol, per symbol: e^(i 256 w).
    pub fn symbol_steps(&self) -> Sums {
        let symbol = Phasors::new(256.0);
        let mut step = [0f32; 8];
        let mut last = f32::NAN;
        (0..NSYM)
            .map(|i| {
                let fp = drifted(self.f0, self.drift, i);
                if fp != last {
                    last = fp;
                    step = symbol.at(fp);
                }
                std::array::from_fn(|t| (step[t], step[t + 4]))
            })
            .collect()
    }
}

/// Four products.
fn mul(a: &Four, b: &Four) -> Four {
    let mut o = [0f32; 8];
    for t in 0..4 {
        o[t] = a[t] * b[t] - a[t + 4] * b[t + 4];
        o[t + 4] = a[t] * b[t + 4] + a[t + 4] * b[t];
    }
    o
}

/// The rotation from run to run for a frequency `off` Hz above the runs'.
fn turns(off: f32, turn: &mut [[f32; 2]; PER_SYMBOL]) {
    let (s, c) = (-(RUN as f64) * step(off)).sin_cos();
    let (s, c) = (s as f32, c as f32);
    let (mut re, mut im) = (1f32, 0f32);
    for t in turn.iter_mut() {
        *t = [re, im];
        (re, im) = (re * c - im * s, re * s + im * c);
    }
}

/// Run sums of one symbol: `table[j]` is e^(i w j), `rot` e^(-i w RUN).
fn run_sums(x: &[f32], y: &[f32], table: &[Four; RUN], rot: &Four, out: &mut [Four]) {
    assert!(x.len() == out.len() * RUN && y.len() == x.len());
    #[cfg(target_arch = "arm")]
    if !out.is_empty() {
        // SAFETY: x and y hold RUN samples per run of out.
        unsafe { neon::run_sums(x, y, table, rot, out) };
        return;
    }
    #[cfg_attr(target_arch = "arm", allow(unreachable_code))]
    {
        let mut phase: Four = [1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0];
        let (xs, ys) = (x.as_chunks::<RUN>().0, y.as_chunks::<RUN>().0);
        for ((x, y), o) in xs.iter().zip(ys).zip(out) {
            let mut s = [0f32; 8];
            for ((&x, &y), w) in x.iter().zip(y).zip(table) {
                for t in 0..4 {
                    s[t] += x * w[t] + y * w[t + 4];
                    s[t + 4] += y * w[t] - x * w[t + 4];
                }
            }
            *o = mul(&s, &phase);
            phase = mul(&phase, rot);
        }
    }
}

/// The sum of a symbol's runs.
fn add(runs: &[Four]) -> Four {
    #[cfg(target_arch = "arm")]
    if !runs.is_empty() {
        // SAFETY: not empty.
        return unsafe { neon::add(runs) };
    }
    let mut s = [0f32; 8];
    for r in runs {
        for t in 0..8 {
            s[t] += r[t];
        }
    }
    s
}

/// The sum of a symbol's runs, each turned.
fn add_turned(runs: &[Four], turn: &[[f32; 2]; PER_SYMBOL]) -> Four {
    assert_eq!(runs.len(), PER_SYMBOL);
    #[cfg(target_arch = "arm")]
    if !runs.is_empty() {
        // SAFETY: PER_SYMBOL (even) of both.
        return unsafe { neon::add_turned(runs, turn) };
    }
    let mut s = [0f32; 8];
    for (r, &[c, i]) in runs.iter().zip(turn) {
        for t in 0..4 {
            s[t] += r[t] * c - r[t + 4] * i;
            s[t + 4] += r[t] * i + r[t + 4] * c;
        }
    }
    s
}

/// The same three loops for the unit's Cortex-A9, a tone per lane (the
/// armv7 target leaves NEON off for the compiler, as in `web888-fft`).
#[cfg(target_arch = "arm")]
mod neon {
    use super::{Four, PER_SYMBOL, RUN};
    use std::arch::asm;

    /// # Safety
    /// `x` and `y` hold `RUN` samples for each of `out` (not empty).
    pub unsafe fn run_sums(
        x: &[f32],
        y: &[f32],
        table: &[Four; RUN],
        rot: &Four,
        out: &mut [Four],
    ) {
        // q0-q1 x, q2-q3 y (by-scalar operands must be d0-d15); q4/q5 rot;
        // q6/q7 temporaries; q8-q11 sums of x c, y s, y c, x s; q12/q13 a
        // table row; q14/q15 the phase
        macro_rules! row {
            ($x:literal, $y:literal) => {
                concat!(
                    "vld1.32 {{d24-d27}}, [{w}]!\n",
                    "vmla.f32 q8, q12, ",
                    $x,
                    "\n",
                    "vmla.f32 q9, q13, ",
                    $y,
                    "\n",
                    "vmla.f32 q10, q12, ",
                    $y,
                    "\n",
                    "vmla.f32 q11, q13, ",
                    $x
                )
            };
        }
        unsafe {
            asm!(
                ".fpu neon",
                "vpush {{d16-d31}}",
                "vld1.32 {{d8-d11}}, [{r}]",
                "vmov.f32 q14, #1.0",
                "vmov.i32 q15, #0",
                "2:",
                "vld1.32 {{d0-d3}}, [{x}]!",
                "vld1.32 {{d4-d7}}, [{y}]!",
                "vmov.i32 q8, #0",
                "vmov.i32 q9, #0",
                "vmov.i32 q10, #0",
                "vmov.i32 q11, #0",
                row!("d0[0]", "d4[0]"),
                row!("d0[1]", "d4[1]"),
                row!("d1[0]", "d5[0]"),
                row!("d1[1]", "d5[1]"),
                row!("d2[0]", "d6[0]"),
                row!("d2[1]", "d6[1]"),
                row!("d3[0]", "d7[0]"),
                row!("d3[1]", "d7[1]"),
                "sub {w}, {w}, #256",
                "vadd.f32 q8, q8, q9",
                "vsub.f32 q10, q10, q11",
                "vmul.f32 q6, q14, q4",
                "vmul.f32 q7, q14, q5",
                "vmul.f32 q12, q8, q14",
                "vmul.f32 q13, q8, q15",
                "vmls.f32 q6, q15, q5",
                "vmla.f32 q7, q15, q4",
                "vmls.f32 q12, q10, q15",
                "vmla.f32 q13, q10, q14",
                "vmov q14, q6",
                "vmov q15, q7",
                "subs {n}, {n}, #1",
                "vst1.32 {{d24-d27}}, [{o}]!",
                "bne 2b",
                "vpop {{d16-d31}}",
                x = inout(reg) x.as_ptr() => _,
                y = inout(reg) y.as_ptr() => _,
                w = inout(reg) table.as_ptr() => _,
                r = in(reg) rot.as_ptr(),
                n = inout(reg) out.len() => _,
                o = inout(reg) out.as_mut_ptr() => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d12") _, out("d13") _, out("d14") _, out("d15") _,
            );
        }
    }

    /// # Safety
    /// `runs` not empty.
    pub unsafe fn add(runs: &[Four]) -> Four {
        let mut out = [0f32; 8];
        unsafe {
            asm!(
                "2:",
                ".fpu neon",
                "vld1.32 {{d4-d7}}, [{p}]!",
                "subs {n}, {n}, #1",
                "vadd.f32 q0, q0, q2",
                "vadd.f32 q1, q1, q3",
                "bne 2b",
                "vst1.32 {{d0-d3}}, [{o}]",
                p = inout(reg) runs.as_ptr() => _,
                n = inout(reg) runs.len() => _,
                o = in(reg) out.as_mut_ptr(),
                inout("d0") 0f64 => _, inout("d1") 0f64 => _,
                inout("d2") 0f64 => _, inout("d3") 0f64 => _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
            );
        }
        out
    }

    /// # Safety
    /// `runs` holds `PER_SYMBOL` (an even number).
    pub unsafe fn add_turned(runs: &[Four], turn: &[[f32; 2]; PER_SYMBOL]) -> Four {
        // d0, d1: two turns; q1/q2, q3/q4 their runs; q5/q6 the sums
        let mut out = [0f32; 8];
        unsafe {
            asm!(
                "2:",
                ".fpu neon",
                "vld1.32 {{d0-d1}}, [{t}]!",
                "vld1.32 {{d2-d5}}, [{p}]!",
                "vld1.32 {{d6-d9}}, [{p}]!",
                "vmla.f32 q5, q1, d0[0]",
                "vmla.f32 q6, q1, d0[1]",
                "vmls.f32 q5, q2, d0[1]",
                "vmla.f32 q6, q2, d0[0]",
                "subs {n}, {n}, #2",
                "vmla.f32 q5, q3, d1[0]",
                "vmla.f32 q6, q3, d1[1]",
                "vmls.f32 q5, q4, d1[1]",
                "vmla.f32 q6, q4, d1[0]",
                "bne 2b",
                "vst1.32 {{d10-d13}}, [{o}]",
                p = inout(reg) runs.as_ptr() => _,
                t = inout(reg) turn.as_ptr() => _,
                n = inout(reg) PER_SYMBOL => _,
                o = in(reg) out.as_mut_ptr(),
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _,
                inout("d10") 0f64 => _, inout("d11") 0f64 => _,
                inout("d12") 0f64 => _, inout("d13") 0f64 => _,
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Samples with a bit of everything, not on round frequencies.
    fn samples(n: usize) -> (Vec<f32>, Vec<f32>) {
        let mut s = 7u32;
        let mut noise = || {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (s >> 8) as f32 / 8_388_608.0 - 1.0
        };
        (0..n)
            .map(|k| {
                let p = k as f32 * 0.123;
                (p.cos() + noise(), p.sin() + noise())
            })
            .unzip()
    }

    /// A symbol's sums the long way, in f64.
    fn plain(id: &[f32], qd: &[f32], fp: f32, k0: i32) -> [(f64, f64); 4] {
        [-1.5, -0.5, 0.5, 1.5].map(|o| {
            let w = 2.0 * std::f64::consts::PI / 375.0 * (fp as f64 + o * 375.0 / 256.0);
            (0..256).fold((0.0, 0.0), |(re, im), j| {
                let k = k0 + j;
                if k <= 0 || k as usize >= id.len() {
                    return (re, im);
                }
                let (x, y) = (id[k as usize] as f64, qd[k as usize] as f64);
                let (s, c) = (w * j as f64).sin_cos();
                (re + x * c + y * s, im + y * c - x * s)
            })
        })
    }

    #[test]
    fn sums_are_the_correlations() {
        // (too short for the last symbol at the late lags, and the first
        // starts before sample 0 at the early ones)
        let (id, qd) = samples(162 * 256 + 20);
        for drift in [0.0, -2.5] {
            let r = Runs::new(&id, &qd, id.len(), (31.7, drift), -64, 64);
            for lag in [-64, -8, 0, 40, 64] {
                for (i, s) in r.sums(lag).iter().enumerate() {
                    let want = plain(&id, &qd, drifted(31.7, drift, i), lag + 256 * i as i32);
                    for (g, w) in s.iter().zip(want) {
                        let e = (g.0 as f64 - w.0).hypot(g.1 as f64 - w.1);
                        assert!(e < 2e-3, "lag {lag} symbol {i}: {g:?}, {w:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn sync_beside_the_runs_frequency() {
        let (id, qd) = samples(46_080);
        let r = Runs::new(&id, &qd, id.len(), (18.4, 1.0), 0, 320);
        for (f, lag, drift) in [
            (18.4, 0, 1.0),
            (18.4, 320, 1.0),
            (18.9, 64, 1.0),
            (17.8, 128, 1.5),
        ] {
            let (mut ss, mut tot) = (0.0, 0.0);
            for (i, &pr) in PR3.iter().enumerate() {
                let p = plain(&id, &qd, drifted(f, drift, i), lag + 256 * i as i32)
                    .map(|(a, b)| a.hypot(b));
                tot += p.iter().sum::<f64>();
                ss += (2.0 * pr as f64 - 1.0) * ((p[1] + p[3]) - (p[0] + p[2]));
            }
            let got = r.syncs([(f, lag, drift)])[0] as f64;
            // (broadband noise shows the phase left out within a run most)
            assert!(
                (got - ss / tot).abs() < 2e-3,
                "{f} {lag}: {got}, {}",
                ss / tot
            );
        }
    }
}
