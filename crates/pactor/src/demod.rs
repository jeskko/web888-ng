// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio to calls. A grid of tones covers the passband; every pair of them a
//! shift apart is a place where a station may call. How far a place's two
//! tones are apart is kept for a second, over 10 and over 5 ms, every 2.5 ms.
//!
//! A call holds its address twice, at two speeds: where they agree is a call.
//! It is repeated every 1.25 s until someone answers, and so is the packet
//! that follows, with the caller's address, until it has been acknowledged:
//! the repeats are added up. A packet counts with a good checksum only.

use crate::RATE;
use crate::text::{self, Robust};
use std::collections::VecDeque;

/// Between two tones of the grid (Hz), and tones in a shift.
const STEP: f64 = 25.0;
const APART: usize = 8;
/// Samples between two looks at the tones (2.5 ms).
const HOP: usize = 30;
/// Looks in a second.
const HZ: f64 = RATE / HOP as f64;
/// Looks in a call, and in a packet: 0.96 s.
const LONG: u64 = 384;
/// Looks in a robust call.
const ROBUST: u64 = 88 * 4;
/// From one call or packet to the next, also on the long path (1.4 s).
const CYCLE: u64 = 500;
const CYCLE_LONG: u64 = 560;
/// Looks kept.
const KEEP: u64 = 512;
/// The most bits of 48 that the two copies of an address may differ in.
const DIFFER: u32 = 5;
/// Looks to wait for a better one of the same call.
const SETTLE: u64 = 10;
/// Where a packet may start around its time, in looks.
const OFF: u64 = 4;
/// How far off its beat a repeated call may be, in looks.
const BEAT: u64 = 8;
/// Cycles the caller's packet is looked for in, and those added up.
const CYCLES: u64 = 24;
const ADDED: usize = 8;
/// Below what no call can be read (dB). A "call" there is part of a signal that
/// never pauses: it is its own noise.
const FAINT: f32 = -9.0;
/// Calls followed at a time.
const RUNS: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A call for a station, the usual one.
    Call,
    /// A call for a station in the robust mode.
    Robust,
    /// A station that says it is free.
    Free,
}

/// A call. When its caller becomes known it comes again, with the same
/// `start` and `freq`.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// Of its first call, and the end of what was heard last (seconds from
    /// the first sample).
    pub start: f64,
    pub end: f64,
    /// The middle of its tones (Hz).
    pub freq: f64,
    /// dB in 2500 Hz.
    pub snr: f32,
    pub kind: Kind,
    /// The station called (not heard itself).
    pub to: Option<String>,
    /// The station on the air: the caller, once it has been answered, or the
    /// free one.
    pub from: Option<String>,
}

/// A call's address as read once.
#[derive(Clone)]
struct Found {
    /// The look it starts at.
    at: u64,
    place: usize,
    clear: f32,
    snr: f32,
    what: What,
}
#[derive(Clone)]
enum What {
    /// Its bits (one: positive), and in how many the two copies differ.
    Call(Box<[f32; 64]>, u32),
    Robust(Robust, String),
}

impl What {
    fn same(&self, other: &What) -> bool {
        match (self, other) {
            (What::Call(a, _), What::Call(b, _)) => {
                let differ = |(a, b): (&f32, &f32)| (*a > 0.0) != (*b > 0.0);
                a.iter().zip(&**b).filter(|&p| differ(p)).count() <= 8
            }
            (What::Robust(k, a), What::Robust(l, b)) => (k, a) == (l, b),
            _ => false,
        }
    }
}

/// The same call again and again.
struct Run {
    heard: Heard,
    place: usize,
    last: u64,
    cycle: u64,
    /// The address, added up.
    sum: [f32; 64],
    calls: u32,
    told: bool,
    /// Cycles since the last call, and what was in them: for each start,
    /// place and speed, the bits.
    cycles: u64,
    slots: VecDeque<Vec<f32>>,
}

