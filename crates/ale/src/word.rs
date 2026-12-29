// SPDX-License-Identifier: GPL-3.0-or-later
//! The ALE word: a 3-bit preamble and three 7-bit characters. Its two
//! halves are Golay (24,12) coded (the second's check bits inverted),
//! interleaved bit by bit, a 0 added, and the 49 bits sent three times, as
//! 49 symbols of 3 bits (A.5.2.2, A.5.2.3).

use std::sync::OnceLock;

/// Bits of a word as sent once.
pub const BITS: usize = 49;

/// The check bits for each of the 12 data bits, the first one's first
/// (figure A-6).
const P: [u16; 12] = [
    0b101011100011,
    0b111110010010,
    0b110100101011,
    0b110001110110,
    0b110011011001,
    0b011001101101,
    0b001100110111,
    0b101101111000,
    0b010110111100,
    0b001011011110,
    0b101110001101,
    0b010111000111,
];

/// The code word of 12 data bits (they come first).
pub fn golay(data: u16) -> u32 {
    let mut c = 0;
    for (i, p) in P.iter().enumerate() {
        if data >> (11 - i) & 1 != 0 {
            c ^= p;
        }
    }
    (data as u32) << 12 | c as u32
}

fn codewords() -> &'static [u32; 4096] {
    static T: OnceLock<Box<[u32; 4096]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Box::new([0; 4096]);
        for (i, c) in t.iter_mut().enumerate() {
            *c = golay(i as u16);
        }
        t
    })
}

/// The most likely data of 24 soft bits (positive: 1), the first sent
/// first.
fn golay_soft(l: &[f32; 24]) -> u16 {
    // each byte's sum for every value, then all code words by three lookups
    let mut sums = [[0f32; 256]; 3];
    for (k, s) in sums.iter_mut().enumerate() {
        // (a value's sum: that of the value without its lowest 1, and the 1)
        for v in 1..256usize {
            s[v] = s[v & (v - 1)] + l[8 * k + 7 - v.trailing_zeros() as usize];
        }
    }
    let score = |c: u32| {
        sums[0][(c >> 16) as usize] + sums[1][(c >> 8 & 255) as usize] + sums[2][(c & 255) as usize]
    };
    let mut best = (f32::MIN, 0);
    for (d, &c) in codewords().iter().enumerate() {
        let s = score(c);
        if s > best.0 {
            best = (s, d as u16);
        }
    }
    best.1
}

/// What a word is (table A-VIII).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preamble {
    Data,
    Thru,
    To,
    Twas,
    From,
    Tis,
    Cmd,
    Rep,
}

impl Preamble {
    const ALL: [Preamble; 8] = [
        Preamble::Data,
        Preamble::Thru,
        Preamble::To,
        Preamble::Twas,
        Preamble::From,
        Preamble::Tis,
        Preamble::Cmd,
        Preamble::Rep,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Preamble::Data => "DATA",
            Preamble::Thru => "THRU",
            Preamble::To => "TO",
            Preamble::Twas => "TWAS",
            Preamble::From => "FROM",
            Preamble::Tis => "TIS",
            Preamble::Cmd => "CMD",
            Preamble::Rep => "REP",
        }
    }
}

/// The 24 bits, the first (W1) at bit 23.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Word(pub u32);

impl Word {
    pub fn new(p: Preamble, chars: &str) -> Word {
        let k = Preamble::ALL.iter().position(|q| *q == p).unwrap() as u32;
        let mut c = chars.bytes().chain(std::iter::repeat(b'@'));
        let mut v = k;
        for _ in 0..3 {
            v = v << 7 | (c.next().unwrap() & 127) as u32;
        }
        Word(v)
    }

    pub fn preamble(self) -> Preamble {
        Preamble::ALL[(self.0 >> 21 & 7) as usize]
    }

    pub fn chars(self) -> [u8; 3] {
        [14, 7, 0].map(|s| (self.0 >> s & 127) as u8)
    }

    /// All three characters may stand in an address (A-Z, 0-9, `@`, `?`).
    pub fn address(self) -> bool {
        self.chars()
            .iter()
            .all(|c| matches!(c, b'A'..=b'Z' | b'0'..=b'9' | b'@' | b'?'))
    }

