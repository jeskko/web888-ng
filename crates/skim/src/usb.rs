// SPDX-License-Identifier: GPL-3.0-or-later
//! USB audio at 12 kS/s from a channel tuned 3 kHz above the dial: keep
//! ±2.9 kHz, shift up by 3 kHz (a quarter of the output rate: multiplying
//! by j^n) and take the real part. The audio covers 0.3..5.7 kHz above the
//! dial (and less cleanly 0.1..5.9).
//!
//! The filter matters: a channel is wider than the ±3 kHz that a real
//! 12 kS/s signal holds (the units' 12 kS/s channels are flat to ±4.8 kHz,
//! and a decimation filter from 48 kS/s ends well outside), and what is
//! left of the part below the dial would fold over: dial - f onto dial + f.
//!
//! The samples are filtered [`BATCH`] at a time (43 ms), in buffers all
//! channels of a thread share: with one channel's 64 samples of a 5 ms
//! block after another's, the A9 mostly fetches each one's state from
//! memory (`examples/usbcost.rs`).

use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use web888_dsp::decim::Decimator;
use web888_dsp::fir::{RealFir, lowpass};
use web888_dsp::{C32, rx_to_c32};
use web888_fft::prefetch;
use web888_radio::{Iq32, RxBlock};

pub const AUDIO_RATE: f64 = 12_000.0;
/// The channel is tuned this far above the dial.
pub const OFFSET_HZ: f64 = 3_000.0;

/// Samples (at the audio rate) filtered at a time.
pub const BATCH: usize = 512;
/// What a batch is made of: 16 outputs of each of the two filters.
const PART: usize = 32;

pub struct UsbAudio {
    /// Decimation to the audio rate, by `r`.
    dec: Decimator,
    r: usize,
    half: HalfBand,
    /// The channel's samples, until there is a batch.
    held: Vec<Iq32>,
    /// The first batch is shorter, by an amount of each one's own: the
    /// channels started together then don't all filter in the same block.
    first: usize,
    /// Audio samples in the batch being collected.
    batch: usize,
}

impl UsbAudio {
    pub fn new(rx_rate: f64) -> Self {
        let r = (rx_rate / AUDIO_RATE).round() as usize;
        assert!(
            (rx_rate - AUDIO_RATE * r as f64).abs() < 1.0,
            "rx rate must be a multiple of 12 kS/s"
        );
        static MADE: AtomicUsize = AtomicUsize::new(0);
        // (5: near ones apart, all sixteenths used)
        let turn = MADE.fetch_add(5, Ordering::Relaxed) % (BATCH / PART);
        let first = BATCH - turn * PART;
        UsbAudio {
            dec: Decimator::new(rx_rate, r, 2_900.0, 80.0),
            r,
            half: HalfBand::new(),
            held: vec![],
            first,
            batch: first,
        }
    }

    /// Start over after a gap. The filters stay: designing them costs the
    /// A9 far more than a block's audio.
    pub fn reset(&mut self) {
        self.dec.reset();
        self.half.reset();
        self.held.clear();
        self.batch = self.first;
    }

    /// Append the audio of channel `ch` of a block to `audio`, once there
    /// is a batch of it.
    pub fn block(&mut self, b: &RxBlock, ch: usize, audio: &mut Vec<f32>) {
        if ch >= b.nch.max(1) {
            return; // a block from before a change of the channels
        }
        // (each sample is in another cache line)
        let ahead = |k: usize| prefetch(b.iq.as_ptr().wrapping_add(k + 4 * b.nch));
        let iq = b.iq[ch.min(b.iq.len())..].iter().step_by(b.nch.max(1));
        self.process(
            iq.enumerate().map(|(k, &s)| {
                ahead(ch + k * b.nch);
                s
            }),
            audio,
        );
    }

    /// The same for `iq` (channel samples).
    pub fn process(&mut self, iq: impl IntoIterator<Item = Iq32>, audio: &mut Vec<f32>) {
        self.held.extend(iq);
        if self.held.len() < self.batch * self.r {
            return;
        }
        let part = PART * self.r;
        let whole = self.held.len() / part * part;
        self.batch = BATCH;
        BUFFERS.with_borrow_mut(|b| {
            let held = &self.held[..whole];
            if self.dec.passes_through() {
                // the channel is at the audio rate already
                self.half.process(held, split_iq, b, audio);
            } else {
                b.iq.clear();
                b.iq.extend(held.iter().map(|&s| rx_to_c32(s)));
                let mut out = std::mem::take(&mut b.out);
                out.clear();
                self.dec.process(&b.iq, &mut out);
                self.half.process(&out, split, b, audio);
                b.out = out;
            }
        });
        self.held.drain(..whole);
    }
}

