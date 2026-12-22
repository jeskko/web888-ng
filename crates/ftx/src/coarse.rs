// SPDX-License-Identifier: GPL-3.0-or-later
//! The coarse search FT8 and FT4 share: a slot's spectrogram, and for
//! every frequency bin the start time where the Costas arrays stand out
//! most.
//!
//! A quiet band's slot is almost nothing else, so on 32-bit ARM its inner
//! loops are NEON code (`mod neon`; inline assembly for the reasons given
//! in `web888-fft`), four bins at a time. Elsewhere the same steps in
//! plain Rust.

use num_complex::Complex32 as C32;
use web888_fft::Padded;

/// Bins per block: a block goes through all the lags before the next, so
/// that its rows stay in the A9's caches. A multiple of 8.
const BLOCK: usize = 64;
/// Lags (either side) of the second, near peak.
const NEAR: i32 = 10;

/// What to look for: `A` Costas arrays of `S` symbols.
pub(crate) struct Sync<const A: usize, const S: usize> {
    /// Each array's first symbol and its tones.
    pub at: [usize; A],
    pub tones: [[u8; S]; A],
    /// The runs of arrays (first, past the last) a signal may show: all
    /// of them, or fewer for one partly outside the slot.
    pub runs: &'static [(usize, usize)],
    /// The nominal start, and the lags either side of it, in steps.
    pub start: i32,
    pub max_lag: i32,
}

/// A bin's best lag, and the best within `NEAR` of the nominal start.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Peak {
    pub sync: f32,
    pub lag: i32,
    pub sync_near: f32,
    pub lag_near: i32,
}

/// Power spectra of a slot's symbol-long frames: `steps` rows of `bins`
/// (a multiple of 8), half a tone apart, four steps to a symbol.
#[derive(Default)]
pub(crate) struct Spectrogram {
    pub s: Vec<f32>,
    pub steps: usize,
    pub bins: usize,
    frame: Vec<C32>,
    scratch: Vec<C32>,
}

impl Spectrogram {
    /// Frames of `len` samples of `z`, one every `step`, each padded to
    /// twice its length (`fft`).
    pub fn take(
        &mut self,
        z: &[C32],
        fft: &Padded,
        len: usize,
        step: usize,
        steps: usize,
        bins: usize,
    ) {
        (self.steps, self.bins) = (steps, bins);
        self.s.resize(steps * bins, 0.0);
        self.frame.resize(2 * len, C32::default());
        // A power of two that brings the powers near 1: the lag search
        // multiplies them, and a slot of loud audio would overflow.
        let mean = z.iter().map(|v| v.norm_sqr()).sum::<f32>() / z.len() as f32;
        let e = (mean * len as f32).to_bits() >> 23;
        let scale = if (1..254).contains(&e) {
            f32::from_bits((254 - e) << 23)
        } else {
            1.0
        };
        for (j, row) in self.s.chunks_exact_mut(bins).enumerate() {
            fft.run(&z[j * step..][..len], &mut self.frame, &mut self.scratch);
            power(&self.frame[..bins], scale, row);
        }
    }

    pub fn row(&self, j: usize) -> &[f32] {
        &self.s[j * self.bins..][..self.bins]
    }
}

/// The search's working arrays, kept from slot to slot.
#[derive(Default)]
pub(crate) struct Search {
    tsum: Vec<f32>,
}

