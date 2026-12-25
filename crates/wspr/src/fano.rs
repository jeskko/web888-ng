// SPDX-License-Identifier: GPL-3.0-or-later
//! WSPR's K=32, rate 1/2 convolutional code (Layland-Lushbaugh
//! polynomials): the encoder and the soft-decision Fano sequential
//! decoder.
//!
//! Ported from wsprd's `fano.c` (Copyright 1994 Phil Karn KA9Q, minor
//! modifications by Joe Taylor K1JT), as distributed with WSJT-X's wsprd
//! under GPL-3.0-or-later.

const POLY1: u32 = 0xf2d0_5351;
const POLY2: u32 = 0xe461_3c47;

/// The symbol pair (POLY1's parity in bit 1, POLY2's in bit 0) of an
/// encoder state's bits 0-10, 11-21 and 22-31: the code is linear, so a
/// state's is the three's XOR.
static SYMS: [[u8; 2048]; 3] = {
    let mut t = [[0u8; 2048]; 3];
    let mut p = 0;
    while p < 3 {
        let mut k = 0;
        while k < 2048 {
            let s = (k as u32) << (11 * p);
            t[p][k] = (((s & POLY1).count_ones() & 1) << 1 | ((s & POLY2).count_ones() & 1)) as u8;
            k += 1;
        }
        p += 1;
    }
    t
};

#[inline]
fn encode_state(state: u32) -> usize {
    (SYMS[0][(state & 2047) as usize]
        ^ SYMS[1][(state >> 11 & 2047) as usize]
        ^ SYMS[2][(state >> 22) as usize]) as usize
}

/// Encode `data` (high bit first) into 2 symbols per bit.
pub fn encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() * 16);
    let mut state = 0u32;
    for &byte in data {
        for i in (0..8).rev() {
            state = state << 1 | ((byte >> i) & 1) as u32;
            let s = encode_state(state);
            out.push((s >> 1) as u8);
            out.push((s & 1) as u8);
        }
    }
    out
}

/// A node of the code tree (64 bytes: two of the unit's cache lines). The
/// path metric fits 32 bits: a bit's metric is at most a few hundred either
/// way, and the threshold falls by `delta` at most once a cycle (60 x
/// 243 000 at wsprd's settings; the limit is checked in `fano`).
#[derive(Clone, Copy, Default)]
#[repr(C, align(64))]
struct Node {
    /// By the 0-branch's symbol pair: the better branch's metric, the
    /// other's.
    branches: [[i32; 2]; 4],
    /// ... and whether the better one is the 1-branch (a bit per pair).
    ones: u32,
    encstate: u32,
    gamma: i32,
    /// The branches of the state the path came with, and which it took.
    tm: [i32; 2],
    i: u32,
}

/// The nodes' array: a power of two, so an index in it needs no check.
const NODES: usize = 128;

/// What a Fano run found.
pub struct Fano {
    /// Decoded bytes (`nbits / 8` of them).
    pub data: Vec<u8>,
    pub metric: i64,
    pub cycles: u32,
    /// False if it timed out.
    pub ok: bool,
}

