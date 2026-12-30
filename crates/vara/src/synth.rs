// SPDX-License-Identifier: GPL-3.0-or-later
//! Frames for tests.

use crate::level::Level;
use crate::rnd::{Rnd, WHITENING};
use crate::{RATE, crc16, turbo};

/// The value sent for each pattern of a symbol's bits.
pub(crate) const GRAY: [usize; 16] = [0, 1, 3, 2, 7, 6, 4, 5, 15, 14, 12, 13, 8, 9, 11, 10];

/// The whitening sequence.
pub(crate) fn whitening(n: usize) -> Vec<bool> {
    let mut r = Rnd(WHITENING);
    (0..n).map(|_| r.draw(2) == 1).collect()
}

/// The tones of `body` (short of the level's bytes by the two of the
/// checksum, which are added).
pub fn tones(level: &Level, body: &[u8]) -> Vec<u16> {
    assert_eq!(body.len() + 2, level.bytes());
    let mut b = body.to_vec();
    b.extend(crc16(body).to_be_bytes());
    let mut info: Vec<bool> = b
        .iter()
        .flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1))
        .zip(whitening(b.len() * 8))
        .map(|(a, w)| a != w)
        .collect();
    info.resize(level.turbo.len(), false);
    of_bits(level, &info)
}

/// The tones of (whitened) information bits.
pub(crate) fn of_bits(level: &Level, info: &[bool]) -> Vec<u16> {
    let coded = turbo::encode(info, level);
    let mut sent = level.channel.iter().map(|&i| coded[i as usize]);
    (0..level.symbols)
        .map(|i| {
            let v = match level.pilots.iter().find(|p| p.0 == i) {
                Some(p) => p.1,
                None => {
                    GRAY[(0..level.bits).fold(0, |v, _| v << 1 | sent.next().unwrap() as usize)]
                }
            };
            level.tones[i][v]
        })
        .collect()
}

/// A chat program's beacon (`kind` 2) or CQ (1), as the body of a frame of
/// `n` bytes (without the checksum).
pub fn chat(kind: u8, call: &str, grid: &str, n: usize) -> Vec<u8> {
    let text = format!("{kind}  {grid:6}{call:7}    ");
    let mut bits: Vec<u8> = text
        .bytes()
        .flat_map(|c| (0..7).rev().map(move |i| c >> i & 1))
        .collect();
    let fill = 1 - bits[bits.len() - 1];
    while !bits.len().is_multiple_of(8) {
        bits.push(fill);
    }
    let mut out = vec![0x21];
    out.extend(bits.chunks(8).map(|b| b.iter().fold(0, |v, b| v << 1 | b)));
    out.push(0x14);
    out.resize(n, 0);
    out
}

/// A call in six bits a letter, the last six bits `end`.
pub fn packed(call: &str, end: u8) -> Vec<u8> {
    let code = |c: u8| if c.is_ascii_digit() { c - b'0' + 27 } else { c - b'A' + 1 } as u64;
    let v = (0..7).fold(0u64, |v, i| {
        v << 6 | call.as_bytes().get(i).map_or(0, |&c| code(c))
    });
    (v << 6 | end as u64).to_be_bytes()[2..].to_vec()
}

/// Audio of the tones, `offset` Hz off, at amplitude `amp`.
pub fn audio(level: &Level, tones: &[u16], offset: f64, amp: f32) -> Vec<f32> {
    let n = level.sps * 4;
    let mut ph = 0.0f64;
    let mut out = Vec::with_capacity(tones.len() * n);
    for &t in tones {
        let w = std::f64::consts::TAU * (offset + level.spacing() * t as f64) / RATE;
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