pub struct Decoder {
    low: f64,
    first: usize,
    tones: usize,
    wave: Vec<[f32; 2]>,
    waves: Vec<[f32; 2]>,
    /// The last four looks' sums of each tone.
    sums: Vec<[[f32; 2]; 4]>,
    /// Over 10 ms and 5 ms.
    level: Vec<[f32; 2]>,
    noise: Vec<f32>,
    /// How much stronger each place's lower tone is, over 10 ms, over 5 ms,
    /// and the stronger one's level: a ring of `KEEP` looks.
    slow: Vec<f32>,
    fast: Vec<f32>,
    top: Vec<f32>,
    /// The signs of the first two, a bit a place.
    slow_bits: Vec<u128>,
    fast_bits: Vec<u128>,
    x: Vec<f32>,
    looks: u64,
    waiting: Vec<Found>,
    runs: Vec<Run>,
}

impl Decoder {
    /// Stations whose middle is from `lo` to `hi` (Hz).
    pub fn new(lo: f64, hi: f64) -> Decoder {
        let half = STEP * APART as f64 / 2.0;
        let first = ((lo - half) / STEP).ceil().max(1.0) as usize;
        let last = ((hi + half) / STEP).floor() as usize;
        // (a word's bits are the places)
        let tones = (last + 1)
            .saturating_sub(first)
            .clamp(APART + 1, APART + 128);
        let turn = (RATE / STEP) as usize;
        let wave: Vec<[f32; 2]> = (0..turn)
            .map(|i| {
                let (s, c) = (std::f64::consts::TAU * i as f64 / turn as f64).sin_cos();
                [c as f32, s as f32]
            })
            .collect();
        let of = |t: usize| (0..HOP).map(move |i| (first + t) * i % turn);
        let waves = (0..tones).flat_map(of).map(|i| wave[i]).collect();
        let kept = (tones - APART) * KEEP as usize;
        Decoder {
            low: first as f64 * STEP,
            first,
            tones,
            wave,
            waves,
            sums: vec![[[0.0; 2]; 4]; tones],
            level: vec![[0.0; 2]; tones],
            noise: vec![0.0; tones],
            slow: vec![0.0; kept],
            fast: vec![0.0; kept],
            top: vec![0.0; kept],
            slow_bits: vec![0; KEEP as usize],
            fast_bits: vec![0; KEEP as usize],
            x: vec![],
            looks: 0,
            waiting: vec![],
            runs: vec![],
        }
    }

    /// The whole of an SSB passband.
    pub fn hf() -> Decoder {
        Decoder::new(400.0, 2600.0)
    }

    fn places(&self) -> usize {
        self.tones - APART
    }

    pub fn push(&mut self, x: &[f32]) -> Vec<Heard> {
        self.x.extend_from_slice(x);
        let x = std::mem::take(&mut self.x);
        let mut out = vec![];
        let (hops, rest) = x.as_chunks::<HOP>();
        for h in hops {
            self.look(h);
            self.looks += 1;
            if self.looks >= KEEP {
                self.calls();
                self.robust();
                self.settle(&mut out);
                self.follow(&mut out);
            }
        }
        self.x = rest.to_vec();
        out
    }

    /// What was waiting for more audio.
    pub fn finish(&mut self) -> Vec<Heard> {
        self.push(&vec![0.0; HOP * 2 * SETTLE as usize])
    }