/// What a batch is worked on in, warm in the cache for the next channel's.
#[derive(Default)]
struct Buffers {
    iq: Vec<C32>,
    out: Vec<C32>,
    /// Im m of the even and of the odd samples, Re m of the even and the
    /// odd ones (see [`HalfBand`]), from the oldest one a filter needs.
    m: [Vec<f32>; 4],
    y: [Vec<f32>; 2],
}

thread_local! {
    static BUFFERS: RefCell<Buffers> = RefCell::default();
}

/// The ±3 kHz lowpass, the shift and the real part in one, without a
/// change of rate. At a quarter of the rate every other tap of the lowpass
/// is zero but the centre one (1/2), so with m(n) = z(n) j^n an output is
///
///   y(n) = Re m(n) / 2 - sum over odd d of h(d) s(d) Im m(n - d)
///
/// (j^d = j s(d)): an odd one takes Im m of even samples, an even one of
/// odd samples: two real filters over every other sample.
struct HalfBand {
    fir: RealFir,
    /// The end of the last batch's `Buffers::m`, one after the other.
    tail: Vec<f32>,
}

/// Taps that aren't zero, the centre one aside: 70 dB from 276 Hz beyond
/// the edge on.
const TAPS: usize = 48;

impl HalfBand {
    fn new() -> Self {
        let h = lowpass(2 * TAPS - 1, 0.25, 70.0);
        let taps: [f32; TAPS] = std::array::from_fn(|t| {
            // d = TAPS - 1 - 2 t, and j^d = -j where d mod 4 is 3
            let s = if (5 * TAPS - 1 - 2 * t) % 4 == 1 {
                -1.0
            } else {
                1.0
            };
            h[2 * t] as f32 * s
        });
        let fir = RealFir::new(&taps);
        let tail = vec![0.0; 4 * fir.before()];
        HalfBand { fir, tail }
    }

    fn reset(&mut self) {
        self.tail.fill(0.0);
    }

    /// The audio of `z`, a multiple of [`PART`] samples.
    fn process<T>(
        &mut self,
        z: &[T],
        split: impl Fn(&[T], [&mut [f32]; 4]),
        b: &mut Buffers,
        audio: &mut Vec<f32>,
    ) {
        assert!(z.len().is_multiple_of(PART));
        let pairs = z.len() / 2;
        let before = self.fir.before();
        for (m, tail) in b.m.iter_mut().zip(self.tail.chunks_exact(before)) {
            m.resize(before + pairs + 4, 0.0);
            m[..before].copy_from_slice(tail);
        }
        split(z, b.m.each_mut().map(|m| &mut m[before..][..pairs]));
        for (y, m) in b.y.iter_mut().zip(&b.m) {
            y.resize(pairs, 0.0);
            self.fir.run(m, y);
        }
        // the centre taps: (TAPS - 1) / 2 pairs back, rounded either way
        let at = before - TAPS / 2;
        let from = audio.len();
        audio.resize(from + 2 * pairs, 0.0);
        join(
            [&b.m[3][at..][..pairs], &b.m[2][at + 1..][..pairs]],
            [&b.y[0], &b.y[1]],
            &mut audio[from..],
        );
        for (m, tail) in b.m.iter().zip(self.tail.chunks_exact_mut(before)) {
            tail.copy_from_slice(&m[pairs..][..before]);
        }
    }
}

/// m(n) = z(n) j^n by parts: Im m of the even and of the odd samples, Re m
/// of the even and the odd ones.
fn split(z: &[C32], m: [&mut [f32]; 4]) {
    assert!(z.len().is_multiple_of(8) && m.iter().all(|m| 2 * m.len() == z.len()));
    for (k, z) in z.as_chunks::<4>().0.iter().enumerate() {
        // (z, j z, -z, -j z)
        (m[0][2 * k], m[0][2 * k + 1]) = (z[0].im, -z[2].im);
        (m[1][2 * k], m[1][2 * k + 1]) = (z[1].re, -z[3].re);
        (m[2][2 * k], m[2][2 * k + 1]) = (z[0].re, -z[2].re);
        (m[3][2 * k], m[3][2 * k + 1]) = (-z[1].im, z[3].im);
    }
}

