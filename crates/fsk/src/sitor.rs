// SPDX-License-Identifier: GPL-3.0-or-later
//! SITOR-B (ITU-R M.625 collective mode, NAVTEX): bits to characters.
//!
//! 100 Bd, seven-bit words with four marks each. Even slots (DX) carry
//! the message, odd ones (RX) the same words again five slots later, so a
//! fade shorter than 350 ms leaves one copy. Before a message DX and RX
//! carry the two phasing signals.
//!
//! * [`Clock`]: the bits' timing from the transitions of the last seconds,
//!   each weighed by how clear it is. A loop corrected by every zero
//!   crossing walks off by whole bits on the noise in a fade, and every
//!   later word is then read across two.
//! * [`Reader`]: which of the 14 alignments (a DX and an RX slot) the bits
//!   have, judged over the words around each one by how well they fit the
//!   code, so a bit lost all the same costs a few characters, and the next
//!   station on the frequency is read from its phasing on. A word is read
//!   from the sum of both copies' soft bits: the most likely of the code's
//!   35 words, and how likely it is. Nothing but the signal decides: no
//!   dictionary, no neighbouring letters.

use crate::charset::{C476_ALPHA, C476_FIGS, C476_LTRS, C476_REP, w4};
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::OnceLock;

/// Bits from a DX slot's first bit to its RX copy's.
const RX: usize = 35;
/// Bits a word's reading spans: DX, four slots between, RX.
const SPAN: usize = RX + 7;
/// Bits from one DX slot to the next: the number of alignments too.
const PAIR: usize = 14;
/// Words ahead the alignment is judged by.
const AHEAD: usize = 12;
/// How much better (soft-bit units) another alignment must fit those.
const MARGIN: f32 = 30.0;
/// A soft bit's largest value: an impulse is not certainty.
const CLIP: f32 = 12.0;

/// The bit clock: feed it zero crossings, ask it where bits end.
#[derive(Clone, Debug)]
pub struct Clock {
    t: f64,
    z: (f64, f64),
}

impl Clock {
    /// The crossings' memory (bits).
    const MEMORY: f64 = 250.0;

    /// `t`: a bit's length (samples).
    pub fn new(t: f64) -> Self {
        Clock { t, z: (0.0, 0.0) }
    }

    /// A zero crossing at `c`, `w` how clear (0..1).
    pub fn crossing(&mut self, c: f64, w: f64) {
        let p = 2.0 * PI * c / self.t;
        self.z.0 += w * p.cos();
        self.z.1 += w * p.sin();
    }

    /// One bit on: older crossings count for less.
    pub fn fade(&mut self) {
        let k = 1.0 - 1.0 / Self::MEMORY;
        self.z = (self.z.0 * k, self.z.1 * k);
    }

    /// How far (samples) a crossing expected at `c` is from where they are.
    pub fn error(&self, c: f64) -> f64 {
        if self.z.0.hypot(self.z.1) < 1e-9 {
            return 0.0;
        }
        let e = self.z.1.atan2(self.z.0) / (2.0 * PI) - c / self.t;
        (e - e.round()) * self.t
    }
}

/// A received bit.
#[derive(Clone, Copy, Debug)]
pub struct Bit {
    /// Soft value: the log-likelihood ratio of a mark, about.
    pub v: f32,
    /// The keyed tone's amplitude and the other's.
    pub on: f32,
    pub off: f32,
    /// Its time (s).
    pub t: f64,
}

/// Soft bits from the two tones' amplitudes: the difference of their
/// powers over the noise's (the log-likelihood ratio for non-coherent
/// detection on a fading channel, where sums over copies are optimal).
/// Each tone's power while the other is keyed is taken off, so a steady
/// carrier on one of them does not decide.
#[derive(Clone, Debug, Default)]
pub struct Llr {
    /// Each tone's mean power while off, and how many bits it is over.
    off: [f64; 2],
    n: [f64; 2],
    /// The keyed tone's mean power over that.
    on: f64,
    m: f64,
}

impl Llr {
    /// The memory (bits off).
    const MEMORY: f64 = 60.0;

    /// The bit with amplitudes `lo` and `hi`: > 0 the upper tone.
    pub fn bit(&mut self, lo: f32, hi: f32) -> f32 {
        let p = [f64::from(lo).powi(2), f64::from(hi).powi(2)];
        let k = usize::from(p[0] - self.off[0] > p[1] - self.off[1]);
        self.n[k] = (self.n[k] + 1.0).min(Self::MEMORY);
        self.off[k] += (p[k] - self.off[k]) / self.n[k];
        self.m = (self.m + 1.0).min(4.0 * Self::MEMORY);
        self.on += (p[1 - k] - self.off[1 - k] - self.on) / self.m;
        let noise = (0.5 * (self.off[0] + self.off[1])).max(1e-30);
        // a weak signal's bits say less: S / (S + N)
        let trust = (1.0 - noise / self.on.max(1e-30)).clamp(0.0, 1.0);
        (trust * (p[1] - self.off[1] - p[0] + self.off[0]) / noise) as f32
    }
}

