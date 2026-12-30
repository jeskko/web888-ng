// SPDX-License-Identifier: GPL-3.0-or-later
//! The coarse search FT8 and FT4 share: a slot's spectrogram, and for
//! every frequency bin the start time where the Costas arrays stand out
//! most.
//!
//! A quiet band's slot is almost nothing else, so on 32-bit ARM its inner
//! loops are NEON code (`mod neon`; inline assembly for the reasons given
//! in `web888-fft`), four bins at a time. Elsewhere the same steps in
//! plain Rust.

use crate::realfft::pairs;
use num_complex::Complex32 as C32;
use web888_fft::Padded;

/// Bins per block: a block goes through all the lags before the next, so
/// that its rows stay in the A9's caches. A multiple of 8.
const BLOCK: usize = 64;
/// Lags (either side) of the peak near the nominal start, looked for next
/// to the one of all lags.
pub(crate) const NEAR: i32 = 10;
/// What to look for: `A` Costas arrays of `S` symbols.
pub(crate) struct Sync<const A: usize, const S: usize> {
    /// Each array's first symbol and its tones.
    pub at: [usize; A],
    pub tones: [[u8; S]; A],
    /// The runs of arrays (first, past the last) a signal may show: all
    /// of them, or fewer for one partly outside the slot.
    pub runs: &'static [(usize, usize)],
    /// The nominal start, a step: lags count from it.
    pub start: i32,
}

/// A bin's best lag, and its score.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Peak {
    pub sync: f32,
    pub lag: i32,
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
        let scale = scale_for(z.iter().map(|v| v.norm_sqr()).sum(), z.len(), len);
        for (j, row) in self.s.chunks_exact_mut(bins).enumerate() {
            fft.run(&z[j * step..][..len], &mut self.frame, &mut self.scratch);
            power(&self.frame[..bins], scale, row);
        }
    }

    /// The same of real samples, without a trip through their spectrum:
    /// frames of `fft.len()` samples of `x`, one every `step`, as many as
    /// fit.
    pub fn take_real(&mut self, x: &[f32], fft: &RealFrames, step: usize, bins: usize) {
        let len = fft.len();
        let steps = (x.len() + step).saturating_sub(len) / step;
        (self.steps, self.bins) = (steps, bins);
        self.s.resize(steps * bins, 0.0);
        self.frame.resize(len + 1, C32::default());
        let scale = scale_for(x.iter().map(|v| v * v).sum(), x.len(), len);
        for (j, row) in self.s.chunks_exact_mut(bins).enumerate() {
            let x = &x[j * step..][..len];
            fft.power(x, scale, &mut self.frame, &mut self.scratch, row);
        }
    }

    pub fn row(&self, j: usize) -> &[f32] {
        &self.s[j * self.bins..][..self.bins]
    }
}

/// A power of two that brings the powers of frames of `len` samples near
/// 1, from the energy of `n` samples: the lag search multiplies them, and a
/// slot of loud audio would overflow.
fn scale_for(energy: f32, n: usize, len: usize) -> f32 {
    let e = (energy / n as f32 * len as f32).to_bits() >> 23;
    if (1..254).contains(&e) {
        f32::from_bits((254 - e) << 23)
    } else {
        1.0
    }
}

/// Power spectra of frames of real samples, padded to twice their length.
pub(crate) struct RealFrames {
    /// Of the samples in pairs.
    fft: Padded,
    /// exp(-j 2 pi k / 2 len), k < len.
    tw: Vec<C32>,
}

impl RealFrames {
    /// Of `len` samples, an even number.
    pub fn new(len: usize) -> Self {
        assert!(len.is_multiple_of(2));
        let tw = (0..len)
            .map(|k| {
                let a = -std::f64::consts::PI * k as f64 / len as f64;
                C32::new(a.cos() as f32, a.sin() as f32)
            })
            .collect();
        RealFrames {
            fft: Padded::new(len),
            tw,
        }
    }

    fn len(&self) -> usize {
        self.tw.len()
    }

