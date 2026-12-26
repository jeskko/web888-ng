// SPDX-License-Identifier: GPL-3.0-or-later
//! FreeDV RADE V2, receiving: digital voice over HF whose modem and codec
//! are one neural network (Rowe and Valin, 2024-2026). 12 kHz audio of a
//! USB or LSB channel in, speech at 16 kHz out.
//!
//! The modem and the networks are ports of FreeDV's `rade_c`, the vocoder
//! of libopus's FARGAN; the weights are theirs (NOTICE-rade.md).

mod fargan;
mod modem;
mod net;
mod nn;
mod text;

pub use fargan::{FEATURES, FRAME, Fargan};
pub use modem::{Block, Modem, Status};
pub use net::FRAMES;
pub use nn::{BadWeights, Blob};
pub use text::Text;

use num_complex::Complex32;

/// The receiver's weights, and the vocoder's.
pub static MODEL: &[u8] = include_bytes!("../model/rade-v2.bin");
pub static VOCODER: &[u8] = include_bytes!("../model/fargan.bin");

/// The rate of `Receiver::push`'s audio, and of its speech.
pub const FS_IN: u32 = 12_000;
pub const FS_OUT: u32 = 16_000;

/// 12 to 8 kHz: a windowed-sinc low-pass at 24 kHz, every third sample.
struct Resampler {
    h: [f32; Self::N],
    x: Vec<f32>,
    /// The next output's place, in samples of 24 kHz from `x[0]`.
    at: usize,
}

impl Resampler {
    const N: usize = 96;

    fn new() -> Self {
        let mut h = [0f32; Self::N];
        let mid = (Self::N - 1) as f64 / 2.0;
        for (i, h) in h.iter_mut().enumerate() {
            let t = i as f64 - mid;
            let w = 0.5 - 0.5 * (std::f64::consts::TAU * (i as f64 + 0.5) / Self::N as f64).cos();
            // -6 dB at 3.2 kHz, and twice for the zeros between samples
            let x = std::f64::consts::PI * t * 6400.0 / 24_000.0;
            *h = (2.0 * 6400.0 / 24_000.0 * x.sin() / x * w) as f32;
        }
        Self {
            h,
            x: vec![0.0; Self::N / 2],
            at: Self::N,
        }
    }

    fn push(&mut self, x: &[f32], out: &mut Vec<Complex32>) {
        self.x.extend_from_slice(x);
        while self.at < 2 * self.x.len() {
            // the samples at even places of 24 kHz are the input's
            let (last, first) = (self.at / 2, self.at % 2);
            let taps = self.h[first..].iter().step_by(2);
            let y: f32 = taps
                .zip(self.x[..=last].iter().rev())
                .map(|(h, x)| h * x)
                .sum();
            out.push(Complex32::new(y, 0.0));
            self.at += 3;
        }
        let gone = (self.at / 2 + 1)
            .saturating_sub(Self::N / 2)
            .min(self.x.len());
        self.x.drain(..gone);
        self.at -= 2 * gone;
    }
}

/// What is heard while there is no signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Between {
    /// Nothing: only the speech comes out.
    Nothing,
    Silence,
    /// The radio's own sound (to 3 kHz).
    Radio,
}

/// A receiver of one channel.
pub struct Receiver {
    resampler: Resampler,
    modem: Modem,
    vocoder: Fargan,
    pub between: Between,
    double: Double,
    /// The last sample put out, whether it was speech, and what is left of
    /// the step to another source.
    last: f32,
    spoke: bool,
    step: f32,
    x: Vec<Complex32>,
    overs: u32,
    text: Text,
    call: String,
}

/// 8 to 16 kHz: a half-band low-pass.
struct Double {
    h: [f32; Self::N],
    x: [f32; Self::N],
}

impl Double {
    /// Taps on each half: those between the input's samples (the others
    /// are the samples themselves).
    const N: usize = 24;

    fn new() -> Self {
        Self {
            h: std::array::from_fn(|i| {
                let t = std::f32::consts::PI * (i as f32 + 0.5 - Self::N as f32 / 2.0);
                t.sin() / t * (0.5 + 0.5 * (2.0 * t / Self::N as f32).cos())
            }),
            x: [0.0; Self::N],
        }
    }

    fn push(&mut self, x: f32) -> [f32; 2] {
        self.x.rotate_left(1);
        self.x[Self::N - 1] = x;
        let between = self.x.iter().zip(&self.h).map(|(x, h)| x * h).sum();
        [self.x[Self::N / 2 - 1], between]
    }
}

impl Receiver {
    pub fn new(between: Between) -> Result<Self, BadWeights> {
        Ok(Self {
            resampler: Resampler::new(),
            modem: Modem::new(&Blob::parse(MODEL)?)?,
            vocoder: Fargan::new(VOCODER)?,
            between,
            double: Double::new(),
            last: 0.0,
            spoke: false,
            step: 0.0,
            x: Vec::new(),
            overs: 0,
            text: Text::default(),
            call: String::new(),
        })
    }