/// The same of a channel's samples as they come.
fn split_iq(z: &[Iq32], m: [&mut [f32]; 4]) {
    assert!(z.len().is_multiple_of(8) && m.iter().all(|m| 2 * m.len() == z.len()));
    #[cfg(target_arch = "arm")]
    // SAFETY: z.len() (a multiple of 8) samples in z, half as many in each m
    unsafe {
        if !z.is_empty() {
            let scale = rx_to_c32(Iq32 { i: 1, q: 0 }).re;
            neon::split(z.as_ptr(), scale, m.map(|m| m.as_mut_ptr()), z.len() / 8);
        }
    }
    #[cfg(not(target_arch = "arm"))]
    {
        let [a, b, c, d] = m;
        for (k, z) in z.as_chunks::<8>().0.iter().enumerate() {
            let part = 4 * k..4 * k + 4;
            split(
                &z.map(rx_to_c32),
                [
                    &mut a[part.clone()],
                    &mut b[part.clone()],
                    &mut c[part.clone()],
                    &mut d[part],
                ],
            );
        }
    }
}

/// `out[2 k + i] = c[i][k] / 2 + y[i][k]`.
fn join(c: [&[f32]; 2], y: [&[f32]; 2], out: &mut [f32]) {
    let n = out.len() / 2;
    assert!(n.is_multiple_of(4) && out.len() == 2 * n);
    assert!(c.iter().chain(&y).all(|v| v.len() == n));
    #[cfg(target_arch = "arm")]
    // SAFETY: n (a multiple of 4) floats in each, 2 n in out
    unsafe {
        if n > 0 {
            let (c, y) = (c.map(|v| v.as_ptr()), y.map(|v| v.as_ptr()));
            neon::join(c, y, out.as_mut_ptr(), n / 4);
        }
    }
    #[cfg(not(target_arch = "arm"))]
    for (k, o) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        *o = std::array::from_fn(|i| 0.5 * c[i][k] + y[i][k]);
    }
}

/// The same in NEON code (inline assembly for the reasons given in
/// `web888-fft`), in d0-d15 only.
#[cfg(target_arch = "arm")]
mod neon {
    use std::arch::asm;
    use web888_radio::Iq32;

    /// # Safety
    /// `z` holds 8 c samples, each of `m` 4 c floats; c > 0.
    pub unsafe fn split(z: *const Iq32, scale: f32, m: [*mut f32; 4], c: usize) {
        let scale = [scale, -scale, scale, -scale];
        unsafe {
            asm!(
                ".fpu neon",
                "vld1.32 {{d8-d9}}, [{s}]",
                "vneg.f32 q5, q4",
                "2:",
                "pld [{z}, #192]",
                "pld [{z}, #224]",
                "vld2.32 {{d0-d3}}, [{z}]!",
                "vld2.32 {{d4-d7}}, [{z}]!",
                // re in q0, q2, im in q1, q3: even ones, then odd ones
                "vuzp.32 q0, q2",
                "vuzp.32 q1, q3",
                "vcvt.f32.s32 q0, q0",
                "vcvt.f32.s32 q1, q1",
                "vcvt.f32.s32 q2, q2",
                "vcvt.f32.s32 q3, q3",
                "vmul.f32 q0, q0, q4",
                "vmul.f32 q1, q1, q4",
                "vmul.f32 q2, q2, q4",
                "vmul.f32 q3, q3, q5",
                "subs {c}, {c}, #1",
                "vst1.32 {{d2-d3}}, [{a}]!",
                "vst1.32 {{d4-d5}}, [{b}]!",
                "vst1.32 {{d0-d1}}, [{d}]!",
                "vst1.32 {{d6-d7}}, [{e}]!",
                "bne 2b",
                s = in(reg) scale.as_ptr(),
                z = inout(reg) z => _,
                a = inout(reg) m[0] => _,
                b = inout(reg) m[1] => _,
                d = inout(reg) m[2] => _,
                e = inout(reg) m[3] => _,
                c = inout(reg) c => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _, out("d10") _, out("d11") _,
            );
        }
    }