    /// The tones after a hop's samples.
    fn look(&mut self, x: &[f32]) {
        let turn = self.wave.len();
        let from = (self.looks % turn as u64) as usize * HOP % turn;
        let mut at = from * self.first % turn;
        let slot = (self.looks % 4) as usize;
        for (t, sums) in self.sums.iter_mut().enumerate() {
            let mut s = [0.0f32; 2];
            for (x, [c, d]) in x.iter().zip(&self.waves[t * HOP..]) {
                s[0] += x * c;
                s[1] += x * d;
            }
            let [c, d] = self.wave[at];
            at += from;
            if at >= turn {
                at -= turn;
            }
            sums[slot] = [s[0] * c - s[1] * d, s[0] * d + s[1] * c];
            let add = |a: [f32; 2], b: [f32; 2]| [a[0] + b[0], a[1] + b[1]];
            let abs = |a: [f32; 2]| (a[0] * a[0] + a[1] * a[1]).sqrt();
            let half = add(sums[slot], sums[(slot + 3) % 4]);
            let all = add(half, add(sums[(slot + 2) % 4], sums[(slot + 1) % 4]));
            self.level[t] = [abs(all), abs(half)];
            // the noise: what a fifth of the powers are below, slowly
            if (t + slot).is_multiple_of(4) {
                let p = self.level[t][0] * self.level[t][0];
                let rate = (10.0 / (self.looks + 1) as f32).clamp(2.5e-3, 5e-2);
                let n = &mut self.noise[t];
                if self.looks < 20 {
                    *n = n.max(p);
                } else if p < *n {
                    *n *= 1.0 - rate;
                } else {
                    *n *= 1.0 + rate / 4.0;
                }
                *n = n.max(1e-20);
            }
        }
        let (row, places) = ((self.looks % KEEP) as usize, self.places());
        let (mut a, mut b) = (0u128, 0u128);
        for p in 0..places {
            let (lo, hi) = (self.level[p], self.level[p + APART]);
            let (s, f, i) = (lo[0] - hi[0], lo[1] - hi[1], row * places + p);
            (self.slow[i], self.fast[i], self.top[i]) = (s, f, lo[0].max(hi[0]));
            a |= u128::from(s > 0.0) << p;
            b |= u128::from(f > 0.0) << p;
        }
        (self.slow_bits[row], self.fast_bits[row]) = (a, b);
    }

    /// The look that ends bit `i` of what started at `at`, at 100 and 200 Bd.
    fn slow_at(at: u64, i: usize) -> usize {
        ((at + 4 * i as u64 + 3) % KEEP) as usize
    }
    fn fast_at(at: u64, i: usize) -> usize {
        ((at + 2 * i as u64 + 1) % KEEP) as usize
    }

    fn snr(&self, at: u64, place: usize, bits: usize) -> f32 {
        let n = self.places();
        let p: f32 = (0..bits)
            .map(|i| self.top[Self::slow_at(at, i) * n + place].powi(2))
            .sum();
        let noise = (self.noise[place] + self.noise[place + APART]) / 2.0 / -(0.8f32.ln());
        let snr = (p / bits as f32 / noise - 1.0).max(0.01);
        10.0 * (snr * (100.0 / 2500.0)).log10()
    }

    /// Calls that end now.
    fn calls(&mut self) {
        let (at, n) = (self.looks - LONG, self.places());
        let all = if n == 128 { !0 } else { (1u128 << n) - 1 };
        // the first byte: 1, 0, 1, ..., at most one wrong; or the opposite
        let (mut off, mut offs, mut on, mut ons) = (0u128, 0u128, 0u128, 0u128);
        for i in 0..8 {
            let b = self.slow_bits[Self::slow_at(at, i)] ^ if i % 2 == 0 { !0 } else { 0 };
            offs |= off & b;
            off |= b;
            ons |= on & !b;
            on |= !b;
        }
        let mut hits = (!offs | !ons) & all;
        while hits != 0 {
            let p = hits.trailing_zeros() as usize;
            hits &= hits - 1;
            let mut differ = 0;
            for i in 0..48 {
                let a = self.slow_bits[Self::slow_at(at, 8 + i)];
                let b = self.fast_bits[Self::fast_at(at + 288, i)];
                differ += ((a ^ b) >> p & 1) as u32;
                if differ > DIFFER {
                    break;
                }
            }
            if differ > DIFFER {
                continue;
            }
            let sign = if !offs >> p & 1 != 0 { 1.0 } else { -1.0 };
            let mut bits = Box::new([0.0f32; 64]);
            for (i, b) in bits.iter_mut().enumerate() {
                *b = sign * self.slow[Self::slow_at(at, 8 + i) * n + p];
                if i < 48 {
                    *b += sign * self.fast[Self::fast_at(at + 288, i) * n + p];
                }
            }
            self.waiting.push(Found {
                at,
                place: p,
                clear: bits.iter().map(|b| b.abs()).sum(),
                snr: self.snr(at, p, 72),
                what: What::Call(bits, differ),
            });
        }
    }

