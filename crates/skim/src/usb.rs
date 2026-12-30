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

use web888_dsp::decim::Decimator;
use web888_dsp::fir::{dot_real, lowpass};
use web888_dsp::{C32, rx_to_c32};
use web888_radio::RxBlock;

pub const AUDIO_RATE: f64 = 12_000.0;
/// The channel is tuned this far above the dial.
pub const OFFSET_HZ: f64 = 3_000.0;

pub struct UsbAudio {
    dec: Decimator,
    half: HalfBand,
    buf: Vec<C32>,
    out: Vec<C32>,
}

impl UsbAudio {
    pub fn new(rx_rate: f64) -> Self {
        let r = (rx_rate / AUDIO_RATE).round() as usize;
        assert!(
            (rx_rate - AUDIO_RATE * r as f64).abs() < 1.0,
            "rx rate must be a multiple of 12 kS/s"
        );
        UsbAudio {
            dec: Decimator::new(rx_rate, r, 2_900.0, 80.0),
            half: HalfBand::new(),
            buf: vec![],
            out: vec![],
        }
    }

    /// Start over after a gap. The filters stay: designing them costs the
    /// A9 far more than a block's audio.
    pub fn reset(&mut self) {
        self.dec.reset();
        self.half.reset();
    }

    /// Append the audio of channel `ch` of a block to `audio`.
    pub fn block(&mut self, b: &RxBlock, ch: usize, audio: &mut Vec<f32>) {
        if ch >= b.nch.max(1) {
            return; // a block from before a change of the channels
        }
        self.process(b.channel(ch).map(rx_to_c32), audio);
    }

    /// Append the audio of `iq` (channel samples) to `audio`.
    pub fn process(&mut self, iq: impl IntoIterator<Item = C32>, audio: &mut Vec<f32>) {
        if self.dec.passes_through() {
            // the channel is at the audio rate already
            return self.half.process(iq, audio);
        }
        self.buf.clear();
        self.buf.extend(iq);
        self.out.clear();
        self.dec.process(&self.buf, &mut self.out);
        self.half.process(self.out.iter().copied(), audio);
    }
}

/// The ±3 kHz lowpass, the shift and the real part in one, without a
/// change of rate. At a quarter of the rate every other tap of the lowpass
/// is zero but the centre one (1/2), so with m(n) = z(n) j^n an output is
///
///   y(n) = Re m(n) / 2 - sum over odd d of h(d) s(d) Im m(n - d)
///
/// (j^d = j s(d)): an odd one takes Im m of even samples, an even one of
/// odd samples. With the samples in pairs, one sum over pairs gives two
/// outputs.
struct HalfBand {
    taps: [f32; TAPS],
    /// Im m and Re m of the samples in pairs, the last TAPS - 1 kept.
    im: Vec<C32>,
    re: Vec<C32>,
    /// The first sample of a pair, waiting for the other.
    first: Option<C32>,
    /// Whether the next pair's shift is by j^2 more.
    minus: bool,
}

/// Taps that aren't zero, the centre one aside: 70 dB from 276 Hz beyond
/// the edge on. (A multiple of 8: what `dot_real` does fast on the A9.)
const TAPS: usize = 48;

impl HalfBand {
    fn new() -> Self {
        let h = lowpass(2 * TAPS - 1, 0.25, 70.0);
        let taps = std::array::from_fn(|t| {
            // d = TAPS - 1 - 2 t, and j^d = -j where d mod 4 is 3
            let s = if (5 * TAPS - 1 - 2 * t) % 4 == 1 {
                -1.0
            } else {
                1.0
            };
            h[2 * t] as f32 * s
        });
        HalfBand {
            taps,
            im: vec![C32::default(); TAPS - 1],
            re: vec![C32::default(); TAPS - 1],
            first: None,
            minus: false,
        }
    }

    fn reset(&mut self) {
        for v in [&mut self.im, &mut self.re] {
            v.clear();
            v.resize(TAPS - 1, C32::default());
        }
        self.first = None;
        self.minus = false;
    }

    fn process(&mut self, iq: impl IntoIterator<Item = C32>, audio: &mut Vec<f32>) {
        for z in iq {
            let Some(a) = self.first.take() else {
                self.first = Some(z);
                continue;
            };
            let s = if self.minus { -1.0 } else { 1.0 };
            self.minus = !self.minus;
            self.im.push(C32::new(a.im * s, z.re * s));
            self.re.push(C32::new(a.re * s, -z.im * s));
        }
        let pairs = self.im.len() - (TAPS - 1);
        audio.reserve(2 * pairs);
        for k in 0..pairs {
            let y = dot_real(&self.im[k..k + TAPS], &self.taps);
            audio.push(0.5 * self.re[k + TAPS / 2 - 1].im + y.re);
            audio.push(0.5 * self.re[k + TAPS / 2].re + y.im);
        }
        self.im.drain(..pairs);
        self.re.drain(..pairs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use web888_radio::Iq32;

    /// Audio of a carrier `f` Hz from the dial, blocks of odd lengths.
    fn carrier(fs: f64, f: f64) -> Vec<f32> {
        let x: Vec<C32> = (0..(4.0 * fs) as usize)
            .map(|n| {
                let p = 2.0 * std::f64::consts::PI * (f - OFFSET_HZ) * n as f64 / fs;
                C32::new(p.cos() as f32, p.sin() as f32)
            })
            .collect();
        let mut u = UsbAudio::new(fs);
        let mut a = vec![];
        for b in x.chunks(37) {
            u.process(b.iter().copied(), &mut a);
        }
        assert!(a.len().abs_diff(48_000) <= 1);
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
            let x: Vec<C32> = (0..4001)
                .map(|n| C32::new((n as f32 * 0.7).sin(), (n as f32 * 0.31).cos()))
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
        for frames in [1usize, 2, 3, 64, 5, 0, 7, 128, 1] {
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
            for s in block.channel(1).map(rx_to_c32) {
                b.process([s], &mut y);
            }
        }
        assert_eq!(x.len(), 210); // (the last one waits for its pair)
        assert_eq!(x, y);
    }
}