impl Search {
    /// Bins `from..to`: where the sync tones' power over that of the
    /// other tones is largest, of `T` tones in all. The spectrogram needs
    /// the tones' bins, and 7 to spare.
    pub fn peaks<const A: usize, const S: usize, const T: usize>(
        &mut self,
        g: &Spectrogram,
        sync: &Sync<A, S>,
        from: usize,
        to: usize,
    ) -> Vec<Peak> {
        let others = (T - 1) as f32;
        let mut out = Vec::with_capacity(to - from);
        self.tsum.resize(g.steps * BLOCK, 0.0);
        let zero = [0f32; BLOCK];
        for c0 in (from..to).step_by(BLOCK) {
            let n = BLOCK.min(to - c0);
            let w = n.next_multiple_of(8);
            for (j, t) in self.tsum.as_chunks_mut::<BLOCK>().0.iter_mut().enumerate() {
                tone_sum::<T>(&g.row(j)[c0..], &mut t[..w]);
            }
            let mut best = Best::new();
            let mut near = Best::new();
            let (mut num, mut den) = ([[0f32; BLOCK]; A], [[0f32; BLOCK]; A]);
            for lag in -sync.max_lag..=sync.max_lag {
                for a in 0..A {
                    let mut rows: [&[f32]; S] = [&zero; S];
                    let mut sums: [&[f32]; S] = [&zero; S];
                    for k in 0..S {
                        let j = sync.start + lag + 4 * (sync.at[a] + k) as i32;
                        if j >= 0 && (j as usize) < g.steps {
                            let j = j as usize;
                            rows[k] = &g.row(j)[c0 + 2 * sync.tones[a][k] as usize..];
                            sums[k] = &self.tsum[j * BLOCK..];
                        }
                    }
                    add_rows(&rows, &mut num[a][..w]);
                    add_rows(&sums, &mut den[a][..w]);
                }
                for &(a, b) in sync.runs {
                    let (mut n, mut d) = (num[a], den[a]);
                    for i in a + 1..b {
                        add(&num[i][..w], &mut n[..w]);
                        add(&den[i][..w], &mut d[..w]);
                    }
                    best.update(&n[..w], &d[..w], lag);
                    if lag.abs() <= NEAR {
                        near.update(&n[..w], &d[..w], lag);
                    }
                }
            }
            for k in 0..n {
                let (sync, lag) = best.get(k, others);
                let (sync_near, lag_near) = near.get(k, others);
                out.push(Peak {
                    sync,
                    lag,
                    sync_near,
                    lag_near,
                });
            }
        }
        out
    }
}

/// A block's largest ratios of `n` (the sync tones' power) to `d - n`
/// (the other tones'), as fractions: no division per lag.
struct Best {
    n: [f32; BLOCK],
    d: [f32; BLOCK],
    lag: [i32; BLOCK],
}

impl Best {
    fn new() -> Self {
        Best {
            n: [0.0; BLOCK],
            d: [1.0; BLOCK],
            lag: [0; BLOCK],
        }
    }

    fn update(&mut self, n: &[f32], d: &[f32], lag: i32) {
        assert!(n.len() == d.len() && n.len() <= BLOCK);
        assert!(n.len() >= 4 && n.len().is_multiple_of(4));
        #[cfg(target_arch = "arm")]
        // SAFETY: n.len() elements or more in each, a multiple of 4 (> 0)
        unsafe {
            neon::update(
                n.as_ptr(),
                d.as_ptr(),
                self.n.as_mut_ptr(),
                self.d.as_mut_ptr(),
                self.lag.as_mut_ptr(),
                lag,
                n.len() / 4,
            );
        }
        #[cfg(not(target_arch = "arm"))]
        for (k, (&n, &d)) in n.iter().zip(d).enumerate() {
            let d = d - n;
            if d > 0.0 && n * self.d[k] > self.n[k] * d {
                (self.n[k], self.d[k], self.lag[k]) = (n, d, lag);
            }
        }
    }

    /// Bin `k`'s ratio of the sync tones' power to an other tone's mean.
    fn get(&self, k: usize, others: f32) -> (f32, i32) {
        (self.n[k] / (self.d[k] / others), self.lag[k])
    }
}

/// `out` = the squared magnitudes of `x`, scaled.
fn power(x: &[C32], scale: f32, out: &mut [f32]) {
    assert!(x.len() == out.len() && x.len().is_multiple_of(8));
    #[cfg(target_arch = "arm")]
    // SAFETY: x.len() elements in each, a multiple of 8
    unsafe {
        if !x.is_empty() {
            neon::power(x.as_ptr(), scale, out.as_mut_ptr(), x.len() / 8);
        }
    }
    #[cfg(not(target_arch = "arm"))]
    for (o, v) in out.iter_mut().zip(x) {
        *o = v.norm_sqr() * scale;
    }
}

