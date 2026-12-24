// SPDX-License-Identifier: GPL-3.0-or-later
//! FFT plans for the server. On 32-bit ARM, sizes 2^a 3^b 5^c with a >= 2
//! (16, 512, 3200, 5000, 45000, ...) run a mixed-radix Stockham FFT whose
//! butterflies are NEON code, four at a time (rustfft has no NEON path on
//! ARMv7; its scalar VFP code was about a third of the FT8 decoder's time
//! on the unit's Cortex-A9). Other sizes and other targets use rustfft.
//! Results are those of a DFT to float rounding, not rustfft's bit for
//! bit.
//!
//! The NEON code is inline assembly with the `.fpu neon` directive: the
//! armv7 target leaves NEON off for the compiler, and Rust's ARM NEON
//! intrinsics are unstable. It uses d0-d31 (q0-q15): d0-d15 are declared
//! clobbered; d16-d31 can't be named on a target without them for the
//! compiler (the armv7 musl target), and a target with NEON on (the OS
//! image's, cortexa9 NEON) may keep values there, so each call saves and
//! restores them on the stack.
//!
//! The algorithm (Stockham: radix-4 stages, a radix-2 stage when the power
//! of two is odd, then radix 5s and 3s): with `ns` the length of the
//! transforms built so far, stage input
//! `x` and output `y`, for each j < n/r with k = j mod ns:
//! `v[q] = x[j + q n/r] w^(q k)` (w = e^(-+2 pi i / (ns r))), an r-point
//! DFT of `v`, and `y[(j / ns) ns r + k + q ns] = v'[q]`. Four consecutive
//! j share a group, so loads, twiddles and stores are contiguous, except
//! the first stage (ns = 1), whose outputs interleave and are shuffled in
//! registers.

use num_complex::Complex32 as C32;
use rustfft::{Fft, FftDirection, FftPlanner, Length};
use std::sync::{Arc, Mutex, OnceLock};

