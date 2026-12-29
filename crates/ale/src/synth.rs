// SPDX-License-Identifier: GPL-3.0-or-later
//! ALE transmissions, for tests.

use crate::word::{Preamble, Word};
use crate::{BAUD, RATE, SPACING};

/// An address as words: `first`, then DATA and REP in turn.
pub fn address(first: Preamble, a: &str) -> Vec<Word> {
    extended(first, a, '@')
}

/// A text message (AMD).
pub fn message(text: &str) -> Vec<Word> {
    extended(Preamble::Cmd, text, ' ')
}

fn extended(first: Preamble, a: &str, pad: char) -> Vec<Word> {
    let mut a: Vec<char> = a.chars().collect();
    while !a.len().is_multiple_of(3) {
        a.push(pad);
    }
    a.chunks(3)
        .enumerate()
        .map(|(i, c)| {
            let p = match i {
                0 => first,
                i if i % 2 == 1 => Preamble::Data,
                _ => Preamble::Rep,
            };
            Word::new(p, &c.iter().collect::<String>())
        })
        .collect()
}

/// Audio of `words`, the lowest tone at `f0` Hz: phase-continuous, at
/// amplitude `amp`.
pub fn audio(words: &[Word], f0: f64, amp: f32) -> Vec<f32> {
    let n = (RATE / BAUD) as usize;
    let mut ph = 0.0f64;
    let mut out = Vec::with_capacity(words.len() * 49 * n);
    for t in words.iter().flat_map(|w| w.tones()) {
        let w = std::f64::consts::TAU * (f0 + SPACING * t as f64) / RATE;
        for _ in 0..n {
            out.push(amp * ph.sin() as f32);
            ph = (ph + w) % std::f64::consts::TAU;
        }
    }
    out
}

/// White noise of standard deviation `sigma` added.
pub fn add_noise(x: &mut [f32], sigma: f32, seed: u64) {
    let mut s = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut u = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as f64 / (1u64 << 53) as f64
    };
    for v in x {
        let r = (-2.0 * (1.0 - u()).ln()).sqrt() * (std::f64::consts::TAU * u()).cos();
        *v += sigma * r as f32;
    }
}

/// The noise for an SNR (dB, in 2500 Hz) of a tone of amplitude `amp`.
pub fn sigma(amp: f32, snr: f32) -> f32 {
    let p = amp * amp / 2.0;
    (p / 10f32.powf(snr / 10.0) * (RATE as f32 / 2.0) / 2500.0).sqrt()
}