/// `out[i]` = the sum of `row[i + 2 t]` over the first `T` tones.
fn tone_sum<const T: usize>(row: &[f32], out: &mut [f32]) {
    // (a tone's row: the same row from its bin on)
    let rows = std::array::from_fn(|t| &row[2 * t..]);
    add_rows::<T>(&rows, out);
}

/// `out[i]` = the sum of the rows' i-th elements.
fn add_rows<const S: usize>(rows: &[&[f32]; S], out: &mut [f32]) {
    let n = out.len();
    assert!(n > 0 && n.is_multiple_of(8) && rows.iter().all(|r| r.len() >= n));
    #[cfg(target_arch = "arm")]
    // SAFETY: n elements or more in each row and in out, a multiple of 8;
    // S pointers
    unsafe {
        let p = rows.map(|r| r.as_ptr());
        match S {
            7 => return neon::add7(p.as_ptr(), out.as_mut_ptr(), n / 8),
            4 => return neon::add4(p.as_ptr(), out.as_mut_ptr(), n / 8),
            _ => {}
        }
    }
    out.copy_from_slice(&rows[0][..n]);
    for r in &rows[1..] {
        for (o, v) in out.iter_mut().zip(*r) {
            *o += v;
        }
    }
}

/// `out += x`.
fn add(x: &[f32], out: &mut [f32]) {
    assert!(x.len() == out.len() && x.len().is_multiple_of(8) && !x.is_empty());
    #[cfg(target_arch = "arm")]
    // SAFETY: the same number of elements in both, a multiple of 8 (> 0)
    unsafe {
        neon::add(x.as_ptr(), out.as_mut_ptr(), x.len() / 8);
    }
    #[cfg(not(target_arch = "arm"))]
    for (o, v) in out.iter_mut().zip(x) {
        *o += v;
    }
}

/// The inner loops, eight bins at a time in d0-d15 (so nothing needs
/// saving that the compiler can't be told about).
#[cfg(target_arch = "arm")]
mod neon {
    use num_complex::Complex32 as C32;
    use std::arch::asm;

    /// # Safety
    /// x and o hold 8 c elements, c > 0.
    pub unsafe fn power(x: *const C32, scale: f32, o: *mut f32, c: usize) {
        unsafe {
            asm!(
                ".fpu neon",
                "vdup.32 q7, {s}",
                "2:",
                "vld2.32 {{d0-d3}}, [{x}]!",
                "vld2.32 {{d4-d7}}, [{x}]!",
                "vmul.f32 q4, q0, q0",
                "vmul.f32 q5, q2, q2",
                "vmla.f32 q4, q1, q1",
                "vmla.f32 q5, q3, q3",
                "vmul.f32 q4, q4, q7",
                "vmul.f32 q5, q5, q7",
                "vst1.32 {{d8-d11}}, [{o}]!",
                "subs {c}, {c}, #1",
                "bne 2b",
                s = in(reg) scale.to_bits(),
                x = inout(reg) x => _,
                o = inout(reg) o => _,
                c = inout(reg) c => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d14") _, out("d15") _,
            );
        }
    }

    /// # Safety
    /// Seven rows of 8 c elements, o as many, c > 0.
    pub unsafe fn add7(rows: *const *const f32, o: *mut f32, c: usize) {
        unsafe {
            asm!(
                ".fpu neon",
                "2:",
                "pld [{a}, #64]",
                "pld [{b}, #64]",
                "pld [{d}, #64]",
                "pld [{e}, #64]",
                "pld [{f}, #64]",
                "pld [{g}, #64]",
                "pld [{h}, #64]",
                "vld1.32 {{d0-d3}}, [{a}]!",
                "vld1.32 {{d4-d7}}, [{b}]!",
                "vadd.f32 q0, q0, q2",
                "vadd.f32 q1, q1, q3",
                "vld1.32 {{d8-d11}}, [{d}]!",
                "vadd.f32 q0, q0, q4",
                "vadd.f32 q1, q1, q5",
                "vld1.32 {{d4-d7}}, [{e}]!",
                "vadd.f32 q0, q0, q2",
                "vadd.f32 q1, q1, q3",
                "vld1.32 {{d8-d11}}, [{f}]!",
                "vadd.f32 q0, q0, q4",
                "vadd.f32 q1, q1, q5",
                "vld1.32 {{d4-d7}}, [{g}]!",
                "vadd.f32 q0, q0, q2",
                "vadd.f32 q1, q1, q3",
                "vld1.32 {{d8-d11}}, [{h}]!",
                "vadd.f32 q0, q0, q4",
                "vadd.f32 q1, q1, q5",
                "vst1.32 {{d0-d3}}, [{o}]!",
                "subs {c}, {c}, #1",
                "bne 2b",
                a = inout(reg) *rows => _,
                b = inout(reg) *rows.add(1) => _,
                d = inout(reg) *rows.add(2) => _,
                e = inout(reg) *rows.add(3) => _,
                f = inout(reg) *rows.add(4) => _,
                g = inout(reg) *rows.add(5) => _,
                h = inout(reg) *rows.add(6) => _,
                o = inout(reg) o => _,
                c = inout(reg) c => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
            );
        }
    }

