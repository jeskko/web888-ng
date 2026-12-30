// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio to frames. A frame starts anywhere and up to 60 Hz off. Every
//! eighth of a symbol the 24 pilot tones of the frame that would end
//! there are looked at, at each offset: a pilot counts when it is the
//! strongest of the eight or sixteen tones its symbol could have. Where
//! enough do, the frame is decoded, and only a good checksum passes.

use crate::frame::{self, Frame, Reader};
use crate::level::{self, Level};
use crate::synth::{GRAY, of_bits, whitening};
use crate::{RATE, crc16, turbo};
use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Steps a symbol, and points of the spectrum between two tones.
const STEPS: usize = 8;
const FINE: usize = 4;
/// How far off a frame is looked for, and the highest frequency (Hz).
const OFF: f64 = 60.0;
const TOP: f64 = 3200.0;
/// Pilots (of 24) that make a frame worth decoding. In noise one counts
/// in eight.
const MIN_PILOTS: u32 = 13;

/// A frame with a good checksum.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// Seconds from the first sample.
    pub start: f64,
    pub end: f64,
    /// How far off the usual place (Hz).
    pub offset: f64,
    /// dB in 2500 Hz.
    pub snr: f32,
    pub bandwidth: u16,
    pub level: usize,
    pub pilots: u32,
    pub frame: Frame,
}

/// The spectrum's rows for one symbol length.
struct Bank {
    /// Samples a symbol.
    n: usize,
    fft: Arc<dyn Fft<f32>>,
    cols: usize,
    /// The last `keep` rows, and how many there have been.
    rows: Vec<f32>,
    keep: usize,
    count: u64,
    buf: Vec<Complex32>,
    scratch: Vec<Complex32>,
}

impl Bank {
    fn new(sps: usize, longest: usize) -> Bank {
        let n = sps * 4;
        let fft = FftPlanner::new().plan_fft_forward(n * FINE);
        let cols = (TOP / RATE * (n * FINE) as f64) as usize + 1;
        let keep = longest * STEPS + 4 * STEPS;
        Bank {
            n,
            cols,
            rows: vec![0.0; keep * cols],
            keep,
            count: 0,
            buf: vec![Complex32::ZERO; n * FINE],
            scratch: vec![Complex32::ZERO; fft.get_inplace_scratch_len()],
            fft,
        }
    }
    fn add(&mut self, x: &[f32]) {
        self.buf.fill(Complex32::ZERO);
        for (b, &x) in self.buf.iter_mut().zip(x) {
            b.re = x;
        }
        self.fft
            .process_with_scratch(&mut self.buf, &mut self.scratch);
        let i = (self.count % self.keep as u64) as usize * self.cols;
        for (r, b) in self.rows[i..i + self.cols].iter_mut().zip(&self.buf) {
            *r = b.norm_sqr();
        }
        self.count += 1;
    }
    fn row(&self, i: u64) -> &[f32] {
        let i = (i % self.keep as u64) as usize * self.cols;
        &self.rows[i..i + self.cols]
    }
}

#[derive(Clone, Copy)]
struct Place {
    score: f32,
    pilots: u32,
    start: u64,
    off: i32,
}

struct Finder {
    level: Level,
    bank: usize,
    span: i32,
    best: Option<Place>,
    /// Nothing is looked for before this row (the rest of a decoded frame).
    after: u64,
}

pub struct Decoder {
    banks: Vec<Bank>,
    finders: Vec<Finder>,
    white: Vec<bool>,
    reader: Reader,
    /// The samples not yet used by every bank, and the first one's number.
    x: Vec<f32>,
    x0: u64,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(&[500, 2300, 2750])
    }
}

impl Decoder {
    pub fn new(bandwidths: &[u16]) -> Decoder {
        let levels: Vec<Level> = bandwidths.iter().flat_map(|&b| level::levels(b)).collect();
        let mut sizes: Vec<usize> = levels.iter().map(|l| l.sps).collect();
        sizes.sort();
        sizes.dedup();
        let banks = sizes
            .iter()
            .map(|&s| {
                let of = levels.iter().filter(|l| l.sps == s);
                Bank::new(s, of.map(|l| l.symbols).max().unwrap())
            })
            .collect();
        let longest = levels.iter().map(|l| l.bytes() * 8).max().unwrap_or(0);
        Decoder {
            banks,
            finders: levels
                .into_iter()
                .map(|level| Finder {
                    bank: sizes.iter().position(|&s| s == level.sps).unwrap(),
                    span: (OFF / level.spacing() * FINE as f64).round() as i32,
                    level,
                    best: None,
                    after: 0,
                })
                .collect(),
            white: whitening(longest),
            reader: Reader::default(),
            x: vec![],
            x0: 0,
        }
    }

    pub fn push(&mut self, x: &[f32]) -> Vec<Heard> {
        self.x.extend_from_slice(x);
        let mut out = vec![];
        let end = self.x0 + self.x.len() as u64;
        for b in 0..self.banks.len() {
            loop {
                let bank = &mut self.banks[b];
                let at = bank.count * (bank.n / STEPS) as u64;
                if at + bank.n as u64 > end {
                    break;
                }
                let i = (at - self.x0) as usize;
                bank.add(&self.x[i..i + bank.n]);
                for f in self.finders.iter_mut().filter(|f| f.bank == b) {
                    out.extend(f.step(&self.banks[b], &self.white, &mut self.reader));
                }
            }
        }
        let used = self
            .banks
            .iter()
            .map(|b| b.count * (b.n / STEPS) as u64)
            .min();
        let used = (used.unwrap_or(end).min(end) - self.x0) as usize;
        self.x.drain(..used);
        self.x0 += used as u64;
        out.sort_by(|a, b| a.start.total_cmp(&b.start));
        out
    }