    /// Robust calls and free signals that end now: of their bytes 6 to 10,
    /// 8 and 9 are 6 and 7 upside down and 10 is 6 again.
    fn robust(&mut self) {
        let (at, n) = (self.looks - ROBUST, self.places());
        let mut hits = if n == 128 { !0 } else { (1u128 << n) - 1 };
        for i in 0..8 {
            let b = |k: usize| self.slow_bits[Self::slow_at(at, k * 8 + i)];
            hits &= (b(6) ^ b(8)) & (b(7) ^ b(9)) & !(b(6) ^ b(10));
            if hits == 0 {
                return;
            }
        }
        while hits != 0 {
            let p = hits.trailing_zeros() as usize;
            hits &= hits - 1;
            let mut b = [0u8; 11];
            for i in 0..88 {
                b[i / 8] |= ((self.slow_bits[Self::slow_at(at, i)] >> p & 1) as u8) << (i % 8);
            }
            if let Some((kind, name)) = text::robust(&b) {
                let clear = (0..88)
                    .map(|i| self.slow[Self::slow_at(at, i) * n + p].abs())
                    .sum();
                self.waiting.push(Found {
                    at,
                    place: p,
                    clear,
                    snr: self.snr(at, p, 88),
                    what: What::Robust(kind, name),
                });
            }
        }
    }

    /// A call is read at many places and starts at once: takes the clearest.
    fn settle(&mut self, out: &mut Vec<Heard>) {
        // (robust ones are shorter, and known sooner)
        self.waiting.sort_by_key(|g| g.at);
        while let Some(f) = self.waiting.first() {
            // (when all of what begins about then has come)
            let over = |g: &Found| {
                let long = match g.what {
                    What::Call(..) => LONG,
                    What::Robust(..) => ROBUST,
                };
                self.looks >= g.at + long + SETTLE
            };
            if !over(f) {
                return;
            }
            let first = f.at;
            let best = (0..self.waiting.len())
                .filter(|&i| self.waiting[i].at - first <= SETTLE)
                .max_by(|&a, &b| self.waiting[a].clear.total_cmp(&self.waiting[b].clear));
            let best = best.unwrap();
            if !over(&self.waiting[best]) {
                return;
            }
            let best = self.waiting.swap_remove(best);
            // (a strong one is read from its sidelobes too)
            self.waiting.retain(|g| {
                g.at.abs_diff(best.at) > SETTLE
                    || g.place.abs_diff(best.place) > APART
                        && g.clear > 0.15 * best.clear
                        && !g.what.same(&best.what)
            });
            self.waiting.sort_by_key(|g| g.at);
            self.found(best, out);
        }
    }

