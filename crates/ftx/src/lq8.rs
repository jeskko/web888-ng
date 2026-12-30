// SPDX-License-Identifier: GPL-3.0-or-later
//! LQ8 (Luis Quesada HB9IPH, 2026): FT8's waveform, timing, CRC and code
//! with other Costas arrays and messages of its own. The message format
//! is after lq_lib's (<https://github.com/lquesada/lq_lib>, MIT,
//! Copyright (c) 2026 Luis Quesada), whose test vectors the tests use.
//!
//! The 77 bits begin with a prefix code for the message's type:
//!
//! | prefix       | type | then |
//! |---|---|---|
//! | `0000000000` | 1  | `CQ [mod] CALL[/P] [GRID]`: call 28, /P 1, modifier 20, grid 15 |
//! | `0000000001` | 2  | `CQ CALL9[/P] [GRID]`: call 48, /P 1, grid 15 |
//! | `00000001`   | 3  | `CQ [mod] CALL9[/P]`: call 48, /P 1, modifier 20 |
//! | `0000001`    | 4  | `CQ CALL13[/P]`: call 69, /P 1 |
//! | `1`          | 5  | `CALL CALL [GRID] SNR`: calls 28, grid 15, SNR 5 |
//! | `0100`       | 6  | `<CALL> CALL[/P] [GRID] SNR`: hash 24, call 28, /P 1, grid 15, SNR 5 |
//! | `001`        | 7  | `<CALL> CALL9[/P] SNR`: hash 20, call 48, /P 1, SNR 5 |
//! | `0000000010` | 8  | `CALL[/P] CALL[/P] RSNR`: (call 28, /P 1) twice, SNR 5 |
//! | `0000000011` | 9  | `CALL[/P] CALL[/P] 73`: (call 28, /P 1) twice |
//! | `0001`       | 10 | `<CALL> CALL9[/P] 73`: hash 24, call 48, /P 1 |
//! | `011`        | 11 | `<CALL> RSNR <CALL> RSNR <CALL>`: sender's hash 16, (hash 24, SNR 5) twice |
//! | `00000111`   | 12 | `<CALL> <CALL> <CALL> 73`: sender's hash 16, hash 24 twice |
//! | `0101`       | 13 | free text: 73 bits of a variable-length code |
//!
//! The sender is the last call. A hash whose call hasn't been heard is
//! shown in hexadecimal, as the library does: `<01a4f2>`.

use crate::msg::{Message, hash22};
use std::collections::HashMap;

/// The Costas array, at symbols 0, 36 and 72.
pub const COSTAS: [u8; 7] = [2, 5, 6, 1, 3, 0, 4];

/// Callsigns heard in LQ8, by hash. As in `CallHashes`, the call heard
/// last is meant when several share a short hash.
#[derive(Default)]
pub struct Heard {
    by24: HashMap<u32, String>,
    by20: HashMap<u32, u32>,
    by16: HashMap<u32, u32>,
}

impl Heard {
    const MAX: usize = 20_000;

    pub fn save(&mut self, call: &str) {
        if self.by24.len() >= Self::MAX {
            *self = Self::default();
        }
        let h = hash24(call);
        self.by24.insert(h, call.to_string());
        self.by20.insert(h >> 4, h);
        // (FT8's hash; of the first 11 characters of longer calls)
        if let Some(h16) = call.get(..call.len().min(11)).and_then(hash22) {
            self.by16.insert(h16 >> 6, h);
        }
    }

    /// The call of a hash of `bits` bits, in angle brackets.
    fn bracket(&self, bits: u32, h: u32) -> String {
        let h24 = match bits {
            24 => Some(&h),
            20 => self.by20.get(&h),
            _ => self.by16.get(&h),
        };
        match h24.and_then(|h| self.by24.get(h)) {
            Some(c) => format!("<{c}>"),
            None if h == 0 => "<...>".into(),
            None => format!("<{h:0w$x}>", w = bits as usize / 4),
        }
    }
}

/// CRC-24 (OpenPGP's polynomial, from 0) of a callsign.
fn hash24(call: &str) -> u32 {
    call.bytes().fold(0, |crc, b| {
        (0..8).fold(crc ^ (b as u32) << 16, |c, _| {
            let c = c << 1;
            if c & 0x100_0000 != 0 {
                (c ^ 0x86_4cfb) & 0xff_ffff
            } else {
                c
            }
        })
    })
}

