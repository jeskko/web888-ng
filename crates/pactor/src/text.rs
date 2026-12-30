// SPDX-License-Identifier: GPL-3.0-or-later
//! The addresses in calls and first packets.

/// CRC-16/X-25 without its last inversion: `GOOD` over bytes that end with a
/// good one.
pub fn crc(b: &[u8]) -> u16 {
    b.iter().fold(0xffff, |c, &y| {
        (0..8).fold(c ^ y as u16, |c, _| {
            if c & 1 != 0 { c >> 1 ^ 0x8408 } else { c >> 1 }
        })
    })
}
pub const GOOD: u16 = 0xf0b8;

/// Fills an address up in a call.
pub const FILL: u8 = 0x0f;
/// Before the address in a call; before a packet's data.
pub const SYNC: u8 = 0x55;
pub const HEAD: u8 = 0xaa;

/// The Huffman codes of what a call sign is written with, first bit first.
/// **The rest of the table is left out on purpose**: messages aren't read.
#[rustfmt::skip]
pub(crate) const CODES: [(u8, &str); 65] = [
    (b'e', "011"), (b'n', "0101"), (b'i', "1101"), (b'r', "1110"), (b't', "00000"),
    (b's', "00100"), (b'd', "00111"), (b'a', "01000"), (b'u', "11111"), (b'l', "000010"),
    (b'h', "000100"), (b'g', "000111"), (b'm', "001011"), (b'\r', "001100"), (b'o', "010010"),
    (b'c', "010011"), (b'b', "0000110"), (b'f', "0000111"), (b'w', "0001100"), (b'D', "0001101"),
    (b'k', "0010101"), (b'z', "1100010"), (b'S', "1111011"), (b'A', "00101001"), (b'E', "11000000"),
    (b'p', "11000010"), (b'v', "11000011"), (b'0', "11000111"), (b'F', "11001100"), (b'B', "11001111"),
    (b'C', "11110001"), (b'I', "11110010"), (b'T', "11110100"), (b'O', "000101000"), (b'P', "000101100"),
    (b'1', "001010000"), (b'R', "110000010"), (b'L', "110011101"), (b'N', "111100000"), (b'Z', "111100110"),
    (b'M', "111101010"), (b'9', "0001010010"), (b'W', "0001010100"), (b'5', "0001010101"), (b'y', "0001010110"),
    (b'2', "0001011010"), (b'3', "0001011011"), (b'4', "0001011100"), (b'6', "0001011101"), (b'7', "0001011110"),
    (b'8', "0001011111"), (b'H', "0010100010"), (b'J', "1100000110"), (b'U', "1100000111"), (b'V', "1100011000"),
    (b'x', "1100011010"), (b'K', "1100110100"), (b'q', "1111010110"), (b'Q', "1111010111"), (b'j', "00010100110"),
    (b'G', "00010100111"), (b'-', "00010101111"), (b'/', "11110011110"), (b'X', "0001010111011"), (b'Y', "00101000110101"),
];

/// Whether it is built like a call sign: one to three letters and digits,
/// with a letter; digits; one to four letters. Maybe with something after "-"
/// or around "/". (Regular signals, reversals say, read as `WW7WWWUW`.)
pub fn is_call(s: &str) -> bool {
    let base = |p: &str| {
        let head = p.trim_end_matches(|c: char| c.is_ascii_uppercase());
        let prefix = head.trim_end_matches(|c: char| c.is_ascii_digit());
        // (a digit may be a prefix's second letter: E7, S5)
        let letters = prefix.bytes().filter(u8::is_ascii_uppercase).count();
        (1..=4).contains(&(p.len() - head.len()))
            && (1..=4).contains(&(head.len() - prefix.len()))
            && (1..=3).contains(&prefix.len())
            && letters > 0
            && p.bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    };
    let (call, ssid) = s.split_once('-').unwrap_or((s, "1"));
    let end = |s: &str| (1..=2).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric());
    end(ssid)
        && call.split('/').any(base)
        && call
            .split('/')
            .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_alphanumeric()))
}

/// The address in a call's eight bytes, if it is a call sign; and whether
/// the call is for the long path (its first letter upside down).
pub fn called(b: &[u8; 8]) -> Option<(String, bool)> {
    [(0, false), (0xff, true)]
        .into_iter()
        .find_map(|(x, long)| {
            let mut b = *b;
            b[0] ^= x;
            let n = b.iter().position(|&c| c == FILL).unwrap_or(8);
            let s = std::str::from_utf8(&b[..n]).ok()?.to_ascii_uppercase();
            (b[n..].iter().all(|&c| c == FILL) && is_call(&s)).then_some((s, long))
        })
}