    /// # Safety
    /// Four rows of 8 c elements, o as many, c > 0.
    pub unsafe fn add4(rows: *const *const f32, o: *mut f32, c: usize) {
        unsafe {
            asm!(
                ".fpu neon",
                "2:",
                "pld [{a}, #64]",
                "pld [{b}, #64]",
                "pld [{d}, #64]",
                "pld [{e}, #64]",
                "vld1.32 {{d0-d3}}, [{a}]!",
                "vld1.32 {{d4-d7}}, [{b}]!",
                "vadd.f32 q0, q0, q2",
                "vadd.f32 q1, q1, q3",
                "vld1.32 {{d8-d11}}, [{d}]!",
                "vadd.f32 q0, q0, q4",
                "vadd.f32 q1, q1, q5",
                "vld1.32 {{d4-d7}}, [{e}]!",
                "vadd.f32 q0, q0, q2",
                "vadd.f32 q1, q1, q3",
                "vst1.32 {{d0-d3}}, [{o}]!",
                "subs {c}, {c}, #1",
                "bne 2b",
                a = inout(reg) *rows => _,
                b = inout(reg) *rows.add(1) => _,
                d = inout(reg) *rows.add(2) => _,
                e = inout(reg) *rows.add(3) => _,
                o = inout(reg) o => _,
                c = inout(reg) c => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
            );
        }
    }

    /// # Safety
    /// x and o hold 8 c elements, c > 0.
    pub unsafe fn add(x: *const f32, o: *mut f32, c: usize) {
        unsafe {
            asm!(
                ".fpu neon",
                "2:",
                "vld1.32 {{d0-d3}}, [{x}]!",
                "vld1.32 {{d4-d7}}, [{o}]",
                "vadd.f32 q2, q2, q0",
                "vadd.f32 q3, q3, q1",
                "vst1.32 {{d4-d7}}, [{o}]!",
                "subs {c}, {c}, #1",
                "bne 2b",
                x = inout(reg) x => _,
                o = inout(reg) o => _,
                c = inout(reg) c => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
            );
        }
    }

