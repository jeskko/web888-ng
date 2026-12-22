// SPDX-License-Identifier: GPL-3.0-or-later
//! A delay by a fraction of a sample.

use num_complex::Complex32 as C32;

/// Samples at n + `frac` (|frac| <= 0.5) by an 8-tap windowed sinc. The
/// signal is within a quarter of the sample rate (FT8: 0..53 Hz at
/// 200 S/s; FT4: 0..83 Hz at 333 S/s), where its error is far below the
/// noise of a decodable signal.
pub(crate) fn delay(v: &[C32], frac: f32) -> Vec<C32> {
    use std::f32::consts::PI;
    // taps for samples n - 3 ..= n + 4
    let h: [f32; 8] = std::array::from_fn(|k| {
        let t = frac - (k as f32 - 3.0);
        let sinc = if t.abs() < 1e-6 {
            1.0
        } else {
            (PI * t).sin() / (PI * t)
        };
        // Blackman over ±4 samples
        let x = (t + 4.0) / 8.0;
        let w = 0.42 - 0.5 * (2.0 * PI * x).cos() + 0.08 * (4.0 * PI * x).cos();
        sinc * w
    });
    let edge = |n: usize| {
        let mut acc = C32::default();
        for (k, &hk) in h.iter().enumerate() {
            let i = n as i64 + k as i64 - 3;
            if i >= 0 && (i as usize) < v.len() {
                acc += v[i as usize] * hk;
            }
        }
        acc
    };
    let mut out = Vec::with_capacity(v.len());
    out.extend((0..v.len().min(3)).map(edge));
    fir8(v, &h, &mut out);
    out.extend((out.len()..v.len()).map(edge));
    out
}

/// Appends to `out` the sum of `h[k] v[n + k]` for every n that has all
/// eight samples.
fn fir8(v: &[C32], h: &[f32; 8], out: &mut Vec<C32>) {
    if v.len() < 8 {
        return;
    }
    #[cfg(target_arch = "arm")]
    {
        let n = v.len() - 7;
        out.reserve(n);
        // each tap for a sample's re and im
        let hh: [f32; 16] = std::array::from_fn(|i| h[i / 2]);
        // SAFETY: v holds n + 7 samples, out has room for n more, all
        // written; n > 0
        unsafe {
            neon::fir8(v.as_ptr(), hh.as_ptr(), out.as_mut_ptr().add(out.len()), n);
            out.set_len(out.len() + n);
        }
    }
    #[cfg(not(target_arch = "arm"))]
    out.extend(v.array_windows::<8>().map(|w| {
        // (the NEON code's order of additions)
        let p = |k: usize| w[k] * h[k];
        let half = |i: usize| (p(i) + p(i + 2)) + (p(i + 4) + p(i + 6));
        half(0) + half(1)
    }));
}

/// Inline assembly as `web888-fft`'s.
#[cfg(target_arch = "arm")]
mod neon {
    use num_complex::Complex32 as C32;
    use std::arch::asm;

    /// # Safety
    /// v holds n + 7 samples, h 16 values, o room for n samples, n > 0.
    pub unsafe fn fir8(v: *const C32, h: *const f32, o: *mut C32, n: usize) {
        unsafe {
            asm!(
                ".fpu neon",
                "vld1.32 {{d8-d11}}, [{h}]!",
                "vld1.32 {{d12-d15}}, [{h}]",
                "2:",
                "vld1.32 {{d0-d3}}, [{v}]!",
                "vld1.32 {{d4-d7}}, [{v}], {back}",
                "vmul.f32 q0, q0, q4",
                "vmul.f32 q1, q1, q5",
                "vmul.f32 q2, q2, q6",
                "vmul.f32 q3, q3, q7",
                "vadd.f32 q0, q0, q1",
                "vadd.f32 q2, q2, q3",
                "vadd.f32 q0, q0, q2",
                "vadd.f32 d0, d0, d1",
                "vst1.32 {{d0}}, [{o}]!",
                "subs {n}, {n}, #1",
                "bne 2b",
                v = inout(reg) v => _,
                h = inout(reg) h => _,
                back = in(reg) -24,
                o = inout(reg) o => _,
                n = inout(reg) n => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
                out("d12") _, out("d13") _, out("d14") _, out("d15") _,
            );
        }
    }
}