/// What a robust call's eleven bytes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Robust {
    /// Someone calls this station.
    Call,
    /// This station says that it is free.
    Free,
}

/// The two kinds' masks; each may be upside down.
pub(crate) const MASKS: [(Robust, u8); 2] = [(Robust::Call, 0), (Robust::Free, 0x55)];

/// The address in the eleven bytes of a robust call or a free signal.
pub fn robust(b: &[u8; 11]) -> Option<(Robust, String)> {
    MASKS.iter().find_map(|&(kind, mask)| {
        [mask, !mask].into_iter().find_map(|m| {
            let a = b.map(|y| y ^ m);
            let c = [
                a[0] ^ a[6],
                a[1] ^ a[7],
                a[2] ^ a[8],
                a[3] ^ a[9],
                a[4] ^ a[6],
                a[5] ^ a[7],
                !a[6],
                !a[7],
            ];
            if crc(&c) != GOOD {
                return None;
            }
            let bits = c[..6].iter().rev().fold(0u64, |v, &y| v << 8 | y as u64);
            let s: String = (0..8)
                .map(|k| ((bits >> (6 * k) & 63) as u8 + 32) as char)
                .collect();
            // (seven letters; the last says something else, "U" on the air)
            let s = s.split_whitespace().next()?;
            is_call(s).then(|| (kind, s.to_string()))
        })
    })
}

/// The caller in a link's first packet (header to checksum; 12 bytes, or 24
/// at the higher speed): the version its modem speaks, its call sign and a
/// carriage return.
pub fn caller(b: &[u8]) -> Option<String> {
    let (&head, rest) = b.split_first()?;
    let n = rest.len().checked_sub(3)?;
    let status = rest[n];
    if head != HEAD || status & 3 != 1 || crc(rest) != GOOD {
        return None;
    }
    let data = &rest[..n];
    let text: Vec<u8> = match status >> 2 & 3 {
        0 => data.to_vec(),
        1 => {
            let (mut out, mut code, mut len) = (vec![], 0u32, 0);
            for bit in data.iter().flat_map(|y| (0..8).map(move |i| y >> i & 1)) {
                code = code << 1 | bit as u32;
                len += 1;
                let same = |c: &str| {
                    c.len() == len && c.bytes().fold(0, |v, b| v << 1 | (b & 1) as u32) == code
                };
                if let Some(&(c, _)) = CODES.iter().find(|(_, c)| same(c)) {
                    out.push(c);
                    if c == b'\r' {
                        break;
                    }
                    (code, len) = (0, 0);
                }
            }
            out
        }
        _ => return None,
    };
    let end = text.iter().position(|&c| c == b'\r')?;
    let (level, call) = text[..end].split_first()?;
    let call = std::str::from_utf8(call).ok()?.to_ascii_uppercase();
    (level.is_ascii_digit() && is_call(&call)).then_some(call)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_codes_are_told_apart() {
        for (i, (c, a)) in CODES.iter().enumerate() {
            for (d, b) in &CODES[i + 1..] {
                assert_ne!(c, d);
                assert!(!a.starts_with(b) && !b.starts_with(a), "{a} {b}");
            }
        }
        // (letters of both cases, figures, "-", "/" and the end)
        assert_eq!(CODES.len(), 2 * 26 + 10 + 3);
    }

    #[test]
    fn calls_and_not_calls() {
        for s in [
            "N0CALL", "K1ABC", "W9XYZ-12", "F/K1ABC", "K1ABC/P", "3DA0XX", "2E0XYZ", "XX100ABC",
            "X73A", "7X2ABC",
        ] {
            assert!(is_call(s), "{s}");
        }
        for s in [
            "",
            "3=@2B7/A",
            "__/",
            "K1",
            "ABCDE",
            "12345",
            "K1ABC-",
            "K1ABC-123",
            "/K1ABC",
            "AB12",
            "WW7WWWUW",
            "776666WV",
            "66FW67WW",
            "UWWW7W7W",
        ] {
            assert!(!is_call(s), "{s}");
        }
    }

    #[test]
    fn a_long_path_call() {
        let mut b = *b"N0CALL\x0f\x0f";
        assert_eq!(called(&b), Some(("N0CALL".into(), false)));
        b[0] ^= 0xff;
        assert_eq!(called(&b), Some(("N0CALL".into(), true)));
        b[6] = b'!';
        assert_eq!(called(&b), None);
    }
}