/// A plan for `n` points, forward or inverse, unnormalised (rustfft's
/// convention).
///
/// `WEB888_FFT=stockham` takes the Stockham code elsewhere too (its scalar
/// form, the same operations in the same order as the NEON code): for
/// scoring the decoders with it on a desktop.
pub fn plan(n: usize, inverse: bool) -> Arc<dyn Fft<f32>> {
    if stockham_wanted() && Stockham::fits(n) {
        return Arc::new(Stockham::new(n, inverse));
    }
    static PLANNER: OnceLock<Mutex<FftPlanner<f32>>> = OnceLock::new();
    let mut p = PLANNER
        .get_or_init(|| Mutex::new(FftPlanner::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if inverse {
        p.plan_fft_inverse(n)
    } else {
        p.plan_fft_forward(n)
    }
}

/// Tell the cache `p` is wanted soon (any address will do; nothing on
/// other targets than 32-bit ARM).
#[inline(always)]
pub fn prefetch<T>(p: *const T) {
    // SAFETY: a hint; it never faults
    #[cfg(target_arch = "arm")]
    unsafe {
        std::arch::asm!("pld [{}]", in(reg) p, options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "arm"))]
    let _ = p;
}

/// `x[k] *= h[k]`: a filter on a spectrum.
pub fn mul_assign(x: &mut [C32], h: &[C32]) {
    assert_eq!(x.len(), h.len());
    #[cfg(target_arch = "arm")]
    let done = {
        let fours = x.len() / 4;
        if fours > 0 {
            // SAFETY: 4 * `fours` values of each are there
            unsafe { mul_neon(x.as_mut_ptr(), h.as_ptr(), fours) };
        }
        4 * fours
    };
    #[cfg(not(target_arch = "arm"))]
    let done = 0;
    for (x, h) in x[done..].iter_mut().zip(&h[done..]) {
        *x *= h;
    }
}

/// Four products a turn; d0-d15 only, so nothing to save.
///
/// # Safety
/// `x` and `h` hold 4 `fours` values, `fours` > 0.
#[cfg(target_arch = "arm")]
unsafe fn mul_neon(x: *mut C32, h: *const C32, fours: usize) {
    unsafe {
        std::arch::asm!(
            ".fpu neon",
            "2:",
            "vld2.32 {{d0-d3}}, [{x}]",
            "vld2.32 {{d4-d7}}, [{h}]!",
            "vmul.f32 q4, q0, q2",
            "vmul.f32 q5, q0, q3",
            "vmls.f32 q4, q1, q3",
            "vmla.f32 q5, q1, q2",
            "vst2.32 {{d8-d11}}, [{x}]!",
            "subs {c}, {c}, #1",
            "bne 2b",
            c = inout(reg) fours => _,
            x = inout(reg) x => _,
            h = inout(reg) h => _,
            out("d0") _, out("d1") _, out("d2") _, out("d3") _,
            out("d4") _, out("d5") _, out("d6") _, out("d7") _,
            out("d8") _, out("d9") _, out("d10") _, out("d11") _,
            options(nostack),
        );
    }
}

fn stockham_wanted() -> bool {
    static FORCE: OnceLock<bool> = OnceLock::new();
    cfg!(target_arch = "arm")
        || *FORCE.get_or_init(|| std::env::var("WEB888_FFT").is_ok_and(|v| v == "stockham"))
}

struct Stage {
    /// Transform length before the stage.
    ns: usize,
    radix: usize,
    /// Per 4 k: w^k re, w^k im, w^2k re, w^2k im, ... up to w^((r-1)k)
    /// (4 each). Empty for ns = 1.
    tw: Vec<f32>,
}

/// The mixed-radix Stockham FFT (NEON butterflies on ARM, the same steps
/// in scalar code elsewhere: the tests check the algorithm on any
/// machine).
pub struct Stockham {
    n: usize,
    inverse: bool,
    stages: Vec<Stage>,
}

impl Stockham {
    /// Sizes it takes: 2^a 3^b 5^c with a >= 2, from 16 up.
    pub fn fits(n: usize) -> bool {
        let mut m = n;
        for f in [3, 5] {
            while m > 0 && m.is_multiple_of(f) {
                m /= f;
            }
        }
        n >= 16 && m >= 4 && m.is_power_of_two()
    }

    pub fn new(n: usize, inverse: bool) -> Self {
        assert!(Self::fits(n), "{n} points");
        let sign = if inverse { 1.0 } else { -1.0 };
        // the radices: 4 first (its stage takes ns = 1), 4s, a 2, 5s, 3s;
        // every later stage then has ns a multiple of 4
        let twos = 1usize << n.trailing_zeros();
        let mut radices = vec![4];
        let mut t = twos / 4;
        while t >= 4 {
            radices.push(4);
            t /= 4;
        }
        if t == 2 {
            radices.push(2);
        }
        let mut odd = n / twos;
        while odd.is_multiple_of(5) {
            radices.push(5);
            odd /= 5;
        }
        while odd.is_multiple_of(3) {
            radices.push(3);
            odd /= 3;
        }
        debug_assert_eq!(odd, 1);
        let mut stages = vec![];
        let mut ns = 1;
        for r in radices {
            let mut tw = vec![];
            if ns > 1 {
                for k0 in (0..ns).step_by(4) {
                    for q in 1..r {
                        let w = |k: usize| {
                            let a = sign * 2.0 * std::f64::consts::PI * (q * k) as f64
                                / (r * ns) as f64;
                            (a.cos() as f32, a.sin() as f32)
                        };
                        tw.extend((k0..k0 + 4).map(|k| w(k).0));
                        tw.extend((k0..k0 + 4).map(|k| w(k).1));
                    }
                }
            }
            stages.push(Stage { ns, radix: r, tw });
            ns *= r;
        }
        Stockham { n, inverse, stages }
    }

    /// One transform of `x` (n points), `t` the other buffer. Leaves the
    /// result in `x`.
    fn run(&self, x: &mut [C32], t: &mut [C32]) {
        let n = self.n;
        debug_assert!(x.len() == n && t.len() >= n);
        let t = &mut t[..n];
        self.stages_from(0, x, t, true);
    }

    /// The stages from `from` on, their input in `x` or in `t`. Leaves the
    /// result in `x`.
    fn stages_from(&self, from: usize, x: &mut [C32], t: &mut [C32], mut in_x: bool) {
        for s in &self.stages[from..] {
            let (src, dst): (&[C32], &mut [C32]) =
                if in_x { (&*x, &mut *t) } else { (&*t, &mut *x) };
            match (s.radix, s.ns) {
                (4, 1) => first4(src, dst, self.inverse),
                (4, _) => stage4(src, dst, s, self.inverse),
                (2, _) => stage2(src, dst, s),
                (5, _) => stage5(src, dst, s, self.inverse),
                _ => stage3(src, dst, s, self.inverse),
            }
            in_x = !in_x;
        }
        if !in_x {
            x.copy_from_slice(t);
        }
    }
}

/// Forward transforms of frames zero-padded to twice their length: the
/// first stage knows the zeros, and nothing is copied.
pub struct Padded {
    n: usize,
    fft: PaddedFft,
}

enum PaddedFft {
    Stockham(Stockham),
    Other(Arc<dyn Fft<f32>>),
}

impl Padded {
    /// For frames of `n / 2` points.
    pub fn new(n: usize) -> Self {
        assert!(n.is_multiple_of(2));
        let fft = if stockham_wanted() && Stockham::fits(n) {
            PaddedFft::Stockham(Stockham::new(n, false))
        } else {
            PaddedFft::Other(plan(n, false))
        };
        Padded { n, fft }
    }

    /// `out` = the n-point DFT of `x` (n / 2 points) and as many zeros.
    pub fn run(&self, x: &[C32], out: &mut [C32], scratch: &mut Vec<C32>) {
        let n = self.n;
        assert!(x.len() == n / 2 && out.len() == n);
        match &self.fft {
            PaddedFft::Stockham(f) => {
                scratch.resize(n.max(scratch.len()), C32::default());
                let t = &mut scratch[..n];
                // an even number of stages left: into `out` at once
                let direct = f.stages.len() % 2 == 1;
                first4_padded(x, if direct { &mut *out } else { &mut *t });
                f.stages_from(1, out, t, direct);
            }
            PaddedFft::Other(f) => {
                let len = f.get_inplace_scratch_len();
                scratch.resize(len.max(scratch.len()), C32::default());
                out[..n / 2].copy_from_slice(x);
                out[n / 2..].fill(C32::default());
                f.process_with_scratch(out, &mut scratch[..len]);
            }
        }
    }
}

/// The first radix-4 stage (ns = 1: no twiddles; y[4j + q]).
fn first4(x: &[C32], y: &mut [C32], inverse: bool) {
    let m = x.len() / 4;
    #[cfg(target_arch = "arm")]
    // SAFETY: m / 4 blocks of four j: j + 3 + 3m < n = x.len(),
    // 4j + 15 < n = y.len()
    unsafe {
        if m >= 4 {
            neon::first4(x.as_ptr(), m, y.as_mut_ptr(), inverse);
        }
    }
    // (the NEON code leaves the last m mod 4)
    let from = if cfg!(target_arch = "arm") { m & !3 } else { 0 };
    for j in from..m {
        let v = [x[j], x[j + m], x[j + 2 * m], x[j + 3 * m]];
        let o = dft4(v, inverse);
        y[4 * j..4 * j + 4].copy_from_slice(&o);
    }
}

/// The first radix-4 stage, forward, of `x` and as many zeros.
fn first4_padded(x: &[C32], y: &mut [C32]) {
    let m = x.len() / 2;
    assert!(y.len() == 4 * m && x.len() == 2 * m);
    #[cfg(target_arch = "arm")]
    // SAFETY: m / 4 blocks of four j: j + 3 + m < x.len(),
    // 4j + 15 < 4m = y.len()
    unsafe {
        if m >= 4 {
            neon::first4_padded(x.as_ptr(), m, y.as_mut_ptr());
        }
    }
    let from = if cfg!(target_arch = "arm") { m & !3 } else { 0 };
    for j in from..m {
        let (a, b) = (x[j], x[j + m]);
        y[4 * j] = a + b;
        y[4 * j + 1] = C32::new(a.re + b.im, a.im - b.re);
        y[4 * j + 2] = a - b;
        y[4 * j + 3] = C32::new(a.re - b.im, a.im + b.re);
    }
}

/// A radix-4 stage with ns >= 4.
fn stage4(x: &[C32], y: &mut [C32], s: &Stage, inverse: bool) {
    let n = x.len();
    let (m, ns) = (n / 4, s.ns);
    assert!(s.tw.len() == ns / 4 * 24);
    for g in 0..m / ns {
        #[cfg(target_arch = "arm")]
        // SAFETY: the group's ns / 4 blocks: g ns + ns - 1 + 3m < n,
        // 4 g ns + 4 ns - 1 < n, ns / 4 * 24 twiddles
        unsafe {
            neon::stage4(
                x.as_ptr().add(g * ns),
                m,
                s.tw.as_ptr(),
                y.as_mut_ptr().add(g * ns * 4),
                ns,
                inverse,
            );
        }
        #[cfg(not(target_arch = "arm"))]
        for k in 0..ns {
            let tw = &s.tw[k / 4 * 24..][..24];
            let l = k % 4;
            let w = |q: usize| C32::new(tw[(q - 1) * 8 + l], tw[(q - 1) * 8 + 4 + l]);
            let j = g * ns + k;
            let v = [
                x[j],
                x[j + m] * w(1),
                x[j + 2 * m] * w(2),
                x[j + 3 * m] * w(3),
            ];
            for (q, r) in dft4(v, inverse).into_iter().enumerate() {
                y[g * ns * 4 + k + q * ns] = r;
            }
        }
    }
}

/// A radix-2 stage.
fn stage2(x: &[C32], y: &mut [C32], s: &Stage) {
    let n = x.len();
    let (m, ns) = (n / 2, s.ns);
    assert!(s.tw.len() == ns / 4 * 8);
    for g in 0..m / ns {
        #[cfg(target_arch = "arm")]
        // SAFETY: the group's ns / 4 blocks: g ns + ns - 1 + m < n,
        // 2 g ns + 2 ns - 1 < n, ns / 4 * 8 twiddles
        unsafe {
            neon::stage2(
                x.as_ptr().add(g * ns),
                m,
                s.tw.as_ptr(),
                y.as_mut_ptr().add(g * ns * 2),
                ns,
            );
        }
        #[cfg(not(target_arch = "arm"))]
        for k in 0..ns {
            let tw = &s.tw[k / 4 * 8..][..8];
            let j = g * ns + k;
            let a = x[j];
            let b = x[j + m] * C32::new(tw[k % 4], tw[4 + k % 4]);
            y[g * ns * 2 + k] = a + b;
            y[g * ns * 2 + k + ns] = a - b;
        }
    }
}

/// A radix-5 stage.
fn stage5(x: &[C32], y: &mut [C32], s: &Stage, inverse: bool) {
    let n = x.len();
    let (m, ns) = (n / 5, s.ns);
    assert!(s.tw.len() == ns / 4 * 32);
    for g in 0..m / ns {
        #[cfg(target_arch = "arm")]
        // SAFETY: the group's ns / 4 blocks: g ns + ns - 1 + 4m < n,
        // 5 g ns + 5 ns - 1 < n, ns / 4 * 32 twiddles
        unsafe {
            neon::stage5(
                x.as_ptr().add(g * ns),
                m,
                s.tw.as_ptr(),
                y.as_mut_ptr().add(g * ns * 5),
                ns,
                inverse,
            );
        }
        #[cfg(not(target_arch = "arm"))]
        for k in 0..ns {
            let tw = &s.tw[k / 4 * 32..][..32];
            let l = k % 4;
            let w = |q: usize| C32::new(tw[(q - 1) * 8 + l], tw[(q - 1) * 8 + 4 + l]);
            let j = g * ns + k;
            let v = [
                x[j],
                x[j + m] * w(1),
                x[j + 2 * m] * w(2),
                x[j + 3 * m] * w(3),
                x[j + 4 * m] * w(4),
            ];
            for (q, r) in dft5(v, inverse).into_iter().enumerate() {
                y[g * ns * 5 + k + q * ns] = r;
            }
        }
    }
}

/// A radix-3 stage.
fn stage3(x: &[C32], y: &mut [C32], s: &Stage, inverse: bool) {
    let n = x.len();
    let (m, ns) = (n / 3, s.ns);
    assert!(s.tw.len() == ns / 4 * 16);
    for g in 0..m / ns {
        #[cfg(target_arch = "arm")]
        // SAFETY: the group's ns / 4 blocks: g ns + ns - 1 + 2m < n,
        // 3 g ns + 3 ns - 1 < n, ns / 4 * 16 twiddles
        unsafe {
            neon::stage3(
                x.as_ptr().add(g * ns),
                m,
                s.tw.as_ptr(),
                y.as_mut_ptr().add(g * ns * 3),
                ns,
                inverse,
            );
        }
        #[cfg(not(target_arch = "arm"))]
        for k in 0..ns {
            let tw = &s.tw[k / 4 * 16..][..16];
            let l = k % 4;
            let w = |q: usize| C32::new(tw[(q - 1) * 8 + l], tw[(q - 1) * 8 + 4 + l]);
            let j = g * ns + k;
            let v = [x[j], x[j + m] * w(1), x[j + 2 * m] * w(2)];
            for (q, r) in dft3(v, inverse).into_iter().enumerate() {
                y[g * ns * 3 + k + q * ns] = r;
            }
        }
    }
}

/// cos and sin of 2 pi / 5 and 4 pi / 5.
const C5: [f32; 4] = [0.309_017, -0.809_017, 0.951_056_5, 0.587_785_24];
/// 1/2 and sin(2 pi / 3).
const C3: [f32; 2] = [0.5, 0.866_025_4];

/// A 5-point DFT (the NEON code's order of operations).
#[cfg(not(target_arch = "arm"))]
fn dft5(v: [C32; 5], inverse: bool) -> [C32; 5] {
    let [c1, c2, s1, s2] = C5;
    let (u, d1) = (v[1] + v[4], v[1] - v[4]);
    let (u2, d2) = (v[2] + v[3], v[2] - v[3]);
    let a1 = C32::new(
        v[0].re + u.re * c1 + u2.re * c2,
        v[0].im + u.im * c1 + u2.im * c2,
    );
    let a2 = C32::new(
        v[0].re + u.re * c2 + u2.re * c1,
        v[0].im + u.im * c2 + u2.im * c1,
    );
    let y0 = C32::new(v[0].re + u.re + u2.re, v[0].im + u.im + u2.im);
    let b1 = C32::new(d1.re * s1 + d2.re * s2, d1.im * s1 + d2.im * s2);
    let b2 = C32::new(d1.re * s2 - d2.re * s1, d1.im * s2 - d2.im * s1);
    // a -/+ i b: (a.re + b.im, a.im - b.re) / (a.re - b.im, a.im + b.re)
    let m = |a: C32, b: C32| C32::new(a.re + b.im, a.im - b.re);
    let p = |a: C32, b: C32| C32::new(a.re - b.im, a.im + b.re);
    if inverse {
        [y0, p(a1, b1), p(a2, b2), m(a2, b2), m(a1, b1)]
    } else {
        [y0, m(a1, b1), m(a2, b2), p(a2, b2), p(a1, b1)]
    }
}

/// A 3-point DFT (the NEON code's order of operations).
#[cfg(not(target_arch = "arm"))]
fn dft3(v: [C32; 3], inverse: bool) -> [C32; 3] {
    let [h, s] = C3;
    let (u, d) = (v[1] + v[2], v[1] - v[2]);
    let a = C32::new(v[0].re - u.re * h, v[0].im - u.im * h);
    let y0 = v[0] + u;
    let b = C32::new(d.re * s, d.im * s);
    let m = C32::new(a.re + b.im, a.im - b.re);
    let p = C32::new(a.re - b.im, a.im + b.re);
    if inverse { [y0, p, m] } else { [y0, m, p] }
}

/// A 4-point DFT (the NEON code's order of operations).
fn dft4(v: [C32; 4], inverse: bool) -> [C32; 4] {
    let (a0, a1) = (v[0] + v[2], v[0] - v[2]);
    let (a2, a3) = (v[1] + v[3], v[1] - v[3]);
    // -i a3 forward, +i a3 inverse
    let ja3 = C32::new(-a3.im, a3.re);
    let (y1, y3) = if inverse {
        (a1 + ja3, a1 - ja3)
    } else {
        (a1 - ja3, a1 + ja3)
    };
    [a0 + a2, y1, a0 - a2, y3]
}

#[cfg(target_arch = "arm")]
mod neon {
    use num_complex::Complex32 as C32;
    use std::arch::asm;

    /// The radix-4 butterfly on v0 (q0, q1), v1 (q14, q15), v2 (q8, q9),
    /// v3 (q10, q11), re and im of four lanes each. Out: y0 (q0, q1),
    /// y1 (q10, q11), y2 (q8, q9), y3 (q14, q15); forward (-i) when
    /// `$fwd` is the first macro arm.
    macro_rules! dft4 {
        (forward) => {
            concat!(
                "vadd.f32 q4, q0, q8\n",
                "vadd.f32 q5, q1, q9\n",
                "vsub.f32 q6, q0, q8\n",
                "vsub.f32 q7, q1, q9\n",
                "vadd.f32 q12, q14, q10\n",
                "vadd.f32 q13, q15, q11\n",
                "vsub.f32 q2, q14, q10\n",
                "vsub.f32 q3, q15, q11\n",
                "vadd.f32 q0, q4, q12\n",
                "vadd.f32 q1, q5, q13\n",
                "vsub.f32 q8, q4, q12\n",
                "vsub.f32 q9, q5, q13\n",
                // y1 = a1 - i a3 = (a1.re + a3.im, a1.im - a3.re)
                "vadd.f32 q10, q6, q3\n",
                "vsub.f32 q11, q7, q2\n",
                // y3 = a1 + i a3 = (a1.re - a3.im, a1.im + a3.re)
                "vsub.f32 q14, q6, q3\n",
                "vadd.f32 q15, q7, q2\n",
            )
        };
        (inverse) => {
            concat!(
                "vadd.f32 q4, q0, q8\n",
                "vadd.f32 q5, q1, q9\n",
                "vsub.f32 q6, q0, q8\n",
                "vsub.f32 q7, q1, q9\n",
                "vadd.f32 q12, q14, q10\n",
                "vadd.f32 q13, q15, q11\n",
                "vsub.f32 q2, q14, q10\n",
                "vsub.f32 q3, q15, q11\n",
                "vadd.f32 q0, q4, q12\n",
                "vadd.f32 q1, q5, q13\n",
                "vsub.f32 q8, q4, q12\n",
                "vsub.f32 q9, q5, q13\n",
                // y1 = a1 + i a3
                "vsub.f32 q10, q6, q3\n",
                "vadd.f32 q11, q7, q2\n",
                // y3 = a1 - i a3
                "vadd.f32 q14, q6, q3\n",
                "vsub.f32 q15, q7, q2\n",
            )
        };
    }

    /// Loads x[0], x[m], x[2m], x[3m] (four lanes each) into v0 (q0, q1),
    /// v1 (q14, q15), v2 (q8, q9), v3 (q10, q11).
    macro_rules! load4 {
        () => {
            concat!(
                "vld2.32 {{d0-d3}}, [{x}]\n",
                "add {t}, {x}, {s}\n",
                "vld2.32 {{d28-d31}}, [{t}]\n",
                "add {t}, {t}, {s}\n",
                "vld2.32 {{d16-d19}}, [{t}]\n",
                "add {t}, {t}, {s}\n",
                "vld2.32 {{d20-d23}}, [{t}]\n",
            )
        };
    }

    macro_rules! first4_fn {
        ($name:ident, $dir:ident) => {
            /// The whole first stage, m / 4 blocks of four j.
            ///
            /// # Safety
            /// x[0..4m] readable, y[0..4m] writable, m >= 4 (the last
            /// m mod 4 j are left out).
            pub unsafe fn $name(x: *const C32, m: usize, y: *mut C32) {
                unsafe {
                    asm!(
                        ".fpu neon",
                        "vpush {{d16-d31}}",
                        "2:",
                        load4!(),
                        dft4!($dir),
                        // re/im of each output to complex pairs: d0 = y0
                        // lane 0, d1 lane 1, d2 lane 2, d3 lane 3, ...
                        "vzip.32 q0, q1",
                        "vzip.32 q10, q11",
                        "vzip.32 q8, q9",
                        "vzip.32 q14, q15",
                        // y[4 l + q] = output q of lane l
                        "vst1.32 {{d0}}, [{y}]!",
                        "vst1.32 {{d20}}, [{y}]!",
                        "vst1.32 {{d16}}, [{y}]!",
                        "vst1.32 {{d28}}, [{y}]!",
                        "vst1.32 {{d1}}, [{y}]!",
                        "vst1.32 {{d21}}, [{y}]!",
                        "vst1.32 {{d17}}, [{y}]!",
                        "vst1.32 {{d29}}, [{y}]!",
                        "vst1.32 {{d2}}, [{y}]!",
                        "vst1.32 {{d22}}, [{y}]!",
                        "vst1.32 {{d18}}, [{y}]!",
                        "vst1.32 {{d30}}, [{y}]!",
                        "vst1.32 {{d3}}, [{y}]!",
                        "vst1.32 {{d23}}, [{y}]!",
                        "vst1.32 {{d19}}, [{y}]!",
                        "vst1.32 {{d31}}, [{y}]!",
                        "add {x}, {x}, #32",
                        "subs {c}, {c}, #1",
                        "bne 2b",
                        "vpop {{d16-d31}}",
                        c = inout(reg) m / 4 => _,
                        x = inout(reg) x => _,
                        s = in(reg) m * 8,
                        t = out(reg) _,
                        y = inout(reg) y => _,
                        out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                        out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                        out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                        out("d12") _, out("d13") _, out("d14") _, out("d15") _,
                                            );
                }
            }
        };
    }

    /// The input at {t} times the next twiddles from {w}, into (re, im);
    /// {t} on to the next input. The first two arguments name the
    /// registers for the input and for the twiddles.
    macro_rules! twiddled {
        ([$xs:literal, $xr:literal, $xi:literal], [$ws:literal, $wr:literal, $wi:literal],
         $re:literal, $im:literal) => {
            concat!(
                "vld2.32 {{",
                $xs,
                "}}, [{t}]\n",
                "add {t}, {t}, {s}\n",
                "vld1.32 {{",
                $ws,
                "}}, [{w}]!\n",
                "vmul.f32 ",
                $re,
                ", ",
                $xr,
                ", ",
                $wr,
                "\n",
                "vmul.f32 ",
                $im,
                ", ",
                $xr,
                ", ",
                $wi,
                "\n",
                "vmls.f32 ",
                $re,
                ", ",
                $xi,
                ", ",
                $wi,
                "\n",
                "vmla.f32 ",
                $im,
                ", ",
                $xi,
                ", ",
                $wr,
                "\n",
            )
        };
    }

    macro_rules! stage4_fn {
        ($name:ident, $dir:ident) => {
            /// One group: ns / 4 blocks of four k.
            ///
            /// # Safety
            /// x[0..ns + 3m] readable, w[0..ns / 4 * 24] readable,
            /// y[0..4 ns] writable, ns a multiple of 4 (> 0).
            pub unsafe fn $name(x: *const C32, m: usize, w: *const f32, y: *mut C32, ns: usize) {
                unsafe {
                    asm!(
                        ".fpu neon",
                        "vpush {{d16-d31}}",
                        "2:",
                        "vld2.32 {{d0-d3}}, [{x}]",
                        "add {t}, {x}, {s}",
                        twiddled!(["d24-d27", "q12", "q13"], ["d4-d7", "q2", "q3"], "q14", "q15"),
                        twiddled!(["d24-d27", "q12", "q13"], ["d4-d7", "q2", "q3"], "q8", "q9"),
                        twiddled!(["d24-d27", "q12", "q13"], ["d4-d7", "q2", "q3"], "q10", "q11"),
                        dft4!($dir),
                        "vst2.32 {{d0-d3}}, [{y}]",
                        "add {t}, {y}, {o}",
                        "vst2.32 {{d20-d23}}, [{t}]",
                        "add {t}, {t}, {o}",
                        "vst2.32 {{d16-d19}}, [{t}]",
                        "add {t}, {t}, {o}",
                        "vst2.32 {{d28-d31}}, [{t}]",
                        "add {x}, {x}, #32",
                        "add {y}, {y}, #32",
                        "subs {c}, {c}, #1",
                        "bne 2b",
                        "vpop {{d16-d31}}",
                        c = inout(reg) ns / 4 => _,
                        x = inout(reg) x => _,
                        s = in(reg) m * 8,
                        w = inout(reg) w => _,
                        y = inout(reg) y => _,
                        o = in(reg) ns * 8,
                        t = out(reg) _,
                        out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                        out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                        out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                        out("d12") _, out("d13") _, out("d14") _, out("d15") _,
                                            );
                }
            }
        };
    }

    first4_fn!(first4_fwd, forward);
    first4_fn!(first4_inv, inverse);
    stage4_fn!(stage4_fwd, forward);
    stage4_fn!(stage4_inv, inverse);

    /// The first stage, forward, of 2m points and as many zeros: y0 = a + b,
    /// y1 = a - i b, y2 = a - b, y3 = a + i b.
    ///
    /// # Safety
    /// x[0..2m] readable, y[0..4m] writable, m >= 4 (the last m mod 4 j
    /// are left out).
    pub unsafe fn first4_padded(x: *const C32, m: usize, y: *mut C32) {
        unsafe {
            asm!(
                ".fpu neon",
                "vpush {{d16-d31}}",
                "2:",
                "vld2.32 {{d8-d11}}, [{x}]!",
                "vld2.32 {{d12-d15}}, [{b}]!",
                "vadd.f32 q0, q4, q6",
                "vadd.f32 q1, q5, q7",
                "vadd.f32 q10, q4, q7",
                "vsub.f32 q11, q5, q6",
                "vsub.f32 q8, q4, q6",
                "vsub.f32 q9, q5, q7",
                "vsub.f32 q14, q4, q7",
                "vadd.f32 q15, q5, q6",
                "vzip.32 q0, q1",
                "vzip.32 q10, q11",
                "vzip.32 q8, q9",
                "vzip.32 q14, q15",
                "vst1.32 {{d0}}, [{y}]!",
                "vst1.32 {{d20}}, [{y}]!",
                "vst1.32 {{d16}}, [{y}]!",
                "vst1.32 {{d28}}, [{y}]!",
                "vst1.32 {{d1}}, [{y}]!",
                "vst1.32 {{d21}}, [{y}]!",
                "vst1.32 {{d17}}, [{y}]!",
                "vst1.32 {{d29}}, [{y}]!",
                "vst1.32 {{d2}}, [{y}]!",
                "vst1.32 {{d22}}, [{y}]!",
                "vst1.32 {{d18}}, [{y}]!",
                "vst1.32 {{d30}}, [{y}]!",
                "vst1.32 {{d3}}, [{y}]!",
                "vst1.32 {{d23}}, [{y}]!",
                "vst1.32 {{d19}}, [{y}]!",
                "vst1.32 {{d31}}, [{y}]!",
                "subs {c}, {c}, #1",
                "bne 2b",
                "vpop {{d16-d31}}",
                c = inout(reg) m / 4 => _,
                x = inout(reg) x => _,
                b = inout(reg) x.add(m) => _,
                y = inout(reg) y => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d12") _, out("d13") _, out("d14") _, out("d15") _,
            );
        }
    }

    /// # Safety
    /// As the macro-made functions.
    pub unsafe fn first4(x: *const C32, m: usize, y: *mut C32, inverse: bool) {
        unsafe {
            if inverse {
                first4_inv(x, m, y)
            } else {
                first4_fwd(x, m, y)
            }
        }
    }

    /// # Safety
    /// As the macro-made functions.
    pub unsafe fn stage4(
        x: *const C32,
        m: usize,
        w: *const f32,
        y: *mut C32,
        ns: usize,
        inverse: bool,
    ) {
        unsafe {
            if inverse {
                stage4_inv(x, m, w, y, ns)
            } else {
                stage4_fwd(x, m, w, y, ns)
            }
        }
    }

    /// A radix-2 group, ns / 4 blocks of four k: y[k] = a + w b,
    /// y[k + ns] = a - w b with a = x[k], b = x[k + m].
    ///
    /// # Safety
    /// x[0..ns], x[m..m + ns] readable, w[0..ns / 4 * 8] readable,
    /// y[0..2 ns] writable, ns a multiple of 4 (> 0).
    pub unsafe fn stage2(x: *const C32, m: usize, w: *const f32, y: *mut C32, ns: usize) {
        unsafe {
            asm!(
                ".fpu neon",
                "vpush {{d16-d31}}",
                "2:",
                "vld2.32 {{d0-d3}}, [{x}]",
                "add {t}, {x}, {s}",
                "vld2.32 {{d4-d7}}, [{t}]",
                "vld1.32 {{d8-d11}}, [{w}]!",
                // b *= w -> (q6, q7)
                "vmul.f32 q6, q2, q4",
                "vmls.f32 q6, q3, q5",
                "vmul.f32 q7, q2, q5",
                "vmla.f32 q7, q3, q4",
                "vadd.f32 q8, q0, q6",
                "vadd.f32 q9, q1, q7",
                "vsub.f32 q10, q0, q6",
                "vsub.f32 q11, q1, q7",
                "vst2.32 {{d16-d19}}, [{y}]",
                "add {t}, {y}, {o}",
                "vst2.32 {{d20-d23}}, [{t}]",
                "add {x}, {x}, #32",
                "add {y}, {y}, #32",
                "subs {c}, {c}, #1",
                "bne 2b",
                "vpop {{d16-d31}}",
                c = inout(reg) ns / 4 => _,
                x = inout(reg) x => _,
                w = inout(reg) w => _,
                y = inout(reg) y => _,
                s = in(reg) m * 8,
                o = in(reg) ns * 8,
                t = out(reg) _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d12") _, out("d13") _, out("d14") _, out("d15") _,
            );
        }
    }

    /// The radix-5 butterfly. In: constants d0 = (c1, c2), d1 = (s1, s2);
    /// v0 (q1, q2) .. v4 (q9, q10). Out: y0 (q1, q2), y1 (q7, q8),
    /// y2 (q11, q12), y3 (q13, q14), y4 (q9, q10).
    macro_rules! dft5 {
        ($dir:ident) => {
            concat!(
                // u = v1 + v4 -> (q3, q4), d1 = v1 - v4 -> (q9, q10)
                "vadd.f32 q13, q3, q9\n",
                "vadd.f32 q14, q4, q10\n",
                "vsub.f32 q9, q3, q9\n",
                "vsub.f32 q10, q4, q10\n",
                "vmov q3, q13\n",
                "vmov q4, q14\n",
                // u2 = v2 + v3 -> (q5, q6), d2 = v2 - v3 -> (q7, q8)
                "vadd.f32 q13, q5, q7\n",
                "vadd.f32 q14, q6, q8\n",
                "vsub.f32 q7, q5, q7\n",
                "vsub.f32 q8, q6, q8\n",
                "vmov q5, q13\n",
                "vmov q6, q14\n",
                // a1 = v0 + c1 u + c2 u2 -> (q11, q12)
                "vmov q11, q1\n",
                "vmla.f32 q11, q3, d0[0]\n",
                "vmla.f32 q11, q5, d0[1]\n",
                "vmov q12, q2\n",
                "vmla.f32 q12, q4, d0[0]\n",
                "vmla.f32 q12, q6, d0[1]\n",
                // a2 = v0 + c2 u + c1 u2 -> (q13, q14)
                "vmov q13, q1\n",
                "vmla.f32 q13, q3, d0[1]\n",
                "vmla.f32 q13, q5, d0[0]\n",
                "vmov q14, q2\n",
                "vmla.f32 q14, q4, d0[1]\n",
                "vmla.f32 q14, q6, d0[0]\n",
                // y0 = v0 + u + u2
                "vadd.f32 q1, q1, q3\n",
                "vadd.f32 q1, q1, q5\n",
                "vadd.f32 q2, q2, q4\n",
                "vadd.f32 q2, q2, q6\n",
                // b1 = s1 d1 + s2 d2 -> (q3, q4); b2 = s2 d1 - s1 d2 -> (q5, q6)
                "vmul.f32 q3, q9, d1[0]\n",
                "vmla.f32 q3, q7, d1[1]\n",
                "vmul.f32 q4, q10, d1[0]\n",
                "vmla.f32 q4, q8, d1[1]\n",
                "vmul.f32 q5, q9, d1[1]\n",
                "vmls.f32 q5, q7, d1[0]\n",
                "vmul.f32 q6, q10, d1[1]\n",
                "vmls.f32 q6, q8, d1[0]\n",
                dft5_out!($dir),
            )
        };
    }

    /// a -/+ i b: (a.re + b.im, a.im - b.re), (a.re - b.im, a.im + b.re).
    /// Forward: y1 = a1 - i b1, y4 = a1 + i b1, y2 = a2 - i b2,
    /// y3 = a2 + i b2; inverse the other way.
    macro_rules! dft5_out {
        (forward) => {
            concat!(
                "vadd.f32 q7, q11, q4\n",
                "vsub.f32 q8, q12, q3\n",
                "vsub.f32 q9, q11, q4\n",
                "vadd.f32 q10, q12, q3\n",
                "vadd.f32 q11, q13, q6\n",
                "vsub.f32 q13, q13, q6\n",
                "vsub.f32 q12, q14, q5\n",
                "vadd.f32 q14, q14, q5\n",
            )
        };
        (inverse) => {
            concat!(
                "vsub.f32 q7, q11, q4\n",
                "vadd.f32 q8, q12, q3\n",
                "vadd.f32 q9, q11, q4\n",
                "vsub.f32 q10, q12, q3\n",
                "vsub.f32 q11, q13, q6\n",
                "vadd.f32 q13, q13, q6\n",
                "vadd.f32 q12, q14, q5\n",
                "vsub.f32 q14, q14, q5\n",
            )
        };
    }

    macro_rules! stage5_fn {
        ($name:ident, $dir:ident) => {
            /// One radix-5 group: ns / 4 blocks of four k.
            ///
            /// # Safety
            /// x[0..ns + 4m] readable, w[0..ns / 4 * 32] readable,
            /// y[0..5 ns] writable, ns a multiple of 4 (> 0).
            pub unsafe fn $name(x: *const C32, m: usize, w: *const f32, y: *mut C32, ns: usize) {
                unsafe {
                    asm!(
                        ".fpu neon",
                        "vpush {{d16-d31}}",
                        "vld1.32 {{d0-d1}}, [{k}]",
                        "2:",
                        "vld2.32 {{d2-d5}}, [{x}]",
                        "add {t}, {x}, {s}",
                        twiddled!(["d26-d29", "q13", "q14"], ["d22-d25", "q11", "q12"], "q3", "q4"),
                        twiddled!(["d26-d29", "q13", "q14"], ["d22-d25", "q11", "q12"], "q5", "q6"),
                        twiddled!(["d26-d29", "q13", "q14"], ["d22-d25", "q11", "q12"], "q7", "q8"),
                        twiddled!(["d26-d29", "q13", "q14"], ["d22-d25", "q11", "q12"], "q9", "q10"),
                        dft5!($dir),
                        "vst2.32 {{d2-d5}}, [{y}]",
                        "add {t}, {y}, {o}",
                        "vst2.32 {{d14-d17}}, [{t}]",
                        "add {t}, {t}, {o}",
                        "vst2.32 {{d22-d25}}, [{t}]",
                        "add {t}, {t}, {o}",
                        "vst2.32 {{d26-d29}}, [{t}]",
                        "add {t}, {t}, {o}",
                        "vst2.32 {{d18-d21}}, [{t}]",
                        "add {x}, {x}, #32",
                        "add {y}, {y}, #32",
                        "subs {c}, {c}, #1",
                        "bne 2b",
                        "vpop {{d16-d31}}",
                        c = inout(reg) ns / 4 => _,
                        x = inout(reg) x => _,
                        w = inout(reg) w => _,
                        y = inout(reg) y => _,
                        k = in(reg) super::C5.as_ptr(),
                        s = in(reg) m * 8,
                        o = in(reg) ns * 8,
                        t = out(reg) _,
                        out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                        out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                        out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                        out("d12") _, out("d13") _, out("d14") _, out("d15") _,
                    );
                }
            }
        };
    }

    /// The radix-3 butterfly. In: d0 = (1/2, sin(2 pi / 3)); v0 (q1, q2),
    /// v1 (q3, q4), v2 (q5, q6). Out: y0 (q1, q2), y1 (q3, q4),
    /// y2 (q5, q6).
    macro_rules! dft3 {
        ($dir:ident) => {
            concat!(
                // u = v1 + v2 -> (q7, q8), d = v1 - v2 -> (q9, q10)
                "vadd.f32 q7, q3, q5\n",
                "vadd.f32 q8, q4, q6\n",
                "vsub.f32 q9, q3, q5\n",
                "vsub.f32 q10, q4, q6\n",
                // a = v0 - u / 2 -> (q11, q12)
                "vmov q11, q1\n",
                "vmls.f32 q11, q7, d0[0]\n",
                "vmov q12, q2\n",
                "vmls.f32 q12, q8, d0[0]\n",
                // y0 = v0 + u
                "vadd.f32 q1, q1, q7\n",
                "vadd.f32 q2, q2, q8\n",
                // b = s d
                "vmul.f32 q9, q9, d0[1]\n",
                "vmul.f32 q10, q10, d0[1]\n",
                dft3_out!($dir),
            )
        };
    }

    macro_rules! dft3_out {
        (forward) => {
            concat!(
                "vadd.f32 q3, q11, q10\n",
                "vsub.f32 q4, q12, q9\n",
                "vsub.f32 q5, q11, q10\n",
                "vadd.f32 q6, q12, q9\n",
            )
        };
        (inverse) => {
            concat!(
                "vsub.f32 q3, q11, q10\n",
                "vadd.f32 q4, q12, q9\n",
                "vadd.f32 q5, q11, q10\n",
                "vsub.f32 q6, q12, q9\n",
            )
        };
    }

    macro_rules! stage3_fn {
        ($name:ident, $dir:ident) => {
            /// One radix-3 group: ns / 4 blocks of four k.
            ///
            /// # Safety
            /// x[0..ns + 2m] readable, w[0..ns / 4 * 16] readable,
            /// y[0..3 ns] writable, ns a multiple of 4 (> 0).
            pub unsafe fn $name(x: *const C32, m: usize, w: *const f32, y: *mut C32, ns: usize) {
                unsafe {
                    asm!(
                        ".fpu neon",
                        "vpush {{d16-d31}}",
                        "vld1.32 {{d0}}, [{k}]",
                        "2:",
                        "vld2.32 {{d2-d5}}, [{x}]",
                        "add {t}, {x}, {s}",
                        twiddled!(["d26-d29", "q13", "q14"], ["d22-d25", "q11", "q12"], "q3", "q4"),
                        twiddled!(["d26-d29", "q13", "q14"], ["d22-d25", "q11", "q12"], "q5", "q6"),
                        dft3!($dir),
                        "vst2.32 {{d2-d5}}, [{y}]",
                        "add {t}, {y}, {o}",
                        "vst2.32 {{d6-d9}}, [{t}]",
                        "add {t}, {t}, {o}",
                        "vst2.32 {{d10-d13}}, [{t}]",
                        "add {x}, {x}, #32",
                        "add {y}, {y}, #32",
                        "subs {c}, {c}, #1",
                        "bne 2b",
                        "vpop {{d16-d31}}",
                        c = inout(reg) ns / 4 => _,
                        x = inout(reg) x => _,
                        w = inout(reg) w => _,
                        y = inout(reg) y => _,
                        k = in(reg) super::C3.as_ptr(),
                        s = in(reg) m * 8,
                        o = in(reg) ns * 8,
                        t = out(reg) _,
                        out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                        out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                        out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                        out("d12") _, out("d13") _, out("d14") _, out("d15") _,
                    );
                }
            }
        };
    }

    stage5_fn!(stage5_fwd, forward);
    stage5_fn!(stage5_inv, inverse);
    stage3_fn!(stage3_fwd, forward);
    stage3_fn!(stage3_inv, inverse);

    /// # Safety
    /// As the macro-made functions.
    pub unsafe fn stage5(
        x: *const C32,
        m: usize,
        w: *const f32,
        y: *mut C32,
        ns: usize,
        inverse: bool,
    ) {
        unsafe {
            if inverse {
                stage5_inv(x, m, w, y, ns)
            } else {
                stage5_fwd(x, m, w, y, ns)
            }
        }
    }

    /// # Safety
    /// As the macro-made functions.
    pub unsafe fn stage3(
        x: *const C32,
        m: usize,
        w: *const f32,
        y: *mut C32,
        ns: usize,
        inverse: bool,
    ) {
        unsafe {
            if inverse {
                stage3_inv(x, m, w, y, ns)
            } else {
                stage3_fwd(x, m, w, y, ns)
            }
        }
    }
}

impl Length for Stockham {
    fn len(&self) -> usize {
        self.n
    }
}

impl rustfft::Direction for Stockham {
    fn fft_direction(&self) -> FftDirection {
        if self.inverse {
            FftDirection::Inverse
        } else {
            FftDirection::Forward
        }
    }
}

impl Fft<f32> for Stockham {
    fn process_with_scratch(&self, buffer: &mut [C32], scratch: &mut [C32]) {
        let n = self.n;
        assert!(buffer.len().is_multiple_of(n) && scratch.len() >= n);
        for x in buffer.chunks_exact_mut(n) {
            self.run(x, scratch);
        }
    }

    fn process_outofplace_with_scratch(
        &self,
        input: &mut [C32],
        output: &mut [C32],
        scratch: &mut [C32],
    ) {
        let n = self.n;
        assert!(input.len() == output.len() && input.len().is_multiple_of(n));
        let _ = scratch;
        for (i, o) in input.chunks_exact_mut(n).zip(output.chunks_exact_mut(n)) {
            o.copy_from_slice(i);
            self.run(o, i);
        }
    }

    fn process_immutable_with_scratch(
        &self,
        input: &[C32],
        output: &mut [C32],
        scratch: &mut [C32],
    ) {
        let n = self.n;
        assert!(input.len() == output.len() && input.len().is_multiple_of(n) && scratch.len() >= n);
        for (i, o) in input.chunks_exact(n).zip(output.chunks_exact_mut(n)) {
            o.copy_from_slice(i);
            self.run(o, scratch);
        }
    }

    fn get_inplace_scratch_len(&self) -> usize {
        self.n
    }

    fn get_outofplace_scratch_len(&self) -> usize {
        0
    }

    fn get_immutable_scratch_len(&self) -> usize {
        self.n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(n: usize, seed: u32) -> Vec<C32> {
        let mut r = seed.wrapping_mul(2_654_435_761) | 1;
        let mut f = || {
            r ^= r << 13;
            r ^= r >> 17;
            r ^= r << 5;
            r as f32 / u32::MAX as f32 - 0.5
        };
        (0..n).map(|_| C32::new(f(), f())).collect()
    }

    /// Against rustfft, forward and inverse, every size from 16 to 64 k,
    /// several transforms in one buffer.
    #[test]
    fn matches_rustfft() {
        let mut p = FftPlanner::new();
        let mixed = [
            20, 24, 48, 60, 80, 240, 400, 720, 3200, 5000, 40_000, 45_000, 51_200, 96_000,
        ];
        for n in (4..=16).map(|l| 1usize << l).chain(mixed) {
            let log = n.ilog2() + 1;
            for inverse in [false, true] {
                let s = Stockham::new(n, inverse);
                let r = if inverse {
                    p.plan_fft_inverse(n)
                } else {
                    p.plan_fft_forward(n)
                };
                let x = signal(2 * n, log + inverse as u32 * 100);
                let mut a = x.clone();
                let mut b = x.clone();
                let mut scratch = vec![C32::default(); s.get_inplace_scratch_len()];
                s.process_with_scratch(&mut a, &mut scratch);
                r.process(&mut b);
                let scale = (n as f32).sqrt();
                let worst = a
                    .iter()
                    .zip(&b)
                    .map(|(a, b)| (a - b).norm())
                    .fold(0f32, f32::max);
                assert!(
                    worst < 2e-6 * scale * (log as f32),
                    "n {n} inverse {inverse}: {worst}"
                );
                // out of place and immutable agree
                let mut c = vec![C32::default(); 2 * n];
                s.process_immutable_with_scratch(&x, &mut c, &mut scratch);
                assert_eq!(c, a);
                let mut i = x.clone();
                let mut d = vec![C32::default(); 2 * n];
                s.process_outofplace_with_scratch(&mut i, &mut d, &mut []);
                assert_eq!(d, a);
            }
        }
    }

    /// The padded transform against the plain one of the same frame.
    #[test]
    fn padded_is_the_same() {
        for n in [16, 20, 24, 40, 512, 1024, 5000] {
            let x = signal(n / 2, 5);
            let mut want = x.clone();
            want.resize(n, C32::default());
            plan(n, false).process(&mut want);
            let stockham = Padded {
                n,
                fft: PaddedFft::Stockham(Stockham::new(n, false)),
            };
            for p in [stockham, Padded::new(n)] {
                let mut got = vec![C32::default(); n];
                p.run(&x, &mut got, &mut vec![]);
                for (g, w) in got.iter().zip(&want) {
                    assert!((g - w).norm() < 1e-5 * (n as f32).sqrt(), "{n}: {g} {w}");
                }
            }
        }
    }

    #[test]
    fn plan_takes_any_size() {
        assert!(Stockham::fits(3200) && Stockham::fits(5000) && Stockham::fits(16));
        assert!(!Stockham::fits(8) && !Stockham::fits(50) && !Stockham::fits(7 * 16));
        for n in [1, 5, 12, 16, 3200, 1024, 5000] {
            let p = plan(n, false);
            assert_eq!(p.len(), n);
            let mut x = signal(n, 7);
            p.process(&mut x);
        }
    }

    #[test]
    fn spectra_multiply() {
        for n in [1usize, 3, 4, 7, 512, 1023] {
            let x: Vec<C32> = (0..n).map(|k| C32::new(k as f32, 1.0 - k as f32)).collect();
            let h: Vec<C32> = (0..n)
                .map(|k| C32::new(0.5 - k as f32 * 0.01, 0.25))
                .collect();
            let mut y = x.clone();
            mul_assign(&mut y, &h);
            for (k, y) in y.iter().enumerate() {
                let w = x[k] * h[k];
                assert!((y - w).norm() <= 1e-6 * w.norm().max(1.0), "{n} {k}");
            }
        }
    }
}
