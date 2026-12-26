// SPDX-License-Identifier: GPL-3.0-or-later AND BSD-2-Clause
//! The text a RADE V2 signal carries beside the speech, in practice the
//! sender's call sign: one soft bit with each modem frame (25 a second),
//! repeated for as long as the over lasts.
//!
//! The format (blocks, code, interleaver, CRC) and the summing of the
//! repeats are those of freedv-backend's `rade_text.cpp`, `ldpc_code.h` and
//! `HRA_56_56.h` (Mooneer Salem, BSD 2-Clause; NOTICE-rade.md). Different
//! here: every block must decode twice, from bits received at different
//! times (in this over or an earlier one), before its text is given: the
//! CRC is of 8 bits only, and noise passes it some 6 times an hour. So the
//! first bits aren't searched for a rotated block.

/// Bits of a block as sent, and of those the block's own.
const N: usize = 112;
const K: usize = 56;
/// Characters in a block, and the most blocks of a text.
const CHARS: usize = 8;
const BLOCKS: usize = 4;
/// The bit sent in place `i` is bit `37 i` of the block's code word.
const INTERLEAVE: usize = 37;
/// A repeat's weight in the sum against the one after it.
const DECAY: f32 = 0.7;
/// Blocks remembered.
const SEEN: usize = 64;
const ITERATIONS: usize = 10;
/// What a check says counts so much (min-sum says too much).
const DAMP: f32 = 0.8;
const ALPHABET: &[u8; 38] = b"\x000123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";

/// The LDPC(112, 56) code's checks: three of the block's bits each, and
/// the parity bits of this check and the one before it.
const CHECKS: [[usize; 3]; N - K] = [
    [3, 13, 40],
    [32, 45, 54],
    [21, 38, 46],
    [1, 26, 43],
    [6, 42, 55],
    [11, 21, 45],
    [14, 18, 19],
    [40, 44, 54],
    [5, 15, 20],
    [1, 22, 39],
    [7, 30, 36],
    [3, 51, 52],
    [0, 2, 12],
    [6, 7, 31],
    [19, 50, 51],
    [9, 12, 21],
    [1, 30, 31],
    [0, 10, 23],
    [27, 30, 43],
    [6, 35, 41],
    [2, 10, 48],
    [24, 27, 37],
    [17, 29, 47],
    [18, 20, 23],
    [16, 37, 55],
    [14, 25, 47],
    [7, 41, 49],
    [12, 28, 38],
    [8, 22, 25],
    [11, 32, 49],
    [38, 44, 53],
    [5, 18, 25],
    [16, 27, 36],
    [31, 39, 55],
    [2, 9, 13],
    [5, 22, 26],
    [9, 40, 45],
    [17, 24, 43],
    [3, 28, 44],
    [33, 35, 42],
    [0, 28, 52],
    [13, 48, 51],
    [8, 37, 39],
    [4, 10, 20],
    [14, 29, 50],
    [11, 41, 46],
    [4, 15, 29],
    [34, 36, 49],
    [4, 48, 50],
    [16, 34, 42],
    [15, 17, 26],
    [35, 46, 53],
    [19, 23, 52],
    [8, 24, 47],
    [33, 53, 54],
    [32, 33, 34],
];