    /// `out` = the scaled power in the first bins (a multiple of 8, at most
    /// len) of the 2 len there are, of `x`; `z` holds len + 1.
    fn power(&self, x: &[f32], scale: f32, z: &mut [C32], scratch: &mut Vec<C32>, out: &mut [f32]) {
        let n = self.len();
        assert!(x.len() == n && z.len() == n + 1);
        assert!(out.len() <= n && out.len().is_multiple_of(8));
        self.fft.run(pairs(x), &mut z[..n], scratch);
        z[n] = z[0];
        // (the 1/2 of the two halves, squared)
        let scale = scale / 4.0;
        #[cfg(target_arch = "arm")]
        // SAFETY: from z and tw the first out.len() (<= n) are read, from z
        // also z[n - k] for those k, all within its n + 1; out.len() is a
        // multiple of 4
        unsafe {
            if !out.is_empty() {
                let last = z.as_ptr().add(n - 3);
                let c = out.len() / 4;
                neon::real_power(
                    z.as_ptr(),
                    last,
                    self.tw.as_ptr(),
                    scale,
                    out.as_mut_ptr(),
                    c,
                );
            }
        }
        #[cfg(not(target_arch = "arm"))]
        for (k, (o, tw)) in out.iter_mut().zip(&self.tw).enumerate() {
            // ((a + b*) - i tw (a - b*)) / 2
            let (a, b) = (z[k], z[n - k]);
            let s = C32::new(a.re + b.re, a.im - b.im);
            let d = C32::new(a.im + b.im, b.re - a.re);
            *o = (s + d * tw).norm_sqr() * scale;
        }
    }
}

/// The search's working arrays, kept from slot to slot.
#[derive(Default)]
pub(crate) struct Search {
    /// Per step, a block's sums over the tones, then over the tones of an
    /// array that starts there (see `ArraySums`).
    sums: Vec<f32>,
}

/// Every step's power in all tones of the `S` symbols from it on: what an
/// array's sync tones are compared with, the same for each of the arrays
/// and lags that has a symbol 0 there. Filled as the lags get to it, so
/// that what is in use stays in the cache.
struct ArraySums<'a, const S: usize, const T: usize> {
    g: &'a Spectrogram,
    /// The block's first bin, and its bins.
    c0: usize,
    w: usize,
    /// Rows of BLOCK, the first for an array of which one symbol is in the
    /// slot: `[..next]` are array sums, `[next..next + BEFORE]` tone sums.
    rows: &'a mut [[f32; BLOCK]],
    next: usize,
}

impl<'a, const S: usize, const T: usize> ArraySums<'a, S, T> {
    /// Steps from an array's first symbol to its last.
    const BEFORE: usize = 4 * (S - 1);

    fn new(g: &'a Spectrogram, c0: usize, w: usize, buf: &'a mut Vec<f32>) -> Self {
        buf.resize((g.steps + 2 * Self::BEFORE) * BLOCK, 0.0);
        let rows = buf.as_chunks_mut::<BLOCK>().0;
        rows[..Self::BEFORE].fill([0.0; BLOCK]);
        ArraySums {
            g,
            c0,
            w,
            rows,
            next: 0,
        }
    }

    /// Make the sums of the arrays whose first symbol is at step `j` or
    /// before.
    fn fill(&mut self, j: i32) {
        let end = self.g.steps + Self::BEFORE;
        let upto = ((j + 1 + Self::BEFORE as i32).max(0) as usize).min(end);
        while self.next < upto {
            let k = self.next;
            let last = &mut self.rows[k + Self::BEFORE];
            if k < self.g.steps {
                tone_sum::<T>(&self.g.row(k)[self.c0..], &mut last[..self.w]);
            } else {
                last.fill(0.0);
            }
            let mut sum = [0f32; BLOCK];
            let symbols: [&[f32]; S] = std::array::from_fn(|s| &self.rows[k + 4 * s][..]);
            add_rows(&symbols, &mut sum[..self.w]);
            self.rows[k] = sum;
            self.next += 1;
        }
    }