    fn found(&mut self, f: Found, out: &mut Vec<Heard>) {
        let (start, end) = (f.at as f64 / HZ, (f.at + LONG) as f64 / HZ);
        // the same place, and on its beat
        let near = |r: &Run| {
            // (they don't always settle in order)
            let Some(since) = f.at.checked_sub(r.last) else {
                return false;
            };
            r.place.abs_diff(f.place) <= 2
                && since < 12 * CYCLE
                && [CYCLE, CYCLE_LONG]
                    .iter()
                    .any(|c| since > OFF && (since + BEAT) % c <= 2 * BEAT)
        };
        // (one with a name before one that something else began)
        let i = (0..self.runs.len())
            .filter(|&i| near(&self.runs[i]))
            .max_by_key(|&i| (self.runs[i].told, self.runs[i].calls));
        let (kind, bits, differ, name) = match f.what {
            What::Robust(Robust::Call, s) => (Kind::Robust, None, 0, Some((s, false))),
            What::Robust(Robust::Free, s) => (Kind::Free, None, 0, Some((s, false))),
            What::Call(b, d) => (Kind::Call, Some(*b), d, None),
        };
        // as it is alone, and with the ones before
        let alone = name.or_else(|| read(&bits?));
        if let Some(i) = i {
            let r = &mut self.runs[i];
            let mut sum = r.sum;
            for (s, b) in sum.iter_mut().zip(bits.iter().flatten()) {
                *s += b;
            }
            let added = if bits.is_some() {
                read(&sum)
            } else {
                alone.clone()
            };
            let name = |r: &Run| r.heard.to.clone().or(r.heard.from.clone());
            // (a clean one of another station, or a new call after a link)
            let other = r.heard.kind != kind
                || kind == Kind::Call && r.heard.from.is_some()
                || r.told
                    && differ == 0
                    && match (&alone, name(r)) {
                        (Some((a, _)), Some(b)) => twice(a) != twice(&b),
                        _ => false,
                    };
            if !other {
                (r.sum, r.last) = (sum, f.at);
                r.calls += 1;
                r.cycles = 0;
                r.slots.clear();
                r.heard.end = end;
                r.heard.snr = r.heard.snr.max(f.snr);
                if !r.told
                    && r.heard.snr > FAINT
                    && let Some((s, long)) = added
                    && (differ == 0 && alone.is_some_and(|a| a.0 == s && sure(&s)) || r.calls >= 3)
                {
                    r.tell(s, long, out);
                }
                return;
            }
            self.runs.remove(i);
        }
        let mut r = Run {
            heard: Heard {
                start,
                end,
                freq: self.low + (f.place as f64 + APART as f64 / 2.0) * STEP,
                snr: f.snr,
                kind,
                to: None,
                from: None,
            },
            place: f.place,
            last: f.at,
            cycle: CYCLE,
            sum: bits.unwrap_or([0.0; 64]),
            calls: 1,
            told: false,
            cycles: 0,
            slots: VecDeque::new(),
        };
        if differ == 0
            && let Some((s, long)) = alone
            && (kind != Kind::Call || sure(&s) && f.snr > FAINT)
        {
            r.tell(s, long, out);
        }
        if self.runs.len() == RUNS {
            // (other regular signals start many that never get a name)
            let i = self.runs.iter().position(|r| !r.told).unwrap_or(0);
            self.runs.remove(i);
        }
        self.runs.push(r);
    }

    /// Looks for the caller's packet after calls.
    fn follow(&mut self, out: &mut Vec<Heard>) {
        let mut runs = std::mem::take(&mut self.runs);
        for r in &mut runs {
            let at = r.last + (r.cycles + 1) * r.cycle;
            if self.looks < at + OFF + LONG {
                continue;
            }
            r.cycles += 1;
            if !r.told || r.heard.from.is_some() || r.cycles > CYCLES {
                continue;
            }
            r.slots.push_front(self.slot(at, r.place));
            r.slots.truncate(ADDED);
            if let Some(call) = caller(&r.slots).filter(|c| Some(c) != r.heard.to.as_ref()) {
                r.heard.from = Some(call);
                r.heard.end = (at + LONG) as f64 / HZ;
                r.slots.clear();
                out.push(r.heard.clone());
            }
        }
        let now = self.looks;
        runs.retain(|r| now < r.last + (CYCLES + 1) * CYCLE_LONG);
        self.runs = runs;
    }

