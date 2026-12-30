// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio to frames. A frame starts anywhere and up to 60 Hz off. Every
//! eighth of a symbol each of the 24 pilot tones is looked for at each offset:
//! it counts when it is the strongest of the eight or sixteen tones its symbol
//! could have. Where enough of a frame's do, it is decoded, and only a good
//! checksum passes.
//!
//! What costs is kept small (a skimmer runs this on a Cortex-A9): the audio is
//! first tuned to 1.5 or 3 kS/s, and a pilot is looked for once, when its
//! row comes, so that adding up a frame's 24 takes a few instructions.

use crate::frame::{self, Frame, Reader};
use crate::level::{self, Level};
use crate::synth::{GRAY, of_bits, whitening};
use crate::{RATE, crc16, turbo};
use num_complex::Complex32;
use rustfft::Fft;
use std::sync::Arc;

/// Steps a symbol, and points of the spectrum between two tones.
const STEPS: usize = 8;
const FINE: usize = 4;
/// How far off a frame is looked for (Hz).
const OFF: f64 = 60.0;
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
    /// Bytes it carries, and whether they are compressed.
    pub bytes: usize,
    pub compressed: bool,
    /// What it says: the text of one sent openly or compressed, else the
    /// bytes it carries. Empty unless asked for ([`Decoder::keep_contents`]).
    #[cfg(feature = "contents")]
    pub content: Vec<u8>,
    /// It is compressed and `content` is its text.
    #[cfg(feature = "contents")]
    pub expanded: bool,
    pub frame: Frame,
}

/// The audio around VARA's middle, at a low rate: moved down by 1500 Hz (an
/// eighth of the audio's rate) and filtered in one go.
struct Tuner {
    /// Audio samples for one out (4 or 8).
    by: usize,
    taps: Vec<[f32; 2]>,
    x: Vec<f32>,
    /// Every other output's sign turns when `by` is 4.
    turn: bool,
}

/// The middle of every bandwidth (Hz).
const MIDDLE: f64 = 1500.0;

impl Tuner {
    /// 1500 S/s hold the 500 Hz levels, 3000 S/s the wider ones.
    fn new(narrow: bool) -> Tuner {
        use std::f64::consts::PI;
        let by = if narrow { 8 } else { 4 };
        let n = 10 * by;
        // a Blackman-windowed sinc, half way down at half the new rate
        let taps = (0..n)
            .map(|k| {
                let t = k as f64 - (n - 1) as f64 / 2.0;
                let w = 2.0 * PI * (k as f64 + 0.5) / n as f64;
                let h = (PI * t / by as f64).sin() / (PI * t)
                    * (0.42 - 0.5 * w.cos() + 0.08 * (2.0 * w).cos());
                let (im, re) = (-2.0 * PI * MIDDLE / RATE * k as f64).sin_cos();
                [(h * re) as f32, (h * im) as f32]
            })
            .collect();
        Tuner {
            by,
            taps,
            x: vec![],
            turn: false,
        }
    }
    fn rate(&self) -> f64 {
        RATE / self.by as f64
    }
    /// How late its output is, audio samples.
    fn delay(&self) -> f64 {
        (self.taps.len() - 1) as f64 / 2.0
    }
    fn process(&mut self, x: &[f32], out: &mut Vec<Complex32>) {
        self.x.extend_from_slice(x);
        let mut i = 0;
        while let Some(x) = self.x.get(i..i + self.taps.len()) {
            let (mut re, mut im) = (0.0, 0.0);
            for (x, [a, b]) in x.iter().zip(&self.taps) {
                re += x * a;
                im += x * b;
            }
            let y = Complex32::new(re, im);
            out.push(if self.turn { -y } else { y });
            self.turn ^= self.by == 4;
            i += self.by;
        }
        self.x.drain(..i);
    }
}