    /// What was waiting for more audio.
    pub fn finish(&mut self) -> Vec<Heard> {
        self.push(&vec![0.0; RATE as usize / 4])
    }
}

impl Finder {
    fn step(&mut self, bank: &Bank, white: &[bool], reader: &mut Reader) -> Option<Heard> {
        let l = &self.level;
        // the last symbol's row is the newest one
        let start = (bank.count - 1).checked_sub((STEPS * (l.symbols - 1)) as u64)?;
        if start >= self.after {
            for off in -self.span..=self.span {
                let (mut pilots, mut share) = (0, 0.0);
                for (k, &(i, v)) in l.pilots.iter().enumerate() {
                    let row = bank.row(start + (STEPS * i) as u64);
                    let at = |t: u16| row[(t as i32 * FINE as i32 + off) as usize];
                    let mine = at(l.tones[i][v]);
                    let (mut sum, mut top) = (0.0, true);
                    for &t in &l.tones[i] {
                        let e = at(t);
                        sum += e;
                        top &= e <= mine;
                    }
                    pilots += u32::from(top && mine > 0.0);
                    share += mine / (sum + 1e-20);
                    if pilots + ((level::PILOTS - 1 - k) as u32) < MIN_PILOTS {
                        break;
                    }
                }
                let score = pilots as f32 + share / level::PILOTS as f32;
                if pilots >= MIN_PILOTS && self.best.is_none_or(|b| score > b.score) {
                    self.best = Some(Place {
                        score,
                        pilots,
                        start,
                        off,
                    });
                }
            }
        }
        // the best of a symbol either side
        let p = self.best.filter(|b| start >= b.start + STEPS as u64)?;
        self.best = None;
        let (body, snr) = self.decode(bank, p, white)?;
        let l = &self.level;
        self.after = p.start + (STEPS * l.symbols / 2) as u64;
        let t = p.start as f64 * (bank.n / STEPS) as f64 / RATE;
        Some(Heard {
            start: t,
            end: t + l.seconds(),
            offset: p.off as f64 * l.spacing() / FINE as f64,
            snr,
            bandwidth: l.bandwidth,
            level: l.number,
            pilots: p.pilots,
            frame: if l.number == level::CALL {
                frame::call(&body)
            } else {
                reader.read(&body, l.bandwidth, l.number)
            },
        })
    }

    /// The frame at a place without its checksum, if that is right.
    fn decode(&self, bank: &Bank, p: Place, white: &[bool]) -> Option<(Vec<u8>, f32)> {
        let l = &self.level;
        let row = |i: usize| bank.row(p.start + (STEPS * i) as u64);
        let col = |t: u16| (t as i32 * FINE as i32 + p.off) as usize;
        // a carrier stays in its place for the whole frame while the
        // frame's own tones hop: what is always there is taken away
        let mut always = vec![0.0f32; l.last + 1];
        let mut v = vec![];
        for (t, a) in always.iter_mut().enumerate().skip(l.first) {
            v.clear();
            v.extend((0..l.symbols).map(|i| row(i)[col(t as u16)]));
            *a = *v.select_nth_unstable_by(l.symbols / 2, f32::total_cmp).1;
        }
        let amps: Vec<Vec<f32>> = l
            .data()
            .map(|i| {
                let e = |&t: &u16| (row(i)[col(t)] - always[t as usize]).max(0.0).sqrt();
                l.tones[i].iter().map(e).collect()
            })
            .collect();
        v.clear();
        v.extend(amps.iter().flatten());
        let mid = v.len() / 2;
        let unit = *v.select_nth_unstable_by(mid, f32::total_cmp).1 + 1e-20;
        let mut llr = vec![0.0f32; l.channel.len()];
        let mut to = l.channel.iter();
        for a in &amps {
            for b in (0..l.bits).rev() {
                let mut top = [0.0f32; 2];
                for (pattern, &v) in GRAY[..1 << l.bits].iter().enumerate() {
                    let t = &mut top[pattern >> b & 1];
                    *t = t.max(a[v]);
                }
                llr[*to.next()? as usize] = (top[1] - top[0]) / unit;
            }
        }
        let bits = turbo::decode(&llr, l);
        let body: Vec<u8> = bits
            .as_chunks::<8>()
            .0
            .iter()
            .zip(white.as_chunks::<8>().0)
            .map(|(b, w)| b.iter().zip(w).fold(0, |v, (b, w)| v << 1 | (b != w) as u8))
            .collect();
        let (body, sum) = body.split_at(body.len() - 2);
        if crc16(body).to_be_bytes() != sum {
            return None;
        }
        // the level of what was sent over the other tones it could have been
        let sent = of_bits(l, &bits);
        let (mut s, mut n) = (0.0, vec![]);
        for (i, &t) in sent.iter().enumerate() {
            s += row(i)[col(t)] / l.symbols as f32;
            n.extend(
                l.tones[i]
                    .iter()
                    .filter(|&&u| u != t)
                    .map(|&u| row(i)[col(u)]),
            );
        }
        let mid = n.len() / 2;
        let n = *n.select_nth_unstable_by(mid, f32::total_cmp).1 / std::f32::consts::LN_2 + 1e-20;
        let snr = ((s - n).max(1e-20) / n * (l.spacing() / 2500.0) as f32).log10() * 10.0;
        Some((body.to_vec(), snr))
    }
}