    /// The bits of what starts around `at`: 96 at 100 Bd and 192 at 200 Bd,
    /// for each start and three places.
    fn slot(&self, at: u64, place: usize) -> Vec<f32> {
        let n = self.places();
        let mut v = Vec::with_capacity((2 * OFF as usize + 1) * 3 * 288);
        for at in at - OFF..=at + OFF {
            for p in [place, place.saturating_sub(1), (place + 1).min(n - 1)] {
                v.extend((0..96).map(|i| self.slow[Self::slow_at(at, i) * n + p]));
                v.extend((0..192).map(|i| self.fast[Self::fast_at(at, i) * n + p]));
            }
        }
        v
    }
}

/// What a call says twice of an address: its first six letters.
fn twice(s: &str) -> &str {
    &s[..s.len().min(6)]
}

/// Whether it says all of it twice. (What fills an address up is one bit
/// away from an "O".)
fn sure(s: &str) -> bool {
    s.len() <= 6
}

/// The address in a call's bits.
fn read(b: &[f32; 64]) -> Option<(String, bool)> {
    text::called(&std::array::from_fn(|k| {
        byte(&b[8 * k..8 * k + 8], 0.0, 1.0)
    }))
}

fn byte(b: &[f32], mid: f32, sign: f32) -> u8 {
    (0..8).fold(0, |v, i| v | u8::from((b[i] - mid) * sign > 0.0) << i)
}

/// The address in a packet with at most two of its least certain bits wrong:
/// the checksum and the address's form say when they are right.
fn nearly(bytes: &[u8], bits: &[f32], mid: f32) -> Option<String> {
    let mut weak: Vec<usize> = (8..bits.len()).collect();
    weak.sort_by(|&a, &b| (bits[a] - mid).abs().total_cmp(&(bits[b] - mid).abs()));
    weak.truncate(8);
    let turned = |at: &[usize]| {
        let mut b = bytes.to_vec();
        for i in at {
            b[i / 8] ^= 1 << (i % 8);
        }
        text::caller(&b)
    };
    let one = weak.iter().map(|&i| vec![i]);
    let two = (0..weak.len()).flat_map(|i| (0..i).map(move |j| (i, j)));
    let two = two.map(|(i, j)| vec![weak[i], weak[j]]);
    std::iter::once(vec![])
        .chain(one)
        .chain(two)
        .find_map(|at| turned(&at))
}

/// The middle between the two tones' levels.
fn middle(b: &[f32]) -> f32 {
    let mean = |up: bool| {
        let of = b.iter().filter(|b| (**b > 0.0) == up);
        of.clone().sum::<f32>() / of.count().max(1) as f32
    };
    (mean(true) + mean(false)) / 2.0
}

/// The caller's address, in the last packet or in the last few added up: each
/// is upside down against the one before.
fn caller(slots: &VecDeque<Vec<f32>>) -> Option<String> {
    let mut sum = vec![0.0f32; slots.front()?.len()];
    let mut turn = 1.0;
    for s in slots {
        for (a, b) in sum.iter_mut().zip(s) {
            *a += turn * b;
        }
        turn = -turn;
        for v in sum.as_chunks::<288>().0 {
            for b in [&v[..96], &v[96..]] {
                // (a fade takes one tone: also around the middle of the two)
                for mid in [0.0, middle(b)] {
                    for sign in [1.0, -1.0] {
                        let at = |b: &[f32]| byte(b, mid, sign);
                        if at(b) != text::HEAD {
                            continue;
                        }
                        let bytes: Vec<u8> = b.as_chunks::<8>().0.iter().map(|b| at(b)).collect();
                        if let Some(c) = nearly(&bytes, b, mid) {
                            return Some(c);
                        }
                    }
                }
            }
        }
    }
    None
}

impl Run {
    fn tell(&mut self, name: String, long: bool, out: &mut Vec<Heard>) {
        if long {
            self.cycle = CYCLE_LONG;
        }
        if self.heard.kind == Kind::Free {
            self.heard.from = Some(name);
        } else {
            self.heard.to = Some(name);
        }
        self.told = true;
        out.push(self.heard.clone());
    }
}
