// SPDX-License-Identifier: GPL-3.0-or-later
//! Frames as audio, for tests.

use crate::demod::Modem;
use crate::{RATE, crc};

/// A frame with its checksum. `rest`: what follows the control byte.
pub fn frame(from: &str, to: &str, via: &[(&str, bool)], control: u8, rest: &[u8]) -> Vec<u8> {
    let mut b = vec![];
    let mut add = |call: &str, high: bool| {
        let (base, n) = call.split_once('-').unwrap_or((call, "0"));
        b.extend(format!("{base:6}").bytes().map(|c| c << 1));
        b.push(0x60 | n.parse::<u8>().unwrap() << 1 | (high as u8) << 7);
    };
    add(to, true);
    add(from, false);
    for (v, done) in via {
        add(v, *done);
    }
    *b.last_mut().unwrap() |= 1;
    b.push(control);
    b.extend(rest);
    let c = !crc(&b);
    b.extend(c.to_le_bytes());
    b
}

/// Its bits on the air: flags, stuffing and NRZI.
fn bits(frame: &[u8]) -> Vec<bool> {
    let mut raw = vec![];
    let flag = |raw: &mut Vec<bool>| raw.extend((0..8).map(|i| 0x7e >> i & 1 != 0));
    (0..20).for_each(|_| flag(&mut raw));
    let mut ones = 0;
    for b in frame
        .iter()
        .flat_map(|b| (0..8).map(move |i| b >> i & 1 != 0))
    {
        raw.push(b);
        ones = if b { ones + 1 } else { 0 };
        if ones == 5 {
            raw.push(false);
            ones = 0;
        }
    }
    (0..3).for_each(|_| flag(&mut raw));
    let mut state = false;
    raw.into_iter()
        .map(|b| {
            state ^= !b;
            state
        })
        .collect()
}

/// Audio of a frame at `centre` Hz, of amplitude `level`.
pub fn audio(m: Modem, frame: &[u8], centre: f64, level: f32) -> Vec<f32> {
    let bits = bits(frame);
    let mut phase = 0.0f64;
    (0..(bits.len() as f64 * RATE / m.baud()) as usize)
        .map(|n| {
            let up = bits[(n as f64 * m.baud() / RATE) as usize];
            let f = centre + m.shift() / if up { 2.0 } else { -2.0 };
            phase += std::f64::consts::TAU * f / RATE;
            level * phase.sin() as f32
        })
        .collect()
}

/// Add Gaussian noise that gives a tone of amplitude `level` an SNR of
/// `snr` dB in 2500 Hz.
pub fn add_noise(x: &mut [f32], level: f32, snr: f64, seed: u64) {
    let n = level as f64 * level as f64 / 2.0 / 10f64.powf(snr / 10.0);
    let sigma = (n * RATE / 2.0 / 2500.0).sqrt();
    let mut s = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut uniform = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as f64 / (1u64 << 53) as f64
    };
    for x in x {
        let r = (-2.0 * (1.0 - uniform()).ln()).sqrt();
        *x += (sigma * r * (std::f64::consts::TAU * uniform()).cos()) as f32;
    }
}
