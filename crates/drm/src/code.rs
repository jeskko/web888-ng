// SPDX-License-Identifier: GPL-3.0-or-later
//! Channel coding (ETSI ES 201 980 clause 7): multilevel codes over QAM,
//! punctured convolutional codes, interleavers, energy dispersal, CRCs.
//!
//! The levels of a QAM cell are decoded one after the other and then again
//! with what the others gave, soft values both ways.

use num_complex::Complex32 as C32;

/// A received cell: its value with the channel taken out, and how much it
/// is worth (the channel's power over the noise's).
#[derive(Clone, Copy, Debug, Default)]
pub struct Soft {
    pub z: C32,
    pub w: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Qam {
    Q4,
    Q16,
    Q64,
}

impl Qam {
    pub fn levels(self) -> usize {
        self as usize + 1
    }
    fn unit(self) -> f32 {
        [2f32, 10., 42.][self as usize].sqrt().recip()
    }
    /// One axis' value for the bits of the levels, the first the lowest.
    fn axis(self, t: usize) -> f32 {
        self.unit() * ((1 << self.levels()) as f32 - 1.0 - 2.0 * t as f32)
    }
    /// The interleaver of a level's bits; None: in order.
    fn step(self, level: usize) -> Option<usize> {
        match (self, level) {
            (Qam::Q64, 0) => None,
            (Qam::Q64, 1) | (Qam::Q16, 0) => Some(13),
            _ => Some(21),
        }
    }
    /// The code rates (numerator, denominator) of the MSC's protection
    /// levels, level by level, and their denominators' common multiple.
    pub fn msc_rates(self, protection: u8) -> (&'static [(usize, usize)], usize) {
        match (self, protection) {
            (Qam::Q64, 0) => (&[(1, 4), (1, 2), (3, 4)], 4),
            (Qam::Q64, 1) => (&[(1, 3), (2, 3), (4, 5)], 15),
            (Qam::Q64, 2) => (&[(1, 2), (3, 4), (7, 8)], 8),
            (Qam::Q64, _) => (&[(2, 3), (4, 5), (8, 9)], 45),
            (Qam::Q16, 0) => (&[(1, 3), (2, 3)], 3),
            (Qam::Q16, _) => (&[(1, 2), (3, 4)], 4),
            (Qam::Q4, _) => (&[(1, 2)], 2),
        }
    }
}

/// Table 27: how many of the mother code's outputs go out, step by step.
fn puncture(rate: (usize, usize)) -> &'static [&'static [u8]] {
    const A: &[u8] = &[0];
    const B: &[u8] = &[0, 1];
    const C: &[u8] = &[0, 1, 2];
    match rate {
        (1, 4) => &[&[0, 1, 2, 3]],
        (1, 3) => &[C],
        (1, 2) => &[B],
        (3, 5) => &[B, A, B],
        (2, 3) => &[B, A],
        (3, 4) => &[B, A, A],
        (4, 5) => &[B, A, A, A],
        (7, 8) => &[B, A, A, A, A, A, A],
        (8, 9) => &[B, A, A, A, A, A, A, A],
        _ => unreachable!("not a rate of DRM30"),
    }
}

/// Table 28: the tail's outputs beyond the first two, b2 and b3 by step.
fn tail(r: usize) -> [&'static [u8]; 6] {
    const B2: [&[usize]; 7] = [
        &[],
        &[0],
        &[0, 3],
        &[0, 1, 3],
        &[0, 1, 3, 4],
        &[0, 1, 2, 3, 4],
        &[0, 1, 2, 3, 4, 5],
    ];
    const B3: [&[usize]; 6] = [
        &[],
        &[0],
        &[0, 3],
        &[0, 1, 3],
        &[0, 1, 3, 5],
        &[0, 1, 2, 3, 5],
    ];
    let b2 = B2[r.min(6)];
    let b3 = B3[r.saturating_sub(6)];
    std::array::from_fn(|i| {
        let n = 2 + b2.contains(&i) as usize + b3.contains(&i) as usize;
        &[0u8, 1, 2, 3][..n]
    })
}

/// The pseudo random order of the bit and cell interleavers (7.3.3, 7.6).
pub fn permutation(n: usize, t: usize) -> Vec<u32> {
    let s = n.next_power_of_two();
    let q = s / 4 - 1;
    let mut p = 0;
    (0..n)
        .map(|i| {
            if i > 0 {
                p = (t * p + q) % s;
                while p >= n {
                    p = (t * p + q) % s;
                }
            }
            p as u32
        })
        .collect()
}

