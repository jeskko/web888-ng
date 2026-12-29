// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio to ALE words. Nothing is known beforehand: not when a
//! transmission starts, nor how far the receiver is mistuned. So the
//! spectrum is taken every 1.33 ms (a symbol lasts 8 ms, six steps) at 31
//! places for the lowest tone, 31.25 Hz apart, and at each step and place
//! the last 49 symbols are tried as a word.
//!
//! * Soft bits: the strongest tone with the bit set against the strongest
//!   without it. Each tone counts against its own usual level, so a
//!   carrier on one of them doesn't take every symbol.
//! * A word is sent three times. Where enough of the 49 bits agree in all
//!   three, the sum is decoded (Golay, soft), and the word's *fit* is how
//!   well it matches all 147 bits as heard: 1 when nothing contradicts
//!   it, about 0.5 for the best word in noise. (The code alone can't
//!   tell: most random 24 bits are within three errors of a code word.)
//! * The words of a transmission follow each other without gaps (A.5.2.6),
//!   so one good word gives the places of the others, before it and after,
//!   and these can be weaker.

use crate::word::{self, Preamble, Word};
use crate::{RATE, WORD_SYMBOLS};
use num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use std::sync::Arc;

/// Samples a symbol, and a step.
const SYMBOL: usize = 96;
const STEP: usize = 16;
/// Steps a symbol.
const SUB: usize = SYMBOL / STEP;
/// Steps a word.
const WORD: u64 = (WORD_SYMBOLS * SUB) as u64;
/// The spectrum's points (a symbol, padded): 31.25 Hz apart.
const NFFT: usize = 4 * SYMBOL;
pub const BIN_HZ: f64 = RATE / NFFT as f64;
/// Bins kept (to 3000 Hz), and between two tones.
const BINS: usize = 97;
const TONE_BINS: usize = 8;
/// Where the lowest tone is looked for (bins; 750 Hz is 24).
const LOW: usize = 10;
const HIGH: usize = BINS - 1 - 7 * TONE_BINS;
const PLACES: usize = HIGH - LOW + 1;
/// Steps kept (11 s): how far back a transmission is followed from its
/// first good word.
const KEEP: usize = 8192;

// The limits below, from 5 min of noise and 99 words at each SNR
// (2026-12-29): the best of noise's 7 million words fitted 0.73 (0.68 with
// an address), and 3 in 100 000 more than 0.68. A word sent at -6 dB
// (2500 Hz) fits 0.93 in the median and 0.84 at worst, with 35 and 21 of
// its bits unanimous; at -4 dB 0.98 and 0.94.

/// Bits (of 49) that must agree in all three repeats before a word is
/// decoded (noise: 12 on average).
const UNANIMOUS: u32 = 20;
/// The fit of a word that starts a transmission: with an address, and
/// with anything else.
const START: f32 = 0.78;
const START_OTHER: f32 = 0.84;
/// ... and of the ones next to it: an address or text, and other data.
const NEXT: f32 = 0.68;
const NEXT_ANY: f32 = 0.74;
/// Words missing in a row that end a transmission.
const MISSING: usize = 3;
/// What makes it one: this many good words (no real one has fewer: a call
/// has TO and TIS, a sounding its address twice), half of its words
/// readable, and tones this far over the noise (dB in 2500 Hz).
const WORDS: usize = 2;
const GOOD: f32 = 0.78;
const SNR: f32 = -9.0;
/// What tells it from other signals, which fit words now and then (RTTY
/// and CW in a contest: one in four channel hours): the tones sent are the
/// strongest of the eight in this share of the symbols, and steady. In
/// ten minutes of 20 m real ones had 0.60 (at -8 dB) to 0.98 and 0.75 to
/// 0.93, the 170 others less than 0.5 or less than 0.6.
const CLEAR: f32 = 0.55;
const STEADY: f32 = 0.65;

/// A word as heard.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Heard {
    pub word: Word,
    /// How well the word fits what was heard (0.5: noise, 1: perfectly).
    pub fit: f32,
}

