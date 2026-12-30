// SPDX-License-Identifier: GPL-3.0-or-later
//! Calls as audio, for tests.

use crate::RATE;
use crate::text::{CODES, FILL, HEAD, MASKS, Robust, SYNC, crc};

/// Bits, and how many a second.
pub type Bits = Vec<(bool, u32)>;

fn bits(b: &[u8], baud: u32) -> Bits {
    b.iter()
        .flat_map(|y| (0..8).map(move |i| (y >> i & 1 != 0, baud)))
        .collect()
}

/// A call: the address at 100 and most of it again at 200 Bd.
pub fn call(to: &str, long: bool) -> Bits {
    let mut a = [FILL; 8];
    a[..to.len()].copy_from_slice(to.as_bytes());
    if long {
        a[0] ^= 0xff;
    }
    let mut out = bits(&[SYNC], 100);
    out.extend(bits(&a, 100));
    out.extend(bits(&a[..6], 200));
    out
}

/// A robust call, or a free signal.
pub fn robust(kind: Robust, name: &str) -> Bits {
    let v = format!("{name:8}")
        .bytes()
        .rev()
        .fold(0u64, |v, c| v << 6 | (c - 32) as u64);
    let mut c = v.to_le_bytes()[..6].to_vec();
    c.extend((!crc(&c)).to_le_bytes());
    let mask = MASKS.iter().find(|m| m.0 == kind).unwrap().1;
    let (g, h) = (!c[6], !c[7]);
    let a = [
        c[0] ^ g,
        c[1] ^ h,
        c[2] ^ !g,
        c[3] ^ !h,
        c[4] ^ g,
        c[5] ^ h,
        g,
        h,
        !g,
        !h,
        g,
    ];
    bits(&a.map(|y| y ^ mask), 100)
}

/// A packet with text a call sign can hold.
pub fn packet(text: &str, count: u8, fast: bool) -> Bits {
    let code = |c| CODES.iter().find(|(d, _)| *d == c).unwrap().1;
    let mut data = vec![0u8; if fast { 20 } else { 8 }];
    for (i, b) in text.bytes().flat_map(|c| code(c).bytes()).enumerate() {
        data[i / 8] |= (b & 1) << (i % 8);
    }
    data.push(0x14 | count & 3);
    data.extend((!crc(&data)).to_le_bytes());
    data.insert(0, HEAD);
    bits(&data, if fast { 200 } else { 100 })
}

/// Adds them to audio from `at` seconds on, their middle at `centre` Hz.
pub fn add(x: &mut [f32], at: f64, b: &Bits, centre: f64, inverted: bool, level: f32) {
    let (mut phase, mut t) = (0.0f64, at);
    for &(one, baud) in b {
        let f = centre + if one != inverted { -100.0 } else { 100.0 };
        let end = t + 1.0 / baud as f64;
        for y in &mut x[(t * RATE).round() as usize..(end * RATE).round() as usize] {
            phase += std::f64::consts::TAU * f / RATE;
            *y += level * phase.sin() as f32;
        }
        t = end;
    }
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