/// The bits a check goes over.
fn bits(check: usize) -> impl Iterator<Item = usize> {
    let before = check.checked_sub(1).map(|c| K + c);
    CHECKS[check].into_iter().chain(before).chain([K + check])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Block {
    index: usize,
    last: bool,
    chars: [u8; CHARS],
}

impl Block {
    fn crc(&self) -> u8 {
        let head = self.index as u8 | (self.last as u8) << 2;
        std::iter::once(head).chain(self.chars).fold(0, |crc, b| {
            (0..8).fold(crc ^ b, |c, _| {
                (c << 1) ^ if c & 0x80 != 0 { 0x1d } else { 0 }
            })
        })
    }

    /// CRC (8 bits), last (1), index (2), characters (42, in base 38),
    /// 3 unused; each with its lowest bit first.
    fn unpack(v: u64) -> Option<Self> {
        let mut acc = v >> 11 & ((1 << 42) - 1);
        let mut chars = [0; CHARS];
        for c in chars.iter_mut().rev() {
            *c = (acc % 38) as u8;
            acc /= 38;
        }
        let b = Self {
            index: (v >> 9 & 3) as usize,
            last: v >> 8 & 1 != 0,
            chars,
        };
        (b.crc() == v as u8).then_some(b)
    }
}

/// Decodes a block from soft bits in the order received (positive: 0).
fn decode(window: &[f32; N]) -> Option<Block> {
    let channel: [f32; N] = std::array::from_fn(|i| window[INTERLEAVE * i % N]);
    // belief propagation (min-sum, for which only the bits' ratios count):
    // `to` a check from its bits, `from` it to them
    let mut from = [[0f32; 5]; N - K];
    let mut sum = channel;
    for _ in 0..ITERATIONS {
        let mut next = channel;
        for (c, from) in from.iter_mut().enumerate() {
            let mut to = [0f32; 5];
            let (mut least, mut second, mut negative) = (f32::MAX, f32::MAX, false);
            for ((b, to), f) in bits(c).zip(&mut to).zip(&*from) {
                *to = sum[b] - f;
                let v = to.abs();
                second = second.min(v.max(least));
                least = least.min(v);
                negative ^= *to < 0.0;
            }
            for ((b, to), f) in bits(c).zip(to).zip(from) {
                let v = DAMP * if to.abs() == least { second } else { least };
                *f = if negative ^ (to < 0.0) { -v } else { v };
                next[b] += *f;
            }
        }
        sum = next;
        if (0..N - K).all(|c| bits(c).filter(|&b| sum[b] < 0.0).count() % 2 == 0) {
            let v = (0..K).fold(0, |v, i| v | ((sum[i] < 0.0) as u64) << i);
            return Block::unpack(v);
        }
    }
    None
}

/// The soft bits summed over one length of the text: as each repeat puts
/// the same bit in the same place, the signal adds up faster than the
/// noise.
struct Sum {
    bits: Vec<f32>,
    /// Where the next bit goes.
    at: usize,
}

/// The receiver of the text.
pub struct Text {
    /// The last block's length of bits, and the sums for 1 to 4 blocks.
    recent: Sum,
    sums: [Sum; BLOCKS],
    count: u64,
    /// The blocks decoded, the latest last, each with the bits
    /// received when it first was in this over; and those of this text that did so twice.
    seen: Vec<(Block, Option<u64>)>,
    sure: [Option<Block>; BLOCKS],
}

impl Default for Text {
    fn default() -> Self {
        let sum = |n: usize| Sum {
            bits: vec![0.0; n * N],
            at: 0,
        };
        Self {
            recent: sum(1),
            sums: std::array::from_fn(|i| sum(i + 1)),
            count: 0,
            seen: Vec::new(),
            sure: [None; BLOCKS],
        }
    }
}

impl Sum {
    fn push(&mut self, bit: f32, decay: f32) {
        let b = &mut self.bits[self.at];
        *b = decay * *b + bit;
        self.at = (self.at + 1) % self.bits.len();
    }

    /// The last block's length, oldest bit first.
    fn window(&self) -> [f32; N] {
        let n = self.bits.len();
        std::array::from_fn(|i| self.bits[(self.at + n - N + i) % n])
    }
}

impl Text {
    /// A new over: its bits don't go on from the last one's, but who was
    /// heard then may be heard again.
    pub fn restart(&mut self) {
        let seen = self.seen.drain(..).map(|s| (s.0, None)).collect();
        *self = Self {
            seen,
            ..Self::default()
        };
    }

    /// The next soft bit; the text when this bit made it certain.
    pub fn push(&mut self, bit: f32) -> Option<String> {
        let bit = if bit.is_finite() { bit } else { 0.0 };
        self.recent.push(bit, 0.0);
        self.sums.iter_mut().for_each(|s| s.push(bit, DECAY));
        self.count += 1;
        if self.count < N as u64 {
            return None;
        }
        // sums with two repeats in them, at least
        let summed = self
            .sums
            .iter()
            .take_while(|s| self.count >= 2 * s.bits.len() as u64);
        let b = std::iter::once(&self.recent)
            .chain(summed)
            .find_map(|s| decode(&s.window()))?;
        let first = match self.seen.iter().position(|s| s.0 == b) {
            Some(i) => self.seen.remove(i).1,
            None => Some(self.count),
        };
        self.seen.push((b, first));
        if self.seen.len() > SEEN {
            self.seen.remove(0);
        }
        let again = first.is_none_or(|at| self.count >= at + N as u64);
        if !again || self.sure[b.index] == Some(b) {
            return None;
        }
        // another text: what is left of the last one isn't its
        if self.sure[b.index].is_some() {
            self.sure = [None; BLOCKS];
        }
        self.sure[b.index] = Some(b);
        self.text()
    }

    /// The text, when all of its blocks are there.
    fn text(&self) -> Option<String> {
        let mut s = String::new();
        for b in &self.sure {
            let b = (*b)?;
            let chars = b.chars.iter().take_while(|&&c| c != 0);
            s.extend(chars.map(|&c| ALPHABET[c as usize] as char));
            if b.last {
                return (!s.is_empty()).then_some(s);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bits as sent (1 or -1).
    fn send(text: &str) -> Vec<f32> {
        let codes: Vec<u8> = text
            .bytes()
            .map(|c| ALPHABET.iter().position(|&a| a == c).unwrap() as u8)
            .collect();
        let n = codes.len().div_ceil(CHARS).max(1);
        let mut out = Vec::new();
        for index in 0..n {
            let mut b = Block {
                index,
                last: index == n - 1,
                chars: [0; CHARS],
            };
            let part = &codes[index * CHARS..codes.len().min((index + 1) * CHARS)];
            b.chars[..part.len()].copy_from_slice(part);
            let packed = b.chars.iter().fold(0, |a, &c| a * 38 + c as u64);
            let v = b.crc() as u64 | (b.last as u64) << 8 | (index as u64) << 9 | packed << 11;
            assert_eq!(Block::unpack(v), Some(b));
            let mut word = [false; N];
            (0..K).for_each(|i| word[i] = v >> i & 1 != 0);
            for c in 0..N - K {
                word[K + c] = bits(c).filter(|&b| b != K + c && word[b]).count() % 2 != 0;
            }
            let mut sent = [0.0; N];
            (0..N).for_each(|i| sent[INTERLEAVE * i % N] = if word[i] { -1.0 } else { 1.0 });
            out.extend(sent);
        }
        out
    }

    struct Noise(u64);
    impl Noise {
        fn uniform(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 40) as f32 / (1u64 << 24) as f32
        }
        fn next(&mut self) -> f32 {
            (-2.0 * (1.0 - self.uniform()).ln()).sqrt()
                * (std::f32::consts::TAU * self.uniform()).cos()
        }
    }

    /// The bits until the first text, and it: joined `from` bits in.
    fn receive(sent: &[f32], from: usize, sigma: f32, bits: usize) -> Option<(usize, String)> {
        let (mut t, mut n) = (Text::default(), Noise(from as u64 * 7919 + 12345));
        (0..bits).find_map(|i| {
            let s = t.push(sent[(from + i) % sent.len()] + sigma * n.next());
            Some((i + 1, s?))
        })
    }

    #[test]
    fn on_the_air() {
        // K6AQ, the reference's example: its characters and CRC by hand
        let sent = send("K6AQ");
        let v = (0..K).fold(0u64, |v, i| {
            v | ((sent[INTERLEAVE * i % N] < 0.0) as u64) << i
        });
        let chars = [21, 7, 11, 27, 0, 0, 0, 0u64]
            .iter()
            .fold(0, |a, c| a * 38 + c);
        assert_eq!(v >> 11, chars);
        assert_eq!(v >> 8 & 7, 1);
    }

    #[test]
    fn texts_from_anywhere() {
        for text in [
            "N0CALL",
            "N0CALL/P",
            "VE3/N0CALL/MM",
            "VE3/N0CALL/QRP/PORTABLE/MM123456",
        ] {
            let sent = send(text);
            for from in (0..sent.len()).step_by(29) {
                let (at, got) = receive(&sent, from, 0.2, 3 * sent.len()).expect(text);
                assert_eq!(got, text);
                // each block's second time
                assert!(at <= 2 * sent.len() + N, "{text} from {from}: {at}");
            }
        }
    }

    #[test]
    fn a_text_follows_another() {
        let mut t = Text::default();
        let mut got = Vec::new();
        for text in ["VE3/N0CALL", "N0CALL", "VE3/N0CALL/MM"] {
            let sent = send(text);
            (0..12 * N).for_each(|i| got.extend(t.push(sent[i % sent.len()])));
        }
        assert_eq!(got, ["VE3/N0CALL", "N0CALL", "VE3/N0CALL/MM"]);
        assert!(got.len() == 3 && (0..5000).all(|_| t.push(0.0).is_none()));
    }

    #[test]
    fn a_short_over_of_one_heard_before() {
        let (sent, mut t) = (send("N0CALL"), Text::default());
        // a code word and a half: once isn't enough
        let over = |t: &mut Text, from: usize| {
            (0..168).find_map(|i| t.push(sent[(from + i) % N]).map(|s| (i, s)))
        };
        assert_eq!(over(&mut t, 0), None);
        t.restart();
        assert_eq!(over(&mut t, 80), Some((N + N - 80 - 1, "N0CALL".into())));
    }

    #[test]
    fn repeats_help() {
        // at 1 sigma a block alone hardly ever decodes
        let sent = send("N0CALL");
        let got = (0..20)
            .filter(|&i| receive(&sent, i * 5, 1.0, 1500).is_some_and(|(_, s)| s == "N0CALL"));
        assert!(got.count() >= 18);
    }

    #[test]
    fn nothing_from_noise() {
        // 1.1 hours of it
        let (mut t, mut n) = (Text::default(), Noise(42));
        for _ in 0..100_000 {
            assert_eq!(t.push(n.next()), None);
        }
    }

    /// `cargo test --release -p web888-rade measure -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn measure() {
        let line = |text: &str, sigma: f32| {
            let sent = send(text);
            let r = (0..100).map(|i| receive(&sent, i * 7, sigma, 1500));
            let (mut ok, wrong): (Vec<_>, Vec<_>) = r.flatten().partition(|r| r.1 == text);
            ok.sort();
            let median = ok.get(50).map(|r| r.0 as f32 / 25.0);
            println!(
                "{text} sigma {sigma}: {} of 100 in 60 s, median {median:?} s, wrong {}",
                ok.len(),
                wrong.len()
            );
        };
        let noise = |seed: u64| {
            let (mut t, mut n) = (Text::default(), Noise(seed));
            let (mut once, mut texts) = (0, 0);
            for _ in 0..2 * 90_000 {
                let was = t.seen.last().copied();
                texts += t.push(n.next()).is_some() as u32;
                once += (t.seen.last().copied() != was) as u32;
            }
            println!("noise, 2 h: {once} blocks, {texts} texts");
        };
        std::thread::scope(|s| {
            for text in ["N0CALL", "VE3/N0CALL"] {
                for sigma in [0.7, 1.0, 1.2, 1.4, 1.7] {
                    s.spawn(move || line(text, sigma));
                }
            }
            (1..=10).for_each(|i| drop(s.spawn(move || noise(i * 7_654_321))));
        });
    }
}