/// Energy dispersal: its own inverse.
pub fn disperse(bits: &mut [u8]) {
    let mut r = 0x1ffu32;
    for b in bits {
        let x = ((r >> 8) ^ (r >> 4)) & 1;
        r = (r << 1 | x) & 0x1ff;
        *b ^= x as u8;
    }
}

/// Annex D: ones at the start, inverted at the end.
fn crc(bits: impl Iterator<Item = u8>, n: u32, poly: u32) -> u32 {
    let mask = (1u32 << n) - 1;
    let mut r = mask;
    for b in bits {
        let top = (r >> (n - 1)) as u8 & 1;
        r = r << 1 & mask;
        if top ^ b == 1 {
            r ^= poly;
        }
    }
    r ^ mask
}

pub fn crc8(bits: impl Iterator<Item = u8>) -> u32 {
    crc(bits, 8, 0x1d)
}

pub fn crc16(bits: impl Iterator<Item = u8>) -> u32 {
    crc(bits, 16, 0x1021)
}

/// Octets' bits, the most significant first.
pub fn bits(octets: &[u8]) -> impl Iterator<Item = u8> + '_ {
    octets
        .iter()
        .flat_map(|o| (0..8).rev().map(move |i| o >> i & 1))
}

/// The mother code's outputs b0, b1, b2 for a register of 7 bits, the
/// newest the highest (b3 to b5 repeat them).
const fn outputs(reg: u32) -> u8 {
    ((reg & 0o133).count_ones() & 1) as u8
        | (((reg & 0o171).count_ones() & 1) as u8) << 1
        | (((reg & 0o145).count_ones() & 1) as u8) << 2
}

const OUT: [u8; 128] = {
    let mut t = [0; 128];
    let mut i = 0;
    while i < 128 {
        t[i] = outputs(i as u32);
        i += 1;
    }
    t
};

/// Half of each output's sign from state 2s with a 0 coming in.
const SIGN: [[f32; 32]; 3] = {
    let mut t = [[0.5; 32]; 3];
    let mut i = 0;
    while i < 96 {
        if OUT[2 * (i % 32)] >> (i / 32) & 1 == 1 {
            t[i / 32][i % 32] = -0.5;
        }
        i += 1;
    }
    t
};

/// Without `f32::max`'s care for NaN, which costs instructions.
#[inline(always)]
fn max(a: f32, b: f32) -> f32 {
    if a > b { a } else { b }
}

#[inline(always)]
fn top32(x: &[f32]) -> f32 {
    let mut t = [f32::MIN; 8];
    for c in x.as_chunks::<8>().0 {
        for (t, c) in t.iter_mut().zip(c) {
            *t = max(*t, *c);
        }
    }
    t.iter().fold(f32::MIN, |a, b| max(a, *b))
}

#[inline(always)]
fn top(x: &[f32; 64]) -> f32 {
    top32(x)
}

/// One level's code: which output of which step each sent bit is.
struct Level {
    /// Bits in the higher and the lower protected part.
    size: [usize; 2],
    /// Per bit as it goes to the mapper: step * 3 + output.
    map: Vec<u32>,
}

impl Level {
    fn steps(&self) -> usize {
        self.size[0] + self.size[1] + 6
    }

    fn new(qam: Qam, level: usize, n: [usize; 2], rate: [(usize, usize); 2], fac: bool) -> Self {
        let size = if fac {
            [0, 72]
        } else {
            [
                2 * n[0] * rate[0].0 / rate[0].1,
                rate[1].0 * ((2 * n[1] - 12) / rate[1].1),
            ]
        };
        let mut out: Vec<u32> = Vec::with_capacity(2 * (n[0] + n[1]));
        let mut step = 0;
        let mut send = |step: &mut usize, b: &[u8]| {
            out.extend(b.iter().map(|b| (*step * 3) as u32 + (*b % 3) as u32));
            *step += 1;
        };
        for part in 0..2 {
            let p = puncture(rate[part]);
            for i in 0..size[part] {
                send(&mut step, p[i % p.len()]);
            }
        }
        if fac {
            let p = puncture(rate[1]);
            for i in 0..6 {
                send(&mut step, p[(72 + i) % p.len()]);
            }
        } else {
            let sent = 2 * n[1] - 12;
            for b in tail(sent - rate[1].1 * (sent / rate[1].1)) {
                send(&mut step, b);
            }
        }
        debug_assert_eq!(out.len(), 2 * (n[0] + n[1]));
        let map = match qam.step(level) {
            None => out,
            Some(t) => {
                let mut map = Vec::with_capacity(out.len());
                let (a, b) = out.split_at(2 * n[0]);
                for part in [a, b] {
                    if !part.is_empty() {
                        map.extend(permutation(part.len(), t).iter().map(|p| part[*p as usize]));
                    }
                }
                map
            }
        };
        Self { size, map }
    }
}