/// A transmission: its words, `None` for one that wasn't readable.
#[derive(Clone, Debug)]
pub struct Transmission {
    /// Counts up from 1.
    pub id: u32,
    /// Start of the first word and end of the last (s of audio).
    pub start: f64,
    pub end: f64,
    /// Audio frequency of the lowest tone (Hz; 750 when tuned right).
    pub hz: f64,
    /// SNR in 2500 Hz (dB).
    pub snr: f32,
    pub words: Vec<Option<Heard>>,
    /// Over: no more words will come.
    pub done: bool,
    /// Share of the symbols whose tone was the strongest.
    pub clear: f32,
    /// How steady the tones were (1: all of one level; noise 0.8).
    pub steady: f32,
    /// Has been one (it stays reported to its end).
    real: bool,
}

impl Transmission {
    /// No chance fit of something else.
    fn is_real(&self) -> bool {
        let good = |h: &&Heard| h.fit >= GOOD;
        self.words.iter().flatten().filter(good).count() >= WORDS
            && 2 * self.words.iter().flatten().count() >= self.words.len()
            && self.snr >= SNR
            && self.clear >= CLEAR
            && self.steady >= STEADY
    }
}

struct Open {
    tx: Transmission,
    place: usize,
    /// The step the last word (heard or not) ended at.
    at: u64,
    missing: usize,
    /// Sums over the words' symbols: the tone sent, the others, and the
    /// tone a bin below and above.
    level: [f64; 4],
    /// Over the words' symbols, each tone against its own usual level (a
    /// carrier may stand on one): how many there were, how often the tone sent
    /// was the strongest, the sum of its amplitudes and of their squares.
    shape: [f64; 4],
}

#[derive(Clone, Copy)]
struct Candidate {
    at: u64,
    place: usize,
    heard: Heard,
}

pub struct Decoder {
    fft: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex32>,
    fbuf: Vec<Complex32>,
    audio: Vec<f32>,
    /// Steps done; step k's symbol ends at sample 16 k + 96.
    steps: u64,
    /// Rings by step: amplitudes per bin, soft bits per place.
    amp: Vec<[f32; BINS]>,
    soft: Vec<[[f32; 3]; PLACES]>,
    /// The signs of a word's soft bits, by the step's place in a symbol: the
    /// latest 49, the 49 before them and the first 49.
    signs: Vec<[[u64; 3]; PLACES]>,
    /// Each bin's usual amplitude, and the usual sum of a symbol's tones.
    usual: [f32; BINS],
    total: [f32; PLACES],
    candidates: Vec<Candidate>,
    open: Vec<Open>,
    /// Where the last transmission ended (step), per place.
    ended: [u64; PLACES],
    last_id: u32,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decoder {
    pub fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(NFFT);
        Decoder {
            scratch: vec![Complex32::default(); fft.get_inplace_scratch_len()],
            fft,
            fbuf: vec![Complex32::default(); NFFT],
            audio: Vec::new(),
            steps: 0,
            amp: vec![[0.0; BINS]; KEEP],
            soft: vec![[[0.0; 3]; PLACES]; KEEP],
            signs: vec![[[0; 3]; PLACES]; SUB],
            usual: [0.0; BINS],
            total: [0.0; PLACES],
            candidates: vec![],
            open: vec![],
            ended: [0; PLACES],
            last_id: 0,
        }
    }

    /// Seconds of audio taken.
    pub fn now(&self) -> f64 {
        (self.steps as f64 * STEP as f64 + self.audio.len() as f64) / RATE
    }

    /// Takes audio (12 kHz, USB); returns the transmissions that began,
    /// went on or ended.
    pub fn push(&mut self, x: &[f32]) -> Vec<Transmission> {
        self.audio.extend_from_slice(x);
        let mut changed = vec![];
        let mut p = 0;
        while p + SYMBOL <= self.audio.len() {
            self.step(p);
            p += STEP;
            self.follow(&mut changed);
            self.begin(&mut changed);
        }
        self.audio.drain(..p);
        // the latest state of each
        let mut out: Vec<Transmission> = vec![];
        for t in changed.into_iter().filter(|t| t.real) {
            match out.iter_mut().find(|o| o.id == t.id) {
                Some(o) => *o = t,
                None => out.push(t),
            }
        }
        out
    }

    /// Ends what is going on (no more audio).
    pub fn finish(&mut self) -> Vec<Transmission> {
        let mut out = vec![];
        for o in std::mem::take(&mut self.open) {
            out.extend(self.close(o).filter(|t| t.real));
        }
        out
    }