    /// All three are of the 64 characters messages use.
    pub fn text(self) -> bool {
        self.chars().iter().all(|c| (0x20..0x60).contains(c))
    }

    /// The first character is one of the commands' that isn't text (table
    /// A-XVI).
    pub fn command(self) -> bool {
        matches!(
            self.chars()[0],
            b'`' | b'a'..=b'd' | b'f' | b'm' | b'n' | b'p' | b'r' | b't' | b'v' | b'x'..=b'|' | b'~'
        )
    }

    /// The 49 bits sent, the first at bit 48.
    pub fn encode(self) -> u64 {
        let a = golay((self.0 >> 12) as u16);
        let b = golay((self.0 & 0xfff) as u16) ^ 0xfff;
        let mut out = 0;
        for i in (0..24).rev() {
            let bit = |w: u32| (w >> i & 1) as u64;
            out = out << 2 | bit(a) << 1 | bit(b);
        }
        out << 1
    }

    /// The most likely word of 49 soft bits (positive: 1).
    pub fn decode(l: &[f32; BITS]) -> Word {
        let a = std::array::from_fn(|i| l[2 * i]);
        let b = std::array::from_fn(|i| if i < 12 { l[2 * i + 1] } else { -l[2 * i + 1] });
        Word((golay_soft(&a) as u32) << 12 | golay_soft(&b) as u32)
    }

    /// The 49 symbols (tones, 0 the lowest) of the word sent three times.
    pub fn tones(self) -> [u8; 49] {
        let w = self.encode();
        let bit = |i: usize| (w >> (BITS - 1 - i % BITS) & 1) as u8;
        std::array::from_fn(|s| tone(bit(3 * s) << 2 | bit(3 * s + 1) << 1 | bit(3 * s + 2)))
    }
}

/// The three bits of each tone, the lowest first (A.5.1.2).
pub const GRAY: [u8; 8] = [0b000, 0b001, 0b011, 0b010, 0b110, 0b111, 0b101, 0b100];

fn tone(bits: u8) -> u8 {
    GRAY.iter().position(|g| *g == bits).unwrap() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The standard's worked example (figure A-8, whose sum is misprinted:
    /// its rows give this), the generator polynomial, and the code's weights.
    #[test]
    fn golay_code() {
        assert_eq!(golay(0b110100010101), 0b110100010101_010101100110);
        for (i, p) in P.iter().enumerate() {
            // x^11 times the data bit, modulo g(x), and a parity bit
            let mut v = 1u32 << (22 - i);
            for b in (11..23).rev() {
                if v >> b & 1 != 0 {
                    v ^= 0b1010_1110_0011 << (b - 11);
                }
            }
            assert_eq!(v << 1 | (v.count_ones() + 1) & 1, *p as u32);
        }
        let mut n = [0; 25];
        for c in codewords() {
            n[c.count_ones() as usize] += 1;
        }
        assert_eq!((n[0], n[8], n[12], n[16], n[24]), (1, 759, 2576, 759, 1));
    }

    #[test]
    fn words() {
        let w = Word::new(Preamble::To, "ABC");
        assert_eq!(w.0, 0b010_1000001_1000010_1000011);
        assert_eq!((w.preamble(), &w.chars()), (Preamble::To, b"ABC"));
        assert_eq!(Word::new(Preamble::Data, "MI").chars(), *b"MI@");
        assert!(w.address() && w.text());
        assert!(!Word::new(Preamble::Cmd, "a@@").text());
        // three bits wrong in each half
        let mut l: [f32; BITS] = std::array::from_fn(|i| {
            if w.encode() >> (48 - i) & 1 != 0 {
                1.0
            } else {
                -1.0
            }
        });
        for i in [0, 9, 14, 21, 30, 47] {
            l[i] *= -0.9;
        }
        assert_eq!(Word::decode(&l), w);
        assert_eq!(w.encode() & 1, 0);
        // the second time starts in the middle of a symbol
        let t = w.tones();
        let bits: Vec<u8> = t
            .iter()
            .flat_map(|&t| (0..3).rev().map(move |i| GRAY[t as usize] >> i & 1))
            .collect();
        assert_eq!(bits[..49], bits[49..98]);
        assert_eq!(bits[..49], bits[98..]);
    }
}