/// Decode `symbols` (deinterleaved, 0..255 with 128 = erasure, two per
/// bit) into `nbits` bits; `mettab[sent][received]`, threshold step
/// `delta`, at most `maxcycles` per bit.
pub fn fano(
    symbols: &[u8],
    nbits: usize,
    mettab: &[[i32; 256]; 2],
    delta: i64,
    maxcycles: u32,
) -> Fano {
    assert!((32..NODES).contains(&nbits) && symbols.len() >= 2 * nbits);
    let mut nodes = [Node::default(); NODES];
    let last = nbits - 1;
    let tail = nbits - 31;
    for (k, n) in nodes.iter_mut().take(nbits).enumerate() {
        let (s0, s1) = (symbols[2 * k] as usize, symbols[2 * k + 1] as usize);
        for (l, b) in n.branches.iter_mut().enumerate() {
            // Both polynomials are odd: the 1-branch's symbols complement
            // the 0-branch's.
            let m0 = mettab[l >> 1][s0] + mettab[l & 1][s1];
            let m1 = mettab[1 - (l >> 1)][s0] + mettab[1 - (l & 1)][s1];
            // (the tail is all zeroes)
            if m0 > m1 || k >= tail {
                *b = [m0, m1];
            } else {
                *b = [m1, m0];
                n.ones |= 1 << l;
            }
        }
    }
    nodes[0].tm = nodes[0].branches[0];
    nodes[0].encstate = nodes[0].ones & 1;
    let maxcycles = maxcycles as u64 * nbits as u64;
    // the threshold's lowest (delta per cycle) and the metric's range
    // (nbits pairs of the table's extremes) stay well inside i32
    let worst = mettab
        .iter()
        .flatten()
        .map(|m| m.unsigned_abs() as u64)
        .max()
        .unwrap_or(0);
    assert!(delta as u64 * maxcycles + 2 * worst * nbits as u64 + delta as u64 <= i32::MAX as u64);
    let delta = delta as i32;
    let mut t: i32 = 0;
    let mut np = 0usize;
    let mut gamma = 0i32; // nodes[np]'s
    let mut i: u32 = 1;
    let maxcycles = maxcycles as u32;
    let mut done = false;
    while i <= maxcycles {
        // Look forward
        let n = &nodes[np % NODES];
        let ngamma = gamma + n.tm[(n.i & 1) as usize];
        if ngamma >= t {
            if gamma < t + delta {
                // First visit: tighten the threshold
                while ngamma >= t + delta {
                    t += delta;
                }
            }
            let state = n.encstate << 1;
            np += 1;
            gamma = ngamma;
            let n = &mut nodes[np % NODES];
            n.gamma = ngamma;
            n.encstate = state;
            if np == last + 1 {
                done = true;
                break;
            }
            let pair = encode_state(state) & 3;
            n.tm = n.branches[pair];
            n.encstate |= n.ones >> pair & 1;
            n.i = 0;
            i += 1;
            continue;
        }
        // Threshold violated: look backward
        loop {
            if np == 0 || nodes[(np - 1) % NODES].gamma < t {
                // Can't back up either: relax the threshold and look
                // forward again on the better branch.
                t -= delta;
                let n = &mut nodes[np % NODES];
                n.encstate ^= n.i;
                n.i = 0;
                break;
            }
            np -= 1;
            let n = &mut nodes[np % NODES];
            gamma = n.gamma;
            if np < tail && n.i != 1 {
                n.i = 1;
                n.encstate ^= 1;
                break;
            }
        }
        i += 1;
    }
    let metric = nodes[np.min(nbits)].gamma as i64;
    let data = (0..nbits / 8)
        .map(|b| nodes[7 + 8 * b].encstate as u8)
        .collect();
    Fano {
        data,
        metric,
        cycles: i + 1,
        ok: done && i < maxcycles,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mettab() -> [[i32; 256]; 2] {
        let m = |k: usize| (10.0 * (crate::tables::METRIC[k] as f64 - 0.45)).round() as i32;
        [std::array::from_fn(m), std::array::from_fn(|i| m(255 - i))]
    }

    #[test]
    fn symbol_pairs_are_the_parities() {
        let mut x = 0x1234_5678u32;
        for _ in 0..100_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let p = |poly: u32| (x & poly).count_ones() as usize & 1;
            assert_eq!(encode_state(x), p(POLY1) << 1 | p(POLY2));
        }
    }

    #[test]
    fn decodes_what_it_encodes_with_errors() {
        let data = [0x12u8, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xc0, 0, 0, 0, 0];
        let bits = encode(&data);
        assert_eq!(bits.len(), 176);
        // confident soft symbols, with a few flipped
        let mut s: Vec<u8> = bits[..162]
            .iter()
            .map(|&b| if b == 1 { 230 } else { 25 })
            .collect();
        for k in [3, 40, 77, 120] {
            s[k] = 255 - s[k];
        }
        let f = fano(&s, 81, &mettab(), 60, 10_000);
        assert!(f.ok);
        assert_eq!(&f.data[..7], &data[..7]);
    }
}