    /// One step: the spectrum of a symbol's length at `p`, its soft bits,
    /// and the words that may end here.
    fn step(&mut self, p: usize) {
        let k = self.steps;
        self.steps += 1;
        self.fbuf.fill(Complex32::default());
        for (b, &a) in self.fbuf.iter_mut().zip(&self.audio[p..p + SYMBOL]) {
            b.re = a;
        }
        self.fft
            .process_with_scratch(&mut self.fbuf, &mut self.scratch);
        let i = (k % KEEP as u64) as usize;
        for (a, z) in self.amp[i].iter_mut().zip(&self.fbuf) {
            *a = z.norm();
        }
        if k.is_multiple_of(64) || (k < 64 && k.is_multiple_of(6)) {
            self.usual();
        }
        // (after silence or a jump of the level, what's usual lags behind)
        let mut s = self.amp[i];
        let now = *s.select_nth_unstable_by(BINS / 2, f32::total_cmp).1;
        let mut white = [0f32; BINS];
        for (w, (a, u)) in white.iter_mut().zip(self.amp[i].iter().zip(&self.usual)) {
            *w = a / u.max(0.5 * now).max(1e-20);
        }
        for q in 0..PLACES {
            let a: [f32; 8] = std::array::from_fn(|t| white[LOW + q + t * TONE_BINS]);
            let sum: f32 = a.iter().sum();
            self.total[q] += (sum - self.total[q]) / (k + 1).min(256) as f32;
            let n = 1.0 / (sum + self.total[q]).max(1e-20);
            self.soft[i][q] = std::array::from_fn(|b| {
                let (mut one, mut zero) = (0f32, 0f32);
                for (t, &v) in a.iter().enumerate() {
                    if word::GRAY[t] >> (2 - b) & 1 != 0 {
                        one = one.max(v);
                    } else {
                        zero = zero.max(v);
                    }
                }
                (one - zero) * n
            });
            let s = &mut self.signs[(k % SUB as u64) as usize][q];
            let new = self.soft[i][q]
                .iter()
                .fold(0, |v, l| v << 1 | (*l > 0.0) as u64);
            const M: u64 = (1 << word::BITS) - 1;
            const S: usize = word::BITS - 3;
            *s = [
                (s[0] << 3 | new) & M,
                (s[1] << 3 | s[0] >> S) & M,
                (s[2] << 3 | s[1] >> S) & M,
            ];
        }
        if k < WORD {
            return;
        }
        // (within the words of a transmission going on there's nothing to find)
        let mut busy = [false; PLACES];
        for o in self.open.iter().filter(|o| o.missing == 0) {
            let near = TONE_BINS / 2;
            busy[o.place.saturating_sub(near)..=(o.place + near).min(PLACES - 1)].fill(true);
        }
        for (q, busy) in busy.into_iter().enumerate() {
            if busy {
                continue;
            }
            let [a, b, c] = self.signs[(k % SUB as u64) as usize][q];
            let differ = (a ^ b) | (b ^ c);
            if word::BITS as u32 - differ.count_ones() < UNANIMOUS {
                continue;
            }
            let h = self.read(k, q);
            let w = h.word;
            let need = match w.preamble() {
                Preamble::Cmd if w.text() || w.command() => START_OTHER,
                Preamble::Data | Preamble::Rep if w.text() => START_OTHER,
                Preamble::Cmd | Preamble::Data | Preamble::Rep => continue,
                _ if w.address() => START,
                _ => continue,
            };
            if h.fit >= need {
                self.candidates.push(Candidate {
                    at: k,
                    place: q,
                    heard: h,
                });
            }
        }
    }

    /// Each bin's median over the last half second.
    fn usual(&mut self) {
        let n = (self.steps / 6 + 1).min(64);
        let mut v = [0f32; 64];
        for b in 0..BINS {
            for (j, v) in v[..n as usize].iter_mut().enumerate() {
                *v = self.amp[((self.steps - 1 - 6 * j as u64) % KEEP as u64) as usize][b];
            }
            let v = &mut v[..n as usize];
            let m = v.len() / 2;
            self.usual[b] = *v.select_nth_unstable_by(m, f32::total_cmp).1;
        }
        // outside the passband there's nothing to compare with
        let mut s = self.usual;
        let mid = *s.select_nth_unstable_by(BINS / 2, f32::total_cmp).1;
        for u in &mut self.usual {
            *u = u.max(0.25 * mid);
        }
    }