/// Reads the message's bits, the first first.
struct Bits {
    m: u128,
    left: u32,
}

impl Bits {
    fn take(&mut self, n: u32) -> u128 {
        self.left -= n;
        self.m >> self.left & ((1 << n) - 1)
    }

    fn u32(&mut self, n: u32) -> u32 {
        self.take(n) as u32
    }

    /// The type, 1-13; `None` for the reserved ones.
    fn kind(&mut self) -> Option<u8> {
        // (length, value, type): no prefix begins another
        const PREFIXES: [(u32, u32, u8); 13] = [
            (1, 1, 5),
            (3, 0b001, 7),
            (3, 0b011, 11),
            (4, 0b0100, 6),
            (4, 0b0101, 13),
            (4, 0b0001, 10),
            (7, 0b0000001, 4),
            (8, 0b00000111, 12),
            (8, 0b00000001, 3),
            (10, 0, 1),
            (10, 1, 2),
            (10, 2, 8),
            (10, 3, 9),
        ];
        let head = (self.m >> 67) as u32;
        let &(n, _, kind) = PREFIXES.iter().find(|p| head >> (10 - p.0) == p.1)?;
        self.left -= n;
        Some(kind)
    }

    /// A standard call: up to two characters, a digit, one to three
    /// letters.
    fn call28(&mut self) -> Option<String> {
        const CHARS: &[u8; 37] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let mut n = self.u32(28);
        let word = match n {
            262_177_560 => Some("DE"),
            262_177_561 => Some("QRZ"),
            262_177_562 => Some("CQ"),
            262_177_563.. => return None,
            _ => None,
        };
        if let Some(w) = word {
            return Some(w.into());
        }
        let mut c = [b' '; 6];
        for k in (3..6).rev() {
            let v = (n % 27) as usize;
            n /= 27;
            c[k] = if v == 0 { b' ' } else { CHARS[10 + v] };
        }
        c[2] = b'0' + (n % 10) as u8;
        n /= 10;
        c[1] = CHARS[1 + (n % 36) as usize];
        c[0] = CHARS[(n / 36) as usize];
        let s = std::str::from_utf8(&c).ok()?.trim();
        // (a letter after the digit, and no gap in the letters)
        (c[3] != b' ' && !s.contains(' ')).then(|| s.into())
    }

    /// A standard call with a bit for `/P`.
    fn call28p(&mut self) -> Option<String> {
        let c = self.call28()?;
        self.portable(c)
    }

    /// Any call of up to 9 (48 bits) or 13 characters (69 bits), with a
    /// bit for `/P`.
    fn any_call(&mut self, chars: usize) -> Option<String> {
        const CHARS: &[u8; 38] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ/0123456789";
        let mut n = self.take(if chars == 9 { 48 } else { 69 });
        let mut c = vec![b' '; chars];
        for x in c.iter_mut().rev() {
            *x = CHARS[(n % 38) as usize];
            n /= 38;
        }
        let s = String::from_utf8(c).ok()?;
        let s = s.trim_end();
        if n != 0 || s.is_empty() || s.contains(' ') {
            return None;
        }
        self.portable(s.into())
    }

    fn portable(&mut self, call: String) -> Option<String> {
        Some(if self.take(1) == 1 && !call.ends_with("/P") {
            call + "/P"
        } else {
            call
        })
    }

    /// Four-character locator, or none.
    fn grid(&mut self) -> Option<Option<String>> {
        let n = self.u32(15);
        if n > 32_400 {
            return None;
        }
        let c = |base: u8, v: u32| (base + v as u8) as char;
        Some((n < 32_400).then(|| {
            [
                c(b'A', n / 1800),
                c(b'A', n / 100 % 18),
                c(b'0', n / 10 % 10),
                c(b'0', n % 10),
            ]
            .iter()
            .collect()
        }))
    }