/// The spectrum's rows for one symbol length: of the tones used, with room
/// for the offsets.
struct Bank {
    /// Samples a symbol.
    n: usize,
    /// The first tone, and the points of a row before it.
    first: usize,
    edge: usize,
    /// The transform's point a row begins at.
    low: usize,
    fft: Arc<dyn Fft<f32>>,
    cols: usize,
    /// The last `keep` rows, and how many there have been. A power is the
    /// upper half of its f32: within 1 %, in the same order, in half the cache.
    rows: Vec<u16>,
    keep: usize,
    count: u64,
    buf: Vec<Complex32>,
    scratch: Vec<Complex32>,
}

/// The offsets looked at either side, for tones `spacing` Hz apart.
fn span(spacing: f64) -> usize {
    (OFF / spacing * FINE as f64).round() as usize
}

impl Bank {
    fn new(of: &[&Level], rate: f64) -> Bank {
        let n = (of[0].sps as f64 * rate / 3000.0) as usize;
        let fft = web888_fft::plan(n * FINE, false);
        let first = of.iter().map(|l| l.first).min().unwrap();
        let last = of.iter().map(|l| l.last).max().unwrap();
        let edge = span(of[0].spacing());
        let cols = (last - first) * FINE + 1 + 2 * edge;
        let keep = of.iter().map(|l| l.symbols).max().unwrap() * STEPS + 4 * STEPS;
        // (the middle, at 0 here, is tone sps / 2)
        let low = (first * FINE + n * FINE * 8 - edge - of[0].sps / 2 * FINE) % (n * FINE);
        Bank {
            n,
            first,
            edge,
            low,
            cols,
            rows: vec![0; keep * cols],
            keep,
            count: 0,
            buf: vec![Complex32::ZERO; n * FINE],
            scratch: vec![Complex32::ZERO; fft.get_inplace_scratch_len()],
            fft,
        }
    }
    fn add(&mut self, x: &[Complex32]) {
        self.buf[..x.len()].copy_from_slice(x);
        self.buf[x.len()..].fill(Complex32::ZERO);
        self.fft
            .process_with_scratch(&mut self.buf, &mut self.scratch);
        let i = (self.count % self.keep as u64) as usize * self.cols;
        let size = self.buf.len();
        let mut k = self.low;
        for r in &mut self.rows[i..i + self.cols] {
            *r = (self.buf[k].norm_sqr().to_bits() >> 16) as u16;
            k += 1;
            if k == size {
                k = 0;
            }
        }
        self.count += 1;
    }
    fn row(&self, i: u64) -> &[u16] {
        let i = (i % self.keep as u64) as usize * self.cols;
        &self.rows[i..i + self.cols]
    }
    /// The point of a row where tone `t` is, with no offset.
    fn col(&self, t: u16) -> usize {
        (t as usize - self.first) * FINE + self.edge
    }
}

fn power(r: u16) -> f32 {
    f32::from_bits((r as u32) << 16)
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
    span: usize,
    /// For each pilot and row: at which offsets its tone is the strongest.
    hits: Vec<u32>,
    best: Option<Place>,
    /// Nothing is looked for before this row (the rest of a decoded frame).
    after: u64,
}

pub struct Decoder {
    tuner: Tuner,
    banks: Vec<Bank>,
    finders: Vec<Finder>,
    white: Vec<bool>,
    reader: Reader,
    /// The tuned samples not yet used by every bank, and the first one's
    /// number.
    x: Vec<Complex32>,
    x0: u64,
    #[cfg(feature = "contents")]
    keep: bool,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(&[500, 2300, 2750])
    }
}

impl Decoder {
    pub fn new(bandwidths: &[u16]) -> Decoder {
        Self::of(bandwidths.iter().flat_map(|&b| level::levels(b)).collect())
    }

    /// Only the 500 Hz frames that name stations (the third level is
    /// traffic's): what is sent on a calling channel, for a small CPU.
    pub fn calling() -> Decoder {
        let mut levels = level::levels(500);
        levels.retain(|l| l.number != 3);
        Self::of(levels)
    }