    /// The 147 soft bits of the word ending at step `at`.
    fn bits(&self, at: u64, place: usize) -> [f32; 3 * word::BITS] {
        let mut l = [0f32; 3 * word::BITS];
        let first = at - (WORD - SUB as u64);
        for (s, l) in l.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            *l = self.soft[((first + (s * SUB) as u64) % KEEP as u64) as usize][place];
        }
        l
    }

    /// The most likely word ending at step `at`.
    fn read(&self, at: u64, place: usize) -> Heard {
        const B: usize = word::BITS;
        let l = self.bits(at, place);
        let sum: [f32; B] = std::array::from_fn(|i| l[i] + l[i + B] + l[i + 2 * B]);
        let word = Word::decode(&sum);
        let sent = word.encode();
        let (mut with, mut all) = (0f32, 1e-20f32);
        for (i, &v) in sum.iter().enumerate() {
            with += if sent >> (B - 1 - i) & 1 != 0 { v } else { -v };
        }
        for v in l {
            all += v.abs();
        }
        Heard {
            word,
            fit: with / all,
        }
    }

    /// The word near step `at` of a transmission, if it's one: `before` is
    /// what the word before it was. Returns the step it ends at, too.
    fn next(&self, at: u64, place: usize, before: Option<Preamble>) -> Option<(u64, Heard)> {
        let (k, h) = (at.saturating_sub(1).max(WORD)..=at + 1)
            .filter(|&k| k < self.steps && self.steps - k + WORD < KEEP as u64)
            .map(|k| (k, self.read(k, place)))
            .max_by(|a, b| a.1.fit.total_cmp(&b.1.fit))?;
        let w = h.word;
        let need = match w.preamble() {
            p @ (Preamble::Data | Preamble::Rep) if before == Some(p) => return None,
            Preamble::Data | Preamble::Rep if w.address() || w.text() => NEXT,
            // (a command's data can be anything)
            Preamble::Data | Preamble::Rep => NEXT_ANY,
            Preamble::Cmd if w.text() || w.command() => NEXT,
            Preamble::Cmd => return None,
            _ if w.address() => NEXT,
            _ => return None,
        };
        (h.fit >= need).then_some((k, h))
    }

    /// The transmissions going on: their next words.
    fn follow(&mut self, changed: &mut Vec<Transmission>) {
        let mut i = 0;
        while i < self.open.len() {
            if self.steps < self.open[i].at + WORD + 2 {
                i += 1;
                continue;
            }
            let mut o = self.open.swap_remove(i);
            let last = o.tx.words.last().copied().flatten();
            match self.next(o.at + WORD, o.place, last.map(|h| h.word.preamble())) {
                Some((at, h)) => {
                    o.at = at;
                    o.missing = 0;
                    o.tx.words.push(Some(h));
                    self.measure(&mut o, at, h.word);
                    o.tx.real |= o.tx.is_real();
                    changed.push(o.tx.clone());
                }
                None => {
                    o.at += WORD;
                    o.missing += 1;
                    o.tx.words.push(None);
                }
            }
            if o.missing >= MISSING {
                changed.extend(self.close(o));
            } else {
                self.open.push(o);
            }
        }
    }

    /// A new transmission from the best of the candidates close together.
    fn begin(&mut self, changed: &mut Vec<Transmission>) {
        let Some(first) = self.candidates.iter().map(|c| c.at).min() else {
            return;
        };
        // Repeated three times, a word half fits some symbols early and late,
        // too: the best of a word's time is the one.
        if self.steps < first + WORD {
            return;
        }
        let c = *self
            .candidates
            .iter()
            .max_by(|a, b| a.heard.fit.total_cmp(&b.heard.fit))
            .unwrap();
        let c = self.settle(c);
        // (others at the same time may be another transmission's)
        self.candidates
            .retain(|d| d.place.abs_diff(c.place) > TONE_BINS / 2 && d.at > first);
        let near = |p: usize| p.abs_diff(c.place) <= TONE_BINS / 2;
        if let Some(i) = self.open.iter().position(|o| near(o.place)) {
            // its own words come here too; another station answering ends it
            let o = &self.open[i];
            if c.at <= o.at - o.missing as u64 * WORD + SUB as u64 {
                return;
            }
            let o = self.open.swap_remove(i);
            changed.extend(self.close(o));
        }
        self.last_id += 1;
        let mut o = Open {
            tx: Transmission {
                id: self.last_id,
                start: 0.0,
                end: 0.0,
                hz: 0.0,
                snr: 0.0,
                words: vec![],
                done: false,
                real: false,
                clear: 0.0,
                steady: 0.0,
            },
            place: c.place,
            at: c.at,
            missing: 0,
            level: [0.0; 4],
            shape: [0.0; 4],
        };
        // the words before it, the latest first
        let mut back = vec![Some(c.heard)];
        self.measure(&mut o, c.at, c.heard.word);
        let (mut at, mut missing) = (c.at, 0);
        while missing < MISSING && at >= 2 * WORD {
            match self.next(at - WORD, c.place, None) {
                Some((k, h)) if k > self.ended[c.place] + WORD / 2 => {
                    at = k;
                    missing = 0;
                    back.push(Some(h));
                    self.measure(&mut o, k, h.word);
                }
                _ => {
                    at -= WORD;
                    missing += 1;
                    back.push(None);
                }
            }
        }
        while back.last() == Some(&None) {
            back.pop();
        }
        back.reverse();
        let n = back.len() as u64;
        o.tx.start = self.time(c.at) - (n * WORD) as f64 * STEP as f64 / RATE;
        o.tx.words = back;
        o.tx.real |= o.tx.is_real();
        changed.push(o.tx.clone());
        self.open.push(o);
    }

    /// The place and step near a candidate where its tones are strongest:
    /// a good signal fits as well a little off.
    fn settle(&self, c: Candidate) -> Candidate {
        let tones = c.heard.word.tones();
        let level = |at: u64, place: usize| -> f32 {
            let first = at - (WORD - SUB as u64);
            let amp = |(s, t): (usize, &u8)| {
                self.amp[((first + (s * SUB) as u64) % KEEP as u64) as usize]
                    [LOW + place + *t as usize * TONE_BINS]
            };
            tones.iter().enumerate().map(amp).sum()
        };
        let near = TONE_BINS / 2 - 1;
        let mut best = (level(c.at, c.place), c);
        for place in c.place.saturating_sub(near)..=(c.place + near).min(PLACES - 1) {
            for at in
                c.at.saturating_sub(SUB as u64 - 1).max(WORD)..(c.at + SUB as u64).min(self.steps)
            {
                let l = level(at, place);
                if l > best.0 {
                    let heard = self.read(at, place);
                    if heard.word == c.heard.word {
                        best = (l, Candidate { at, place, heard });
                    }
                }
            }
        }
        best.1
    }

    /// The end of the symbol of step `k` (s).
    fn time(&self, k: u64) -> f64 {
        (k * STEP as u64 + SYMBOL as u64) as f64 / RATE
    }

    fn close(&mut self, mut o: Open) -> Option<Transmission> {
        while o.tx.words.last() == Some(&None) {
            o.tx.words.pop();
            o.at -= WORD;
        }
        for (p, e) in self.ended.iter_mut().enumerate() {
            if p.abs_diff(o.place) <= TONE_BINS / 2 {
                *e = o.at;
            }
        }
        o.tx.done = true;
        o.tx.real |= o.tx.is_real();
        Some(o.tx)
    }

    /// Level and frequency, with a word more.
    fn measure(&self, o: &mut Open, at: u64, w: Word) {
        let first = at - (WORD - SUB as u64);
        let b0 = LOW + o.place;
        for (s, t) in w.tones().iter().enumerate() {
            let a = &self.amp[((first + (s * SUB) as u64) % KEEP as u64) as usize];
            let p = |b: usize| (a[b] as f64).powi(2);
            let b = b0 + *t as usize * TONE_BINS;
            let all: f64 = (0..8).map(|t| p(b0 + t * TONE_BINS)).sum();
            let white: [f64; 8] = std::array::from_fn(|t| {
                let b = b0 + t * TONE_BINS;
                (a[b] / self.usual[b].max(1e-20)) as f64
            });
            let v = white[*t as usize];
            o.shape[0] += 1.0;
            o.shape[1] += white.iter().all(|w| *w <= v) as u8 as f64;
            o.shape[2] += v;
            o.shape[3] += v * v;
            o.level[0] += p(b);
            o.level[1] += (all - p(b)) / 7.0;
            o.level[2] += p(b - 1);
            o.level[3] += if b + 1 < BINS { p(b + 1) } else { p(b - 1) };
        }
        let [n, first, sum, squares] = o.shape;
        o.tx.clear = (first / n) as f32;
        o.tx.steady = (sum * sum / (n * squares.max(1e-30))) as f32;
        let [s, n, lo, hi] = o.level;
        // (the bins' noise is 125 Hz of it)
        o.tx.snr = (10.0 * ((s / n.max(1e-30) - 1.0).max(1e-3) * 125.0 / 2500.0).log10()) as f32;
        let bend = 2.0 * s - lo - hi;
        let off = if bend > 0.0 {
            0.5 * (hi - lo) / bend
        } else {
            0.0
        };
        o.tx.hz = (b0 as f64 + off.clamp(-0.5, 0.5)) * BIN_HZ;
        o.tx.end = o.tx.end.max(self.time(at));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame;

    use crate::synth::{add_noise, address, audio, message, sigma};

    fn call() -> Vec<Word> {
        let mut w = vec![Word::new(Preamble::To, "ABC"); 5];
        w.extend(message("TESTING 1 2 3"));
        w.extend(address(Preamble::Tis, "N0CALL"));
        w
    }

    fn run(x: &[f32]) -> Vec<Transmission> {
        let mut d = Decoder::new();
        let mut all: Vec<Transmission> = vec![];
        let mut take = |t: Vec<Transmission>| {
            for t in t {
                match all.iter_mut().find(|o| o.id == t.id) {
                    Some(o) => *o = t,
                    None => all.push(t),
                }
            }
        };
        for c in x.chunks(1000) {
            take(d.push(c));
        }
        take(d.finish());
        all
    }

    fn padded(w: &[Word], f0: f64, snr: f32, seed: u64) -> Vec<f32> {
        let mut x = vec![0.0; 15_007];
        x.extend(audio(w, f0, 0.1));
        x.extend(vec![0.0; 24_000]);
        add_noise(&mut x, sigma(0.1, snr), seed);
        x
    }

    #[test]
    fn tuned_and_mistuned() {
        let w = call();
        for (i, f0) in [750.0, 741.0, 1015.0, 437.0, 1240.0]
            .into_iter()
            .enumerate()
        {
            let t = run(&padded(&w, f0, 0.0, 5 + i as u64));
            assert_eq!(t.len(), 1, "{f0}: {t:?}");
            let got: Vec<Word> = t[0].words.iter().map(|h| h.unwrap().word).collect();
            assert_eq!(got, w, "{f0}");
            assert!((t[0].hz - f0).abs() < 4.0, "{f0}: {}", t[0].hz);
            assert!((t[0].snr - 0.0).abs() < 1.5, "{f0}: {}", t[0].snr);
            assert!((t[0].start - 1.25).abs() < 0.01, "{}", t[0].start);
            assert!((t[0].end - t[0].start - 0.392 * w.len() as f64).abs() < 0.01);
            assert!(t[0].done);
            let f = frame::read(&t[0].words);
            assert_eq!(f.messages, ["TESTING 1 2 3"]);
        }
    }

    /// A carrier on a tone, stronger than the signal.
    #[test]
    fn carrier_on_a_tone() {
        let w = call();
        let mut x = padded(&w, 750.0, 6.0, 9);
        for (i, v) in x.iter_mut().enumerate() {
            *v += 0.15 * (std::f64::consts::TAU * 1507.0 * i as f64 / RATE).sin() as f32;
        }
        let t = run(&x);
        assert_eq!(t.len(), 1);
        let f = frame::read(&t[0].words);
        assert_eq!(
            (f.to, f.from.as_deref()),
            (vec!["ABC".into()], Some("N0CALL"))
        );
    }

    /// The answer comes at once, in another word phase.
    #[test]
    fn two_stations() {
        let say = |a, b, seed| {
            let mut w = address(Preamble::To, a);
            w.extend(address(Preamble::Tis, b));
            padded(&w, 750.0, 10.0, seed)
        };
        let mut x = say("ABC", "XYZ", 1);
        x.truncate(15_007 + 2 * 4704 + 1500);
        x.extend(say("XYZ", "ABC", 2).split_off(15_000));
        let t = run(&x);
        assert_eq!(t.len(), 2, "{t:?}");
        assert_eq!(
            frame::read(&t[1].words).from.as_deref(),
            Some("ABC"),
            "{t:?}"
        );
    }

    #[test]
    fn nothing_in_noise() {
        // (silence first)
        let mut x = vec![0.0; 12_000 * 120];
        add_noise(&mut x[12_345..], 0.1, 77);
        assert!(run(&x).is_empty());
    }
}