/// A multilevel code for a block of cells.
pub struct Code {
    qam: Qam,
    levels: Vec<Level>,
    decoder: Bcjr,
}

impl Code {
    pub fn fac() -> Self {
        Self::build(Qam::Q4, [0, crate::phy::FAC_CELLS], [&[(3, 5)]; 2], true)
    }

    pub fn sdc(qam: Qam, cells: usize) -> Self {
        let r: &[(usize, usize)] = if qam == Qam::Q4 {
            &[(1, 2)]
        } else {
            &[(1, 3), (2, 3)]
        };
        Self::build(qam, [0, cells], [r; 2], false)
    }

    /// `octets`: the higher protected part's, as signalled; `protection` of
    /// that part and the rest. None: doesn't fit.
    pub fn msc(qam: Qam, cells: usize, octets: usize, protection: [u8; 2]) -> Option<Self> {
        let (a, lcm) = qam.msc_rates(protection[0]);
        let (b, _) = qam.msc_rates(protection[1]);
        // 8 X / (lcm * sum of 2 R), rounded up, in whole numbers
        let per: usize = a.iter().map(|r| 2 * lcm * r.0 / r.1).sum();
        let n1 = (8 * octets).div_ceil(per) * lcm;
        (n1 + 20 <= cells).then(|| Self::build(qam, [n1, cells - n1], [a, b], false))
    }

    fn build(qam: Qam, n: [usize; 2], rates: [&[(usize, usize)]; 2], fac: bool) -> Self {
        let levels = (0..qam.levels())
            .map(|l| Level::new(qam, l, n, [rates[0][l], rates[1][l]], fac))
            .collect();
        Self {
            qam,
            levels,
            decoder: Bcjr::default(),
        }
    }

    pub fn cells(&self) -> usize {
        self.levels[0].map.len() / 2
    }