    fn of(levels: Vec<Level>) -> Decoder {
        let tuner = Tuner::new(levels.iter().all(|l| l.bandwidth == 500));
        let mut sizes: Vec<usize> = levels.iter().map(|l| l.sps).collect();
        sizes.sort();
        sizes.dedup();
        let banks: Vec<Bank> = sizes
            .iter()
            .map(|&s| {
                let of: Vec<&Level> = levels.iter().filter(|l| l.sps == s).collect();
                Bank::new(&of, tuner.rate())
            })
            .collect();
        let longest = levels.iter().map(|l| l.bytes() * 8).max().unwrap_or(0);
        Decoder {
            tuner,
            finders: levels
                .into_iter()
                .map(|level| {
                    let bank = sizes.iter().position(|&s| s == level.sps).unwrap();
                    Finder {
                        bank,
                        span: span(level.spacing()),
                        hits: vec![0; banks[bank].keep * level::PILOTS],
                        level,
                        best: None,
                        after: 0,
                    }
                })
                .collect(),
            banks,
            white: whitening(longest),
            reader: Reader::default(),
            x: vec![],
            x0: 0,
            #[cfg(feature = "contents")]
            keep: false,
        }
    }

    /// Whether frames come with what they say, from the next one on.
    #[cfg(feature = "contents")]
    pub fn keep_contents(&mut self, on: bool) {
        self.keep = on;
    }

    pub fn push(&mut self, x: &[f32]) -> Vec<Heard> {
        self.tuner.process(x, &mut self.x);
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
        let late = self.tuner.delay() / RATE;
        for h in &mut out {
            h.start += late;
            h.end += late;
            #[cfg(feature = "contents")]
            if !self.keep {
                h.content = vec![];
                h.expanded = false;
            }
        }
        out.sort_by(|a, b| a.start.total_cmp(&b.start));
        out
    }

    /// What was waiting for more audio.
    pub fn finish(&mut self) -> Vec<Heard> {
        self.push(&vec![0.0; RATE as usize / 4])
    }
}

impl Finder {
    /// Which pilots the newest row could be, at which offsets.
    fn look(&mut self, bank: &Bank) {
        let newest = bank.count - 1;
        let row = bank.row(newest);
        let at = (newest % bank.keep as u64) as usize;
        for (k, &(i, v)) in self.level.pilots.iter().enumerate() {
            let tones = &self.level.tones[i];
            let part = |t: u16| {
                let c = bank.col(t) - self.span;
                &row[c..c + 2 * self.span + 1]
            };
            let mine = part(tones[v]);
            // those left, less each time
            let mut hits = (1u32 << mine.len()) - 1;
            for (_, &t) in tones.iter().enumerate().filter(|(u, _)| *u != v) {
                let other = part(t);
                let mut left = hits;
                while left != 0 {
                    let o = left.trailing_zeros() as usize;
                    left &= left - 1;
                    if other[o] >= mine[o] {
                        hits &= !(1 << o);
                    }
                }
                if hits == 0 {
                    break;
                }
            }
            self.hits[k * bank.keep + at] = hits;
        }
    }

    /// How many pilots, and with their share of the power as a fraction, a
    /// frame from row `start` has at the best offset.
    fn best_at(&self, bank: &Bank, start: u64) -> Option<Place> {
        let l = &self.level;
        // the counts of all offsets at once, a bit of each in every word
        let mut sums = [0u32; 5];
        for (k, &(i, _)) in l.pilots.iter().enumerate() {
            let at = ((start + (STEPS * i) as u64) % bank.keep as u64) as usize;
            let mut carry = self.hits[k * bank.keep + at];
            for s in &mut sums {
                (*s, carry) = (*s ^ carry, *s & carry);
            }
        }
        let mut some = sums[3] | sums[4];
        let mut best: Option<Place> = None;
        while some != 0 {
            let o = some.trailing_zeros() as usize;
            some &= some - 1;
            let pilots = (0..5).map(|b| (sums[b] >> o & 1) << b).sum::<u32>();
            if pilots < MIN_PILOTS {
                continue;
            }
            let mut share = 0.0;
            for &(i, v) in &l.pilots {
                let row = bank.row(start + (STEPS * i) as u64);
                let at = |t: u16| power(row[bank.col(t) + o - self.span]);
                let sum: f32 = l.tones[i].iter().map(|&t| at(t)).sum();
                share += at(l.tones[i][v]) / (sum + 1e-20);
            }
            let score = pilots as f32 + share / level::PILOTS as f32;
            if best.is_none_or(|b| score > b.score) {
                best = Some(Place {
                    score,
                    pilots,
                    start,
                    off: o as i32 - self.span as i32,
                });
            }
        }
        best
    }