    /// What a CQ is for: three digits or up to four characters.
    fn modifier(&mut self) -> Option<Option<String>> {
        const CHARS: &[u8; 32] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ01234";
        let n = self.u32(20);
        match n {
            0 => Some(None),
            1..=1000 => Some(Some(format!("{:03}", n - 1))),
            _ => {
                let n = n - 1000;
                let s: String = [15, 10, 5, 0]
                    .iter()
                    .map(|k| CHARS[(n >> k & 31) as usize] as char)
                    .collect();
                let s = s.trim_end();
                (!s.is_empty() && !s.contains(' ')).then(|| Some(s.into()))
            }
        }
    }

    /// Signal report, dB.
    fn snr(&mut self) -> String {
        format!("{:+03}", self.u32(5) as i32 - 26)
    }

    /// The rest as text.
    fn text(&mut self) -> String {
        // Runs of codes of one length: (bits, first code, characters).
        const CODES: [(u32, u32, &str); 28] = [
            (3, 0x1, " E"),
            (4, 0x6, "TAONISRH"),
            (5, 0x1c, "DLC"),
            (6, 0x3e, "UM"),
            (6, 0x4, "FWPG"),
            (6, 0x2, "YB"),
            (7, 0x2, "V"),
            (8, 0x6, "K\u{1}"),
            (9, 0x4, "X"),
            (10, 0xa, "J1Q!?Z"),
            (11, 0x8, ",.028345"),
            (11, 0x4, "96"),
            (12, 0xc, "7\"-'"),
            (12, 0x4, "_;:"),
            (13, 0xe, "=("),
            (13, 0x4, ")#*"),
            (14, 0xe, "[]"),
            (14, 0x4, "|"),
            (15, 0xa, "/"),
            (16, 0x16, "$+\n%&<"),
            (17, 0x38, ">@\\^`{}~"),
            (17, 0x10, "¡¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍ"),
            (17, 0x8, "ÎÏÐÑÒÓÔÕ"),
            (17, 0x4, "ÖØÙÚ"),
            (17, 0x2, "ÛÜ"),
            (17, 0x1, "Ý"),
            (18, 0x1, "Þ"),
            (18, 0x0, "\u{4}"),
        ];
        let mut s = String::new();
        let (mut code, mut n) = (0, 0);
        while self.left > 0 {
            code = code << 1 | self.u32(1);
            n += 1;
            let c = CODES.iter().find_map(|&(len, first, chars)| {
                (len == n && code >= first)
                    .then(|| chars.chars().nth((code - first) as usize))
                    .flatten()
            });
            match c {
                // (end of message, padding)
                Some('\u{1}' | '\u{4}') => break,
                Some(c) => {
                    s.push(if c == '\n' { ' ' } else { c });
                    (code, n) = (0, 0);
                }
                None => {}
            }
        }
        s.trim().into()
    }
}