/// A word read from its two copies.
#[derive(Clone, Copy, Debug)]
pub struct Word {
    /// The CCIR 476 word, or None: the phasing signals.
    pub code: Option<u32>,
    /// Its probability, among the code's words and none of them.
    pub p: f32,
    /// The probability of LTRS or FIGS.
    pub shift: f32,
    /// How badly the best word fits (soft-bit units; 0: every bit agrees;
    /// at most BOTH_LOST).
    pub cost: f32,
}

fn codes() -> &'static [u32] {
    static C: OnceLock<Vec<u32>> = OnceLock::new();
    C.get_or_init(|| (0..128).filter(|&c| w4(c)).collect())
}

/// What it costs (in score, twice a log-probability) to take one copy for
/// noise or interference rather than the word: its bits then say nothing
/// (2^-7), and that happens to about one copy in twenty.
const ONE_LOST: f32 = 15.7;
/// The same for both: 2^-14 against one word of 36, one time in a hundred.
const BOTH_LOST: f32 = 21.4;

/// The word whose DX copy is `dx`, RX copy `rx` (seven soft bits each).
pub fn read(dx: &[f32], rx: &[f32]) -> Word {
    let sum = |v: &[f32]| v.iter().map(|x| x.abs()).sum::<f32>();
    let (all_dx, all_rx) = (sum(dx), sum(rx));
    let copy = |c: u32, v: &[f32], all: f32| -> f32 {
        let s: f32 = (0..7)
            .map(|k| if (c >> k) & 1 == 1 { v[k] } else { -v[k] })
            .sum();
        s.max(all - ONE_LOST)
    };
    let ph = copy(C476_REP, dx, all_dx) + copy(C476_ALPHA, rx, all_rx);
    let s: Vec<f32> = codes()
        .iter()
        .map(|&c| copy(c, dx, all_dx) + copy(c, rx, all_rx))
        .collect();
    let (mut best, mut code) = (ph, None);
    for (&c, &v) in codes().iter().zip(&s) {
        if v > best {
            (best, code) = (v, Some(c));
        }
    }
    let lost = all_dx + all_rx - BOTH_LOST;
    let top = best.max(lost);
    let like = |v: f32| (0.5 * (v - top)).exp();
    let sum: f32 = like(lost) + like(ph) + s.iter().map(|&v| like(v)).sum::<f32>();
    let shift: f32 = codes()
        .iter()
        .zip(&s)
        .filter(|(c, _)| [C476_LTRS, C476_FIGS].contains(c))
        .map(|(_, &v)| like(v))
        .sum();
    Word {
        code,
        p: like(best) / sum,
        shift: (shift + 2.0 / 36.0 * like(lost)) / sum,
        cost: all_dx + all_rx - top,
    }
}

/// Bits in, words out, about 2 s later.
#[derive(Clone, Debug, Default)]
pub struct Reader {
    bits: VecDeque<Bit>,
    /// The word starting at each bit, as far as they are complete.
    words: VecDeque<Word>,
    /// The next DX slot's first bit (an index into `bits`), once aligned.
    next: Option<usize>,
}

impl Reader {
    pub fn push(&mut self, mut b: Bit) {
        b.v = b.v.clamp(-CLIP, CLIP);
        self.bits.push_back(b);
        let n = self.words.len();
        if self.bits.len() >= n + SPAN {
            let v: [f32; SPAN] = std::array::from_fn(|k| self.bits[n + k].v);
            self.words.push_back(read(&v[..7], &v[RX..]));
        }
    }

    /// The next word with the bits of both copies, once the words ahead
    /// that judge the alignment are there.
    pub fn pop(&mut self) -> Option<(Word, [Bit; 14])> {
        if self.words.len() < PAIR * (AHEAD + 1) + self.next.unwrap_or(0) {
            return None;
        }
        // the cost of n words from bit i on
        let cost =
            |i: usize, n: usize| -> f32 { (0..n).map(|k| self.words[i + PAIR * k].cost).sum() };
        let mut i = match self.next {
            Some(i) => i,
            None => (0..PAIR)
                .min_by(|&a, &b| cost(a, AHEAD).total_cmp(&cost(b, AHEAD)))
                .expect("14"),
        };
        // the best other alignment ahead: the DX slots nearest this one
        let here = cost(i, AHEAD);
        let lo = i.saturating_sub(PAIR / 2);
        let (j, there) = (lo..lo + PAIR)
            .map(|j| (j, cost(j, AHEAD)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("14");
        if j != i && here - there > MARGIN {
            // it changes where the words so far and those to come fit best
            // together: now, or some words on
            let split = |k: usize| cost(i, k) + cost(j + PAIR * k, AHEAD - k);
            let k = (0..AHEAD)
                .min_by(|&a, &b| split(a).total_cmp(&split(b)))
                .expect("some");
            if k == 0 {
                i = j;
            }
        }
        let w = self.words[i];
        let b = std::array::from_fn(|k| self.bits[i + if k < 7 { k } else { RX - 7 + k }]);
        // a pair's worth is kept behind, so the alignment can go back
        let next = i + PAIR;
        let cut = next.saturating_sub(PAIR / 2);
        self.bits.drain(..cut);
        self.words.drain(..cut);
        self.next = Some(next - cut);
        Some((w, b))
    }
}