    /// Bits of a block.
    pub fn len(&self) -> usize {
        self.levels.iter().map(|l| l.size[0] + l.size[1]).sum()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    /// The block's bits to levels and back: `f(level, place in the level,
    /// place in the block)`.
    fn partition(&self, mut f: impl FnMut(usize, usize, usize)) {
        let mut at = 0;
        for part in 0..2 {
            for (l, level) in self.levels.iter().enumerate() {
                let from = if part == 0 { 0 } else { level.size[0] };
                for i in 0..level.size[part] {
                    f(l, from + i, at);
                    at += 1;
                }
            }
        }
    }

    pub fn encode(&self, block: &[u8]) -> Vec<C32> {
        let mut block = block.to_vec();
        block.resize(self.len(), 0);
        disperse(&mut block);
        let mut x: Vec<Vec<u8>> = self.levels.iter().map(|l| vec![0; l.steps()]).collect();
        self.partition(|l, i, at| x[l][i] = block[at]);
        let mut t = vec![0usize; 2 * self.cells()];
        for (l, level) in self.levels.iter().enumerate() {
            let mut state = 0usize;
            let out: Vec<u8> = x[l]
                .iter()
                .map(|b| {
                    let reg = (*b as usize) << 6 | state;
                    state = reg >> 1;
                    OUT[reg]
                })
                .collect();
            for (t, m) in t.iter_mut().zip(&level.map) {
                *t |= ((out[*m as usize / 3] >> (m % 3) & 1) as usize) << l;
            }
        }
        t.chunks(2)
            .map(|t| C32::new(self.qam.axis(t[0]), self.qam.axis(t[1])))
            .collect()
    }

    /// `rounds`: times through all levels.
    pub fn decode(&mut self, cells: &[Soft], rounds: usize) -> Vec<u8> {
        assert_eq!(cells.len(), self.cells());
        let nl = self.levels.len();
        let n = 2 * cells.len();
        // what the levels' codes say of each bit
        let mut prior = vec![vec![0f32; n]; nl];
        let mut llr = vec![0f32; n];
        let mut hard: Vec<Vec<u8>> = vec![Vec::new(); nl];
        let points: Vec<f32> = (0..1 << nl).map(|t| self.qam.axis(t)).collect();
        let rounds = if nl == 1 { 1 } else { rounds };
        for round in 0..rounds {
            let mut same = round > 0;
            for l in 0..nl {
                for (i, llr) in llr.iter_mut().enumerate() {
                    let c = &cells[i / 2];
                    let x = if i % 2 == 0 { c.z.re } else { c.z.im };
                    let mut best = [f32::MIN; 2];
                    for (t, p) in points.iter().enumerate() {
                        let mut m = -(x - p) * (x - p) * c.w;
                        for (q, prior) in prior.iter().enumerate() {
                            if q != l {
                                let a = 0.5 * prior[i];
                                m += if t >> q & 1 == 0 { a } else { -a };
                            }
                        }
                        let b = &mut best[t >> l & 1];
                        *b = soft_max(*b, m);
                    }
                    *llr = best[0] - best[1];
                }
                let last = round + 1 == rounds;
                let soft = !last || l + 1 < nl;
                let new = self.decoder.run(&self.levels[l], &llr, &mut prior[l], soft);
                same &= new == hard[l];
                hard[l] = new;
            }
            if same {
                break;
            }
        }
        let mut block = vec![0; self.len()];
        self.partition(|l, i, at| block[at] = hard[l][i]);
        disperse(&mut block);
        block
    }
}

/// ln(e^a + e^b), nearly.
#[inline]
fn soft_max(a: f32, b: f32) -> f32 {
    let d = (a - b).abs();
    a.max(b)
        + if d < 2.5 {
            std::f32::consts::LN_2 - 0.45 * d + 0.0692 * d * d
        } else {
            0.0
        }
}

/// The convolutional code's soft-in soft-out decoder (max-log).
#[derive(Default)]
struct Bcjr {
    alpha: Vec<[f32; 64]>,
    input: Vec<[f32; 3]>,
    out: Vec<[f32; 3]>,
}

impl Bcjr {
    /// `llr`: per sent bit, positive for 0; `extrinsic`: the same from the
    /// code alone. The bits.
    fn run(&mut self, level: &Level, llr: &[f32], extrinsic: &mut [f32], soft: bool) -> Vec<u8> {
        let steps = level.steps();
        self.input.clear();
        self.input.resize(steps, [0.0; 3]);
        for (l, m) in llr.iter().zip(&level.map) {
            self.input[*m as usize / 3][*m as usize % 3] += l;
        }
        // Every generator has the newest and the oldest bit, so the four
        // steps between states 2s, 2s + 1 and s, s + 32 send the same three
        // bits or all three inverted: one metric with either sign.
        let metric = |x: &[f32; 3]| -> [f32; 32] {
            std::array::from_fn(|s| SIGN[0][s] * x[0] + SIGN[1][s] * x[1] + SIGN[2][s] * x[2])
        };
        let data = steps - 6;
        self.alpha.resize(steps + 1, [0.0; 64]);
        self.alpha[0] = [-1e9; 64];
        self.alpha[0][0] = 0.0;
        for i in 0..steps {
            let g = metric(&self.input[i]);
            let (a, b) = self.alpha.split_at_mut(i + 1);
            let (a, b) = (&a[i], &mut b[0]);
            let (b0, b1) = b.split_at_mut(32);
            for s in 0..32 {
                let (p, q) = (a[2 * s], a[2 * s + 1]);
                b0[s] = max(p + g[s], q - g[s]);
                b1[s] = max(p - g[s], q + g[s]);
            }
            if i >= data {
                b1.fill(-1e9);
            }
            let top = top(b);
            for b in b.iter_mut() {
                *b -= top;
            }
        }
        self.out.resize(steps, [0.0; 3]);
        let mut beta = [-1e9f32; 64];
        beta[0] = 0.0;
        let mut hard = vec![0u8; data];
        for i in (0..steps).rev() {
            let g = metric(&self.input[i]);
            let a = &self.alpha[i];
            if i < data {
                let mut m = [0f32; 64];
                for ((m, a), b) in m.iter_mut().zip(&self.alpha[i + 1]).zip(&beta) {
                    *m = a + b;
                }
                hard[i] = (top32(&m[32..]) > top32(&m[..32])) as u8;
            }
            let (b0, b1) = beta.split_at(32);
            if soft {
                // the best way for each of the eight outputs
                let (mut plus, mut minus) = ([0f32; 32], [0f32; 32]);
                for s in 0..32 {
                    let (p, q) = (a[2 * s], a[2 * s + 1]);
                    plus[s] = max(p + b0[s], q + b1[s]) + g[s];
                    minus[s] = max(q + b0[s], p + b1[s]) - g[s];
                }
                let mut by_out = [f32::MIN; 8];
                for s in 0..32 {
                    let o = OUT[2 * s] as usize;
                    by_out[o] = max(by_out[o], plus[s]);
                    by_out[7 - o] = max(by_out[7 - o], minus[s]);
                }
                let m = |a: usize, b: usize, c: usize, d: usize| {
                    max(max(by_out[a], by_out[b]), max(by_out[c], by_out[d]))
                };
                self.out[i] = [
                    m(0, 2, 4, 6) - m(1, 3, 5, 7),
                    m(0, 1, 4, 5) - m(2, 3, 6, 7),
                    m(0, 1, 2, 3) - m(4, 5, 6, 7),
                ];
            }
            let mut before = [0f32; 64];
            for s in 0..32 {
                before[2 * s] = max(b0[s] + g[s], b1[s] - g[s]);
                before[2 * s + 1] = max(b0[s] - g[s], b1[s] + g[s]);
            }
            let top = top(&before);
            for (b, x) in beta.iter_mut().zip(&before) {
                *b = x - top;
            }
        }
        if soft {
            for ((e, l), m) in extrinsic.iter_mut().zip(llr).zip(&level.map) {
                let v = self.out[*m as usize / 3][*m as usize % 3] - l;
                *e = v.clamp(-40.0, 40.0);
            }
        }
        hard
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::Rng;

    #[test]
    fn the_standards_numbers() {
        let mut b = [0; 16];
        disperse(&mut b);
        assert_eq!(b, [0, 0, 0, 0, 0, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 0]);
        // annex J: mode B in 10 kHz
        for (q, p, n) in [
            (Qam::Q64, 0, 6991),
            (Qam::Q64, 1, 8390),
            (Qam::Q64, 2, 9900),
            (Qam::Q64, 3, 10980),
            (Qam::Q16, 0, 4662),
            (Qam::Q16, 1, 5826),
        ] {
            assert_eq!(Code::msc(q, 2337, 0, [0, p]).unwrap().len(), n);
        }
        assert_eq!(Code::sdc(Qam::Q4, 322).len(), 316);
        assert_eq!(Code::sdc(Qam::Q16, 322).len(), 630);
        assert_eq!(Code::sdc(Qam::Q16, 405).len(), 798);
        assert_eq!(Code::fac().len(), 72);
        // too much for the higher protection
        assert!(Code::msc(Qam::Q64, 2337, 1500, [0, 1]).is_none());
    }

    fn errors(code: &mut Code, snr: f32, rng: &mut Rng) -> usize {
        let block: Vec<u8> = (0..code.len()).map(|_| (rng.bits() & 1) as u8).collect();
        let w = 10f32.powf(snr / 10.0);
        let s = (0.5 / w).sqrt();
        let cells: Vec<Soft> = code
            .encode(&block)
            .iter()
            .map(|z| Soft {
                z: z + C32::new(rng.gauss() * s, rng.gauss() * s),
                w,
            })
            .collect();
        let got = code.decode(&cells, 3);
        got.iter().zip(&block).filter(|(a, b)| a != b).count()
    }

    #[test]
    fn codes_come_back_through_noise() {
        let mut rng = Rng(5);
        // a little above the limits of table A.1 of the standard (channel 1)
        for (q, p, snr) in [
            (Qam::Q16, 0, 9.0),
            (Qam::Q16, 1, 11.0),
            (Qam::Q64, 0, 14.5),
            (Qam::Q64, 1, 16.0),
            (Qam::Q64, 2, 18.5),
            (Qam::Q64, 3, 20.5),
        ] {
            let mut code = Code::msc(q, 2337, 0, [0, p]).unwrap();
            assert_eq!(errors(&mut code, snr, &mut rng), 0, "{q:?} {p}");
            // two protection levels
            let mut code = Code::msc(q, 2337, 101, [0, p]).unwrap();
            assert_eq!(errors(&mut code, snr, &mut rng), 0, "{q:?} {p} unequal");
        }
        assert_eq!(errors(&mut Code::fac(), 7.0, &mut rng), 0);
        assert_eq!(errors(&mut Code::sdc(Qam::Q4, 322), 5.0, &mut rng), 0);
        assert_eq!(errors(&mut Code::sdc(Qam::Q16, 322), 10.0, &mut rng), 0);
    }
}