/// The message of the 77 bits; `None` if it isn't a valid one. `i3` is
/// the type.
pub fn message(m: u128, heard: &Heard) -> Option<Message> {
    let mut b = Bits { m, left: 77 };
    let kind = b.kind()?;
    // the calls sent in full, the sender's last
    let mut calls: Vec<String> = vec![];
    let mut grid = None;
    let words = |w: &[Option<&str>]| w.iter().flatten().copied().collect::<Vec<_>>().join(" ");
    let mut from = |c: String| {
        calls.push(c.clone());
        c
    };
    let text = match kind {
        1 => {
            let c = from(b.call28p()?);
            let what = b.modifier()?;
            grid = b.grid()?;
            words(&[Some("CQ"), what.as_deref(), Some(&c), grid.as_deref()])
        }
        2 => {
            let c = from(b.any_call(9)?);
            grid = b.grid()?;
            words(&[Some("CQ"), Some(&c), grid.as_deref()])
        }
        3 => {
            let c = from(b.any_call(9)?);
            let what = b.modifier()?;
            words(&[Some("CQ"), what.as_deref(), Some(&c)])
        }
        4 => format!("CQ {}", from(b.any_call(13)?)),
        5 => {
            let to = from(b.call28()?);
            let c = from(b.call28()?);
            grid = b.grid()?;
            words(&[Some(&to), Some(&c), grid.as_deref(), Some(&b.snr())])
        }
        6 => {
            let to = heard.bracket(24, b.u32(24));
            let c = from(b.call28p()?);
            grid = b.grid()?;
            words(&[Some(&to), Some(&c), grid.as_deref(), Some(&b.snr())])
        }
        7 => {
            let to = heard.bracket(20, b.u32(20));
            let c = from(b.any_call(9)?);
            format!("{to} {c} {}", b.snr())
        }
        8 => {
            let to = from(b.call28p()?);
            let c = from(b.call28p()?);
            format!("{to} {c} R{}", b.snr())
        }
        9 => {
            let to = from(b.call28p()?);
            format!("{to} {} 73", from(b.call28p()?))
        }
        10 => {
            let to = heard.bracket(24, b.u32(24));
            format!("{to} {} 73", from(b.any_call(9)?))
        }
        11 => {
            let sender = heard.bracket(16, b.u32(16));
            let (h1, r1) = (b.u32(24), b.snr());
            let (h2, r2) = (b.u32(24), b.snr());
            let mut s = format!("{} R{r1} ", heard.bracket(24, h1));
            if h2 != 0 && (h2, &r2) != (h1, &r1) {
                s += &format!("{} R{r2} ", heard.bracket(24, h2));
            }
            s + &sender
        }
        12 => {
            let sender = heard.bracket(16, b.u32(16));
            let (h1, h2) = (b.u32(24), b.u32(24));
            let mut s = format!("{} ", heard.bracket(24, h1));
            if h2 != 0 && h2 != h1 {
                s += &format!("{} ", heard.bracket(24, h2));
            }
            s + &sender + " 73"
        }
        _ => {
            let s = b.text();
            if s.is_empty() {
                return None;
            }
            s
        }
    };
    let word = |c: &String| matches!(c.as_str(), "DE" | "QRZ" | "CQ");
    let sender = calls.last().filter(|c| !word(c)).cloned();
    calls.retain(|c| !word(c));
    Some(Message {
        text,
        sender,
        grid,
        calls,
        i3: kind,
        n3: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ft8::{Config, Decoder, uncertain};
    use crate::msg::{self, CallHashes};
    use crate::tones::{self, Shape};

    /// (bits, tones, text)
    fn vectors() -> Vec<(u128, Vec<u8>, &'static str)> {
        include_str!("../tests/lq8-vectors.txt")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let mut w = l.splitn(3, ' ');
                let bits = u128::from_str_radix(w.next().unwrap(), 16).unwrap();
                let tones = w.next().unwrap().bytes().map(|b| b - b'0').collect();
                (bits, tones, w.next().unwrap())
            })
            .collect()
    }

    fn known() -> Heard {
        let mut h = Heard::default();
        for c in ["HB9IPH", "YO1YO", "TU2TU"] {
            h.save(c);
        }
        h
    }

    #[test]
    fn published_vectors() {
        let v = vectors();
        assert!(v.len() > 40);
        // (in some the hashes are of calls nobody knows)
        let (heard, none) = (known(), Heard::default());
        let mut kinds = std::collections::BTreeSet::new();
        for (bits, tones, text) in v {
            let named = text.contains("<HB9IPH>") || text.contains("<YO1YO>");
            let heard = if named { &heard } else { &none };
            let m = message(bits, heard).unwrap_or_else(|| panic!("{text}: nothing"));
            assert_eq!(m.text, text);
            kinds.insert(m.i3);
            assert_eq!(tones::ft8_with(bits, &COSTAS)[..], tones, "{text}");
        }
        // (3 has no vector)
        let all: Vec<u8> = (1..=13).filter(|&k| k != 3).collect();
        assert_eq!(kinds.into_iter().collect::<Vec<_>>(), all);
    }

    #[test]
    fn senders_and_grids() {
        let of = |text: &str| {
            let v = vectors();
            let (bits, ..) = v.iter().find(|v| v.2 == text).unwrap();
            let m = message(*bits, &Heard::default()).unwrap();
            (m.sender, m.grid)
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(of("CQ DX HB9IPH JN47"), (some("HB9IPH"), some("JN47")));
        assert_eq!(of("YO1YO HB9IPH JN47 -03"), (some("HB9IPH"), some("JN47")));
        assert_eq!(of("<01a4f> EA6/HB9IP/P -03"), (some("EA6/HB9IP/P"), None));
        assert_eq!(of("73 DE HB9I"), (None, None));
    }

    /// A sender is a call, or one of the hashed ones in brackets (which
    /// aren't reported), never a report or a word.
    #[test]
    fn senders_are_calls() {
        for (bits, _, text) in vectors() {
            let Some(s) = message(bits, &Heard::default()).unwrap().sender else {
                continue;
            };
            let hashed = s.starts_with('<') && s.ends_with('>');
            // (special event calls such as GB100BBC aren't of the usual form)
            let call = s.len() >= 3
                && s.starts_with(|c: char| c.is_ascii_alphanumeric())
                && s.contains(|c: char| c.is_ascii_digit())
                && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '/');
            assert!(hashed || call, "{s}: {text}");
        }
    }

    /// Type 3: the other CQ of a call that isn't standard.
    #[test]
    fn directed_cq_of_any_call() {
        let call = b"W100AW   ".iter().fold(0u128, |n, c| {
            let i = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ/0123456789"
                .iter()
                .position(|x| x == c);
            n * 38 + i.unwrap() as u128
        });
        let dx = 1000 + (4 << 15 | 24 << 10); // D, X
        let bits = 1 << 69 | call << 21 | 1 << 20 | dx;
        let m = message(bits, &Heard::default()).unwrap();
        assert_eq!(m.text, "CQ DX W100AW/P");
        assert_eq!((m.sender.as_deref(), m.i3), (Some("W100AW/P"), 3));
    }

    #[test]
    fn reserved_and_impossible() {
        let h = Heard::default();
        for head in [0b00001u128 << 72, 0b0000010 << 70, 0b00000110 << 69] {
            assert!(message(head | 12345, &h).is_none());
        }
        // a call above the last one, a grid above the last one
        assert!(message(1 << 76 | ((1 << 28) - 1) << 48, &h).is_none());
        let (bits, ..) = vectors()[0];
        assert!(message(bits | 0x7fff << 3, &h).is_none());
    }

    const SLOT: usize = 180_000;

    /// A slot with one transmission of tones, in noise.
    fn slot(t: &[u8], snr: f32, seed: u64) -> Vec<f32> {
        let amp = (2.0 * 10f32.powf(snr / 10.0) * 2500.0 / 6000.0).sqrt();
        let start = 6000 - 1920 * Shape::Ft8.guard();
        let w = tones::synth(t, 6.25, Shape::Ft8, 1200.0, 12_000.0, start, SLOT, amp);
        let mut s = seed | 1;
        let mut uniform = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) as f32 / (1u64 << 53) as f32
        };
        // (near enough normal, of power 1)
        w.into_iter()
            .map(|v| v + (0..12).map(|_| uniform()).sum::<f32>() - 6.0)
            .collect()
    }

    #[test]
    fn decodes_and_fills_in_calls() {
        let mut d = Decoder::new(Config::lq8());
        let mut h = CallHashes::default();
        let v = vectors();
        let tones = |text: &str| &v.iter().find(|v| v.2 == text).unwrap().1;
        for (k, call) in ["CQ HB9IPH JN47", "CQ YO1YO KN24"].iter().enumerate() {
            let got = d.decode(&slot(tones(call), -12.0, 7 + k as u64), &mut h);
            assert_eq!(got.len(), 1, "{call}: {got:?}");
            assert_eq!(got[0].message.text, *call);
            assert!((got[0].snr + 12.0).abs() < 2.0, "{}", got[0].snr);
            assert!(got[0].dt.abs() < 0.03 && (got[0].freq - 1200.0).abs() < 1.0);
            assert!(!uncertain(&got[0]));
        }
        let text = "<YO1YO> 3DA0RU/P -12";
        let got = d.decode(&slot(tones(text), -10.0, 9), &mut h);
        assert_eq!(got[0].message.text, text);
    }

    /// The code is FT8's: only the Costas arrays tell them apart, however
    /// strong the signal.
    #[test]
    fn neither_is_taken_for_the_other() {
        let lq8 = &vectors()[0].1;
        let ft8 = tones::ft8(msg::pack("CQ K1ABC FN42").unwrap());
        for snr in [-10.0, 10.0, 30.0] {
            let mut h = CallHashes::default();
            let got = Decoder::new(Config::lq8()).decode(&slot(&ft8, snr, 3), &mut h);
            assert!(got.is_empty(), "{got:?}");
            let got = Decoder::new(Config::default()).decode(&slot(lq8, snr, 3), &mut h);
            assert!(got.is_empty(), "{got:?}");
        }
    }
}