    fn step(&mut self, bank: &Bank, white: &[bool], reader: &mut Reader) -> Option<Heard> {
        self.look(bank);
        // the last symbol's row is the newest one
        let start = (bank.count - 1).checked_sub((STEPS * (self.level.symbols - 1)) as u64)?;
        if start >= self.after
            && let Some(p) = self.best_at(bank, start)
            && self.best.is_none_or(|b| p.score > b.score)
        {
            self.best = Some(p);
        }
        // the best of a symbol either side
        let p = self.best.filter(|b| start >= b.start + STEPS as u64)?;
        self.best = None;
        let (body, snr) = self.decode(bank, p, white)?;
        let l = &self.level;
        self.after = p.start + (STEPS * l.symbols / 2) as u64;
        let t = p.start as f64 / STEPS as f64 / l.spacing();
        let mut text = vec![];
        let (frame, payload, compressed) = if l.number == level::CALL {
            (frame::call(&body), &body[..], false)
        } else {
            let f = reader.read(&body, l.bandwidth, l.number, &mut text);
            let (payload, compressed) = frame::payload(&body);
            (f, payload, compressed)
        };
        #[cfg(feature = "contents")]
        let expanded = compressed && text.is_empty() && {
            let whole = crate::phrases::expand(payload);
            text = whole.unwrap_or_default();
            !text.is_empty()
        };
        Some(Heard {
            start: t,
            end: t + l.seconds(),
            offset: p.off as f64 * l.spacing() / FINE as f64,
            snr,
            bandwidth: l.bandwidth,
            level: l.number,
            pilots: p.pilots,
            bytes: payload.len(),
            compressed,
            #[cfg(feature = "contents")]
            content: if text.is_empty() {
                payload.to_vec()
            } else {
                text
            },
            #[cfg(feature = "contents")]
            expanded,
            frame,
        })
    }

    /// The frame at a place without its checksum, if that is right.
    fn decode(&self, bank: &Bank, p: Place, white: &[bool]) -> Option<(Vec<u8>, f32)> {
        let l = &self.level;
        let row = |i: usize| bank.row(p.start + (STEPS * i) as u64);
        let col = |t: u16| (bank.col(t) as i32 + p.off) as usize;
        // a carrier stays in its place for the whole frame while the
        // frame's own tones hop: what is always there is taken away
        let mut always = vec![0.0f32; l.last + 1];
        let mut v = vec![];
        for (t, a) in always.iter_mut().enumerate().skip(l.first) {
            v.clear();
            v.extend((0..l.symbols).map(|i| power(row(i)[col(t as u16)])));
            *a = *v.select_nth_unstable_by(l.symbols / 2, f32::total_cmp).1;
        }
        let amps: Vec<Vec<f32>> = l
            .data()
            .map(|i| {
                let e = |&t: &u16| (power(row(i)[col(t)]) - always[t as usize]).max(0.0).sqrt();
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
            s += power(row(i)[col(t)]) / l.symbols as f32;
            n.extend(
                l.tones[i]
                    .iter()
                    .filter(|&&u| u != t)
                    .map(|&u| power(row(i)[col(u)])),
            );
        }
        let mid = n.len() / 2;
        let n = *n.select_nth_unstable_by(mid, f32::total_cmp).1 / std::f32::consts::LN_2 + 1e-20;
        let snr = ((s - n).max(1e-20) / n * (l.spacing() / 2500.0) as f32).log10() * 10.0;
        Some((body.to_vec(), snr))
    }
}