    /// `Best::update`.
    ///
    /// # Safety
    /// 4 c elements in each, c > 0.
    pub unsafe fn update(
        n: *const f32,
        d: *const f32,
        bn: *mut f32,
        bd: *mut f32,
        bl: *mut i32,
        lag: i32,
        c: usize,
    ) {
        unsafe {
            asm!(
                ".fpu neon",
                "vdup.32 q7, {lag}",
                "2:",
                "vld1.32 {{d0-d1}}, [{n}]!",
                "vld1.32 {{d2-d3}}, [{d}]!",
                "vld1.32 {{d4-d5}}, [{bn}]",
                "vsub.f32 q1, q1, q0",
                "vld1.32 {{d6-d7}}, [{bd}]",
                "vld1.32 {{d12-d13}}, [{bl}]",
                "vmul.f32 q4, q0, q3",
                "vmul.f32 q5, q2, q1",
                "vcgt.f32 q4, q4, q5",
                "vcgt.f32 q5, q1, #0",
                "vand q4, q4, q5",
                "vbit q2, q0, q4",
                "vbit q3, q1, q4",
                "vbit q6, q7, q4",
                "vst1.32 {{d4-d5}}, [{bn}]!",
                "vst1.32 {{d6-d7}}, [{bd}]!",
                "vst1.32 {{d12-d13}}, [{bl}]!",
                "subs {c}, {c}, #1",
                "bne 2b",
                n = inout(reg) n => _,
                d = inout(reg) d => _,
                bn = inout(reg) bn => _,
                bd = inout(reg) bd => _,
                bl = inout(reg) bl => _,
                lag = in(reg) lag,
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

    /// The search against its definition, on noise with a signal, at the
    /// edges of the slot too.
    #[test]
    fn finds_the_largest_ratio() {
        fn check<const A: usize, const S: usize, const T: usize>(sync: &Sync<A, S>) {
            let (steps, bins) = (150, 232);
            let mut r = 1u32;
            let mut g = Spectrogram {
                steps,
                bins,
                ..Default::default()
            };
            g.s = (0..steps * bins)
                .map(|_| {
                    r = r.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    0.01 + (r >> 8) as f32 / (1 << 24) as f32
                })
                .collect();
            let (from, to) = (9, 9 + 201);
            let got = Search::default().peaks::<A, S, T>(&g, sync, from, to);
            assert_eq!(got.len(), to - from);
            for (k, p) in got.iter().enumerate() {
                let score = |lag: i32| {
                    let mut best = 0f64;
                    for &(a, b) in sync.runs {
                        let (mut n, mut d) = (0f64, 0f64);
                        for i in a..b {
                            for (q, &t) in sync.tones[i].iter().enumerate() {
                                let j = sync.start + lag + 4 * (sync.at[i] + q) as i32;
                                if (0..steps as i32).contains(&j) {
                                    let row = &g.row(j as usize)[from + k..];
                                    n += row[2 * t as usize] as f64;
                                    d += (0..T).map(|t| row[2 * t] as f64).sum::<f64>();
                                }
                            }
                        }
                        if d > n {
                            best = best.max(n / ((d - n) / (T - 1) as f64));
                        }
                    }
                    best
                };
                let want = (-sync.max_lag..=sync.max_lag)
                    .map(score)
                    .fold(0.0, f64::max);
                let near = (-NEAR..=NEAR).map(score).fold(0.0, f64::max);
                for (got, lag, want) in [(p.sync, p.lag, want), (p.sync_near, p.lag_near, near)] {
                    assert!((got as f64 - want).abs() < 1e-5 * want, "{k}: {got} {want}");
                    assert!((score(lag) - want).abs() < 1e-5 * want, "{k}: lag {lag}");
                }
            }
        }
        check::<3, 7, 7>(&Sync {
            at: [0, 12, 24],
            tones: [[3, 1, 4, 0, 6, 5, 2]; 3],
            runs: &[(0, 3), (1, 3)],
            start: 12,
            max_lag: 40,
        });
        check::<4, 4, 4>(&Sync {
            at: [0, 9, 18, 27],
            tones: [[0, 1, 3, 2], [1, 0, 2, 3], [2, 3, 1, 0], [3, 2, 0, 1]],
            runs: &[(0, 4), (0, 3), (1, 4)],
            start: 14,
            max_lag: 25,
        });
    }

    #[test]
    fn powers_are_scaled_by_a_power_of_two() {
        let z: Vec<C32> = (0..200).map(|k| C32::new(3e4, k as f32 * 100.0)).collect();
        let mut g = Spectrogram::default();
        g.take(&z, &Padded::new(32), 16, 4, 40, 24);
        let mut frame = vec![C32::default(); 32];
        Padded::new(32).run(&z[40..56], &mut frame, &mut vec![]);
        let k = g.row(10)[0] / frame[0].norm_sqr();
        assert!(k > 0.0 && k.to_bits() << 9 == 0, "{k}");
        for (a, b) in g.row(10).iter().zip(&frame) {
            assert_eq!(*a, b.norm_sqr() * k);
        }
        // silence
        g.take(&[C32::default(); 200], &Padded::new(32), 16, 4, 40, 24);
        assert!(g.s.iter().all(|&v| v == 0.0));
    }
}