    /// Audio of any length and level (12 kHz, full scale ±1); adds what is
    /// to be heard (16 kHz) to `out`: the speech while in sync, else what
    /// `between` says. Over time as much comes out as goes in (but for
    /// `Between::Nothing`).
    pub fn push(&mut self, audio: &[f32], out: &mut Vec<f32>) {
        self.resampler.push(audio, &mut self.x);
        let mut x = std::mem::take(&mut self.x);
        let mut at = 0;
        while x.len() - at >= self.modem.need() {
            let block = &mut x[at..at + self.modem.need()];
            at += block.len();
            let radio: Vec<f32> = block.iter().flat_map(|v| self.double.push(v.re)).collect();
            let was = self.modem.status().sync;
            let b = self.modem.push(block);
            let is = self.modem.status().sync;
            if is && !was {
                self.vocoder.reset();
                self.overs += 1;
                self.text.restart();
                self.call.clear();
            }
            // a signal on the wrong carriers has another's bits
            let s = self.modem.status();
            if b.features.is_some()
                && s.mistuned == 0
                && let Some(t) = self.text.push(s.bit)
            {
                self.call = t;
            }
            for f in b.features.iter().flatten() {
                let mut pcm = [0f32; FRAME];
                self.vocoder.synthesize(&mut pcm, f);
                pcm.iter_mut().for_each(|v| *v = v.clamp(-1.0, 1.0));
                self.emit(&pcm, true, out);
            }
            if !was || !is {
                match self.between {
                    Between::Nothing => {}
                    Between::Silence => self.emit(&vec![0.0; radio.len()], false, out),
                    Between::Radio => self.emit(&radio, false, out),
                }
            }
        }
        x.drain(..at);
        self.x = x;
    }

    /// Puts out `x`; a step to another source fades over some 5 ms.
    fn emit(&mut self, x: &[f32], speech: bool, out: &mut Vec<f32>) {
        if speech != self.spoke {
            self.spoke = speech;
            self.step = self.last - x[0];
        }
        for &v in x {
            self.last = v + self.step;
            self.step *= 0.95;
            out.push(self.last);
        }
    }

    pub fn status(&self) -> Status {
        self.modem.status()
    }

    /// What the sender of this over, or of the last one, calls itself: a
    /// call sign in practice; empty until it is certain ([`Text`]).
    pub fn call(&self) -> &str {
        &self.call
    }

    /// Times the receiver found a signal.
    pub fn overs(&self) -> u32 {
        self.overs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples() {
        let run = |hz: f32, block: usize| -> Vec<f32> {
            let x: Vec<f32> = (0..12_000)
                .map(|i| (std::f32::consts::TAU * hz * i as f32 / 12e3).sin())
                .collect();
            let (mut r, mut y) = (Resampler::new(), Vec::new());
            x.chunks(block).for_each(|x| r.push(x, &mut y));
            y.iter().map(|v| v.re).collect()
        };
        let y = run(1500.0, 512);
        assert!((7970..=8020).contains(&y.len()), "{}", y.len());
        // a sine of 1500 Hz at 8 kHz, all of its power
        let c: Complex32 = y[100..7780]
            .iter()
            .enumerate()
            .map(|(i, v)| v * Complex32::cis(-std::f32::consts::TAU * 1500.0 / 8e3 * i as f32))
            .sum();
        assert!(
            (c.norm() / 7680.0 - 0.5).abs() < 0.01,
            "{}",
            c.norm() / 7680.0
        );
        // the blocks don't matter; what would alias is gone
        assert_eq!(y, run(1500.0, 7));
        assert!(run(5000.0, 512)[100..7800].iter().all(|v| v.abs() < 0.01));
    }

    #[test]
    fn the_radio_between_overs() {
        let x: Vec<f32> = (0..24_000)
            .map(|i| 0.1 * (std::f32::consts::TAU * 700.0 * i as f32 / 12e3).sin())
            .collect();
        for (between, amp, len) in [
            (Between::Radio, 0.1, 32_000),
            (Between::Silence, 0.0, 32_000),
            (Between::Nothing, 0.0, 0),
        ] {
            let mut r = Receiver::new(between).unwrap();
            let mut y = Vec::new();
            x.chunks(512).for_each(|x| r.push(x, &mut y));
            assert!(y.len().abs_diff(len) < 400, "{between:?}: {}", y.len());
            assert_eq!(r.overs(), 0);
            // the same sine at 16 kHz, nothing else
            let y = &y[y.len().min(1000)..];
            let w = |k: usize| Complex32::cis(-std::f32::consts::TAU * 700.0 / 16e3 * k as f32);
            let n = (y.len() / 160 * 160).max(1);
            let c: Complex32 = y
                .iter()
                .take(n)
                .enumerate()
                .map(|(k, v)| v * w(k))
                .sum::<Complex32>()
                * 2.0
                / n as f32;
            assert!((c.norm() - amp).abs() < 0.002, "{between:?}: {}", c.norm());
            let rest = y
                .iter()
                .enumerate()
                .take(n)
                .map(|(k, v)| (v - (c * w(k).conj()).re).powi(2))
                .sum::<f32>();
            assert!((rest / n as f32).sqrt() < 0.001, "{between:?}: {rest}");
        }
    }

    #[test]
    fn speaks() {
        // a vowel's features: voiced, at a steady pitch
        let mut f = [0f32; FEATURES];
        (f[0], f[1], f[18], f[19]) = (2.0, 2.0, 0.0, 0.4);
        let mut v = Fargan::new(VOCODER).unwrap();
        let mut out = Vec::new();
        for _ in 0..50 {
            let mut pcm = [0f32; FRAME];
            v.synthesize(&mut pcm, &f);
            out.extend(pcm);
        }
        let x = &out[3200..];
        let power = x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32;
        assert!(power > 1e-6 && power < 1.0, "{power}");
        // its period: 256 / 2^1.5 samples
        let corr = |lag: usize| x.iter().zip(&x[lag..]).map(|(a, b)| a * b).sum::<f32>();
        let best = (40..200)
            .max_by(|&a, &b| corr(a).total_cmp(&corr(b)))
            .unwrap();
        assert!((88..=93).contains(&best), "{best}");
    }
}