    /// # Safety
    /// Each of `x` and `y` holds 4 c floats, `o` 8 c; c > 0.
    pub unsafe fn join(x: [*const f32; 2], y: [*const f32; 2], o: *mut f32, c: usize) {
        unsafe {
            asm!(
                ".fpu neon",
                "vmov.f32 q4, #0.5",
                "2:",
                "vld1.32 {{d0-d1}}, [{y0}]!",
                "vld1.32 {{d2-d3}}, [{y1}]!",
                "vld1.32 {{d4-d5}}, [{x0}]!",
                "vld1.32 {{d6-d7}}, [{x1}]!",
                "vmla.f32 q0, q2, q4",
                "vmla.f32 q1, q3, q4",
                "subs {c}, {c}, #1",
                "vst2.32 {{d0-d3}}, [{o}]!",
                "bne 2b",
                x0 = inout(reg) x[0] => _,
                x1 = inout(reg) x[1] => _,
                y0 = inout(reg) y[0] => _,
                y1 = inout(reg) y[1] => _,
                o = inout(reg) o => _,
                c = inout(reg) c => _,
                out("d0") _, out("d1") _, out("d2") _, out("d3") _,
                out("d4") _, out("d5") _, out("d6") _, out("d7") _,
                out("d8") _, out("d9") _,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use web888_radio::RX_SINE_FULL_SCALE;

    fn iq(re: f64, im: f64) -> Iq32 {
        Iq32 {
            i: (re * RX_SINE_FULL_SCALE).round() as i32,
            q: (im * RX_SINE_FULL_SCALE).round() as i32,
        }
    }

    /// Audio of a carrier `f` Hz from the dial, blocks of odd lengths.
    fn carrier(fs: f64, f: f64) -> Vec<f32> {
        let x: Vec<Iq32> = (0..(4.0 * fs) as usize)
            .map(|n| {
                let p = 2.0 * std::f64::consts::PI * (f - OFFSET_HZ) * n as f64 / fs;
                iq(p.cos(), p.sin())
            })
            .collect();
        let mut u = UsbAudio::new(fs);
        let mut a = vec![];
        for b in x.chunks(37) {
            u.process(b.iter().copied(), &mut a);
        }
        assert!((48_000 - BATCH..=48_000).contains(&a.len()));
        a
    }

    /// Amplitude at `hz`.
    fn level(a: &[f32], hz: f64) -> f64 {
        let a = &a[12_000..36_000];
        let (mut re, mut im) = (0.0, 0.0);
        for (n, &v) in a.iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * hz * n as f64 / AUDIO_RATE;
            re += v as f64 * ph.cos();
            im += v as f64 * ph.sin();
        }
        2.0 * (re * re + im * im).sqrt() / a.len() as f64
    }

    /// What is above the dial comes out at its frequency and nowhere else;
    /// what is as far below it doesn't come out, at either channel rate.
    #[test]
    fn above_the_dial_only() {
        for fs in [12_000.0, 48_000.0] {
            for f in [300.0, 1_000.0, 1_500.0, 2_700.0, 4_000.0, 5_500.0] {
                let a = carrier(fs, f);
                assert!((level(&a, f) - 1.0).abs() < 0.01, "{fs} {f}");
                assert!(level(&a, 6_000.0 - f) < 1e-3, "{fs} {f}");
            }
            for f in [300.0, 1_000.0, 1_500.0, 1_800.0, 2_700.0] {
                let v = level(&carrier(fs, -f), f);
                assert!(v < 1e-3, "{fs} -{f}: {v}");
            }
        }
    }

    /// After a reset the audio is as from a new one.
    #[test]
    fn reset_is_new() {
        for fs in [12_000.0, 48_000.0] {
            let x: Vec<Iq32> = (0..4001)
                .map(|n| iq((n as f64 * 0.7).sin(), (n as f64 * 0.31).cos()))
                .collect();
            let (mut used, mut new) = (UsbAudio::new(fs), UsbAudio::new(fs));
            let (mut a, mut b) = (vec![], vec![]);
            used.process(x[..1777].iter().copied(), &mut a);
            used.reset();
            a.clear();
            used.process(x.iter().copied(), &mut a);
            new.process(x.iter().copied(), &mut b);
            assert_eq!(a, b, "{fs}");
        }
    }

    /// A block's channel gives the same audio as its samples one by one,
    /// whatever the block lengths.
    #[test]
    fn blocks_are_the_samples() {
        let (mut a, mut b) = (UsbAudio::new(AUDIO_RATE), UsbAudio::new(AUDIO_RATE));
        let (mut x, mut y) = (vec![], vec![]);
        let mut v = 1i32;
        let mut all = 0;
        for frames in [1usize, 2, 3, 64, 5, 0, 7, 128, 1, 700, 64, 300, 64, 64] {
            all += frames;
            let iq: Vec<Iq32> = (0..3 * frames)
                .map(|_| {
                    v = v.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    Iq32 {
                        i: v >> 4,
                        q: v.rotate_left(9) >> 4,
                    }
                })
                .collect();
            let block = RxBlock {
                nch: 3,
                iq,
                ..Default::default()
            };
            a.block(&block, 1, &mut x);
            for s in block.channel(1) {
                b.process([s], &mut y);
            }
        }
        // (their batches end in other places)
        let n = x.len().min(y.len());
        assert!(n > all - BATCH && x.len().max(y.len()) <= all);
        for (a, b) in x.iter().zip(&y) {
            assert!((a - b).abs() < 1e-5, "{a} {b}");
        }
    }
}