    /// The sums of an array whose first symbol is at step `j`, filled
    /// before; `None` for one wholly outside the slot.
    fn at(&self, j: i32) -> Option<&[f32]> {
        let i = usize::try_from(j + Self::BEFORE as i32).ok()?;
        self.rows[..self.next].get(i).map(|r| &r[..])
    }
}

impl Search {
    /// Per span of lags (first, last), for bins `from..to`: where in it the
    /// sync tones' power over that of the other tones is largest, of `T`
    /// tones in all. The spectrogram needs the tones' bins, and 7 to spare.
    pub fn peaks<const A: usize, const S: usize, const T: usize>(
        &mut self,
        g: &Spectrogram,
        sync: &Sync<A, S>,
        spans: &[(i32, i32)],
        from: usize,
        to: usize,
    ) -> Vec<Vec<Peak>> {
        let others = (T - 1) as f32;
        let mut out = vec![Vec::with_capacity(to - from); spans.len()];
        let first = spans.iter().map(|s| s.0).min().unwrap_or(0);
        let last = spans.iter().map(|s| s.1).max().unwrap_or(-1);
        let zero = [0f32; BLOCK];
        let mut best: Vec<Best> = vec![];
        for c0 in (from..to).step_by(BLOCK) {
            let n = BLOCK.min(to - c0);
            let w = n.next_multiple_of(8);
            let mut sums = ArraySums::<S, T>::new(g, c0, w, &mut self.sums);
            best.clear();
            best.resize_with(spans.len(), Best::new);
            let mut num = [[0f32; BLOCK]; A];
            let (mut nsum, mut dsum) = ([0f32; BLOCK], [0f32; BLOCK]);
            for lag in first..=last {
                sums.fill(sync.start + lag + 4 * sync.at[A - 1] as i32);
                let mut den: [&[f32]; A] = [&zero; A];
                for a in 0..A {
                    let start = sync.start + lag + 4 * sync.at[a] as i32;
                    let mut rows: [&[f32]; S] = [&zero; S];
                    for (k, row) in rows.iter_mut().enumerate() {
                        let j = start + 4 * k as i32;
                        if j >= 0 && (j as usize) < g.steps {
                            *row = &g.row(j as usize)[c0 + 2 * sync.tones[a][k] as usize..];
                        }
                    }
                    add_rows(&rows, &mut num[a][..w]);
                    den[a] = sums.at(start).unwrap_or(&zero);
                }
                for &(a, b) in sync.runs {
                    let (n, d) = (&mut nsum, &mut dsum);
                    if b - a == 4 {
                        add_rows::<4>(&std::array::from_fn(|i| &num[a + i][..]), &mut n[..w]);
                        add_rows::<4>(&std::array::from_fn(|i| den[a + i]), &mut d[..w]);
                    } else {
                        n[..w].copy_from_slice(&num[a][..w]);
                        d[..w].copy_from_slice(&den[a][..w]);
                        for i in a + 1..b {
                            add(&num[i][..w], &mut n[..w]);
                            add(&den[i][..w], &mut d[..w]);
                        }
                    }
                    for (best, span) in best.iter_mut().zip(spans) {
                        if (span.0..=span.1).contains(&lag) {
                            best.update(&n[..w], &d[..w], lag);
                        }
                    }
                }
            }
            for (out, best) in out.iter_mut().zip(&best) {
                out.extend((0..n).map(|k| {
                    let (sync, lag) = best.get(k, others);
                    Peak { sync, lag }
                }));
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

    /// Of a real signal's DFT, from the DFT z of its samples in pairs:
    /// |(z[k] + z[n - k]*) - i w^k (z[k] - z[n - k]*)|^2 s, k < 4 c.
    ///
    /// # Safety
    /// z and tw hold 4 c elements, `last` points at z[n - 3] and the
    /// elements from z[n - 4 c + 1] to z[n] can be read; o holds 4 c; c > 0.
    pub unsafe fn real_power(
        z: *const C32,
        last: *const C32,
        tw: *const C32,
        scale: f32,
        o: *mut f32,
        c: usize,
    ) {
        unsafe {
            asm!(
                ".fpu neon",
                "2:",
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
                "vdup.32 q3, {s}",
                "vmla.f32 q4, q6, q0",
                "vmla.f32 q5, q6, q1",
                "vmls.f32 q4, q7, q1",
                "vmla.f32 q5, q7, q0",
                "vmul.f32 q2, q4, q4",
                "vmla.f32 q2, q5, q5",
                "vmul.f32 q2, q2, q3",
                "vst1.32 {{d4-d5}}, [{o}]!",
                "subs {c}, {c}, #1",
                "bne 2b",
                back = in(reg) -32,
                s = in(reg) scale.to_bits(),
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
        fn check<const A: usize, const S: usize, const T: usize>(
            sync: &Sync<A, S>,
            spans: &[(i32, i32)],
        ) {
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
            // (twice: the second on what the first left in the arrays)
            let mut search = Search::default();
            search.peaks::<A, S, T>(&g, sync, &[(0, 3)], from, to);
            let got = search.peaks::<A, S, T>(&g, sync, spans, from, to);
            assert_eq!(got.len(), spans.len());
            for (k, (span, p)) in spans.iter().zip(&got).flat_map(|(s, g)| {
                assert_eq!(g.len(), to - from);
                g.iter().enumerate().map(move |(k, p)| (k, (s, p)))
            }) {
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
                let want = (span.0..=span.1).map(score).fold(0.0, f64::max);
                let got = p.sync as f64;
                assert!((got - want).abs() < 1e-5 * want, "{k}: {got} {want}");
                assert!((score(p.lag) - want).abs() < 1e-5 * want, "{k}: {p:?}");
            }
        }
        let sync = Sync {
            at: [0, 12, 24],
            tones: [[3, 1, 4, 0, 6, 5, 2]; 3],
            runs: &[(0, 3), (1, 3)],
            start: 12,
        };
        check::<3, 7, 7>(&sync, &[(-40, 40), (-10, 10)]);
        let sync = Sync {
            at: [0, 9, 18, 27],
            tones: [[0, 1, 3, 2], [1, 0, 2, 3], [2, 3, 1, 0], [3, 2, 0, 1]],
            runs: &[(0, 4), (0, 3), (1, 4)],
            start: 14,
        };
        check::<4, 4, 4>(&sync, &[(-25, 25), (-10, 10)]);
        // one after the other, past both ends
        check::<4, 4, 4>(&sync, &[(-150, -20), (-25, 30), (25, 150)]);
    }

    #[test]
    fn real_frames_have_their_spectrum() {
        let x: Vec<f32> = (0..700).map(|k| ((k * k) % 97) as f32 - 40.0).collect();
        let (len, step, bins) = (48, 12, 40);
        let mut g = Spectrogram::default();
        g.take_real(&x, &RealFrames::new(len), step, bins);
        assert_eq!(g.steps, (700 - 48) / 12 + 1);
        let mut scale = None;
        for j in [0, 1, 17, g.steps - 1] {
            for (k, &p) in g.row(j).iter().enumerate() {
                let sum: num_complex::Complex64 = x[j * step..][..len]
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        let a = -std::f64::consts::PI * (i * k) as f64 / len as f64;
                        v as f64 * num_complex::Complex64::new(a.cos(), a.sin())
                    })
                    .sum();
                let want = sum.norm_sqr();
                let s = *scale.get_or_insert(2f64.powi((p as f64 / want).log2().round() as i32));
                let all = 1e4 * len as f64;
                assert!(
                    (p as f64 / s - want).abs() < 1e-5 * all,
                    "{j} {k}: {p} {want}"
                );
            }
        }
        // too short for one
        g.take_real(&x[..47], &RealFrames::new(len), step, bins);
        assert_eq!((g.steps, g.s.len()), (0, 0));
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
