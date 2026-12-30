// SPDX-License-Identifier: GPL-3.0-or-later
//! The stations a frame names. What else it carries is only looked at to
//! tell whether it is such a frame at all, and dropped.

/// What a frame says about who is on the air.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    /// A chat program's beacon.
    Beacon { from: String, grid: String },
    /// A call to anyone; `grid` when a chat program sent it.
    Cq { from: String, grid: Option<String> },
    /// Something sent openly from a station to another (or to a group).
    /// `position`: latitude and longitude, of an APRS report.
    To {
        from: String,
        to: String,
        position: Option<(f64, f64)>,
    },
    /// A link opens; this station called.
    Open { from: String },
    /// Any other frame: traffic. Its contents aren't kept.
    Data,
}

impl Frame {
    /// The station that sent it, when it says.
    pub fn from(&self) -> Option<&str> {
        match self {
            Frame::Beacon { from, .. }
            | Frame::Cq { from, .. }
            | Frame::To { from, .. }
            | Frame::Open { from } => Some(from),
            Frame::Data => None,
        }
    }
    pub fn grid(&self) -> Option<&str> {
        match self {
            Frame::Beacon { grid, .. } => Some(grid),
            Frame::Cq { grid, .. } => grid.as_deref(),
            _ => None,
        }
    }
}

/// Six-bit letters and digits, 0 for none; the last six bits aside.
fn packed(b: &[u8]) -> (Option<String>, u8) {
    let bits = b[..6].iter().fold(0u64, |v, &b| v << 8 | b as u64);
    let mut out = String::new();
    for i in 0..7 {
        match (bits >> (42 - 6 * i) & 63) as u8 {
            0 => {}
            c @ 1..=26 => out.push((64 + c) as char),
            c @ 27..=36 => out.push((48 + c - 27) as char),
            _ => return (None, 0),
        }
    }
    (Some(out).filter(|c| is_call(c)), (bits & 63) as u8)
}

/// Letters and digits as in a call sign: a digit within the first four
/// that isn't the first, a letter at the end. An SSID may follow.
fn is_call(s: &str) -> bool {
    let (base, ssid) = match s.split_once('-') {
        Some((b, n)) => (b, n),
        None => (s, "0"),
    };
    let b = base.as_bytes();
    (3..=8).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && b[b.len() - 1].is_ascii_uppercase()
        && b[1..b.len().min(4)].iter().any(|c| c.is_ascii_digit())
        && b.iter().filter(|c| c.is_ascii_uppercase()).count() >= 2
        && (1..=2).contains(&ssid.len())
        && ssid.bytes().all(|c| c.is_ascii_alphanumeric())
}

fn is_grid(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() == 4 || b.len() == 6)
        && b[..2].iter().all(|c| (b'A'..=b'R').contains(c))
        && b[2..4].iter().all(u8::is_ascii_digit)
        && b[4..]
            .iter()
            .all(|c| (b'A'..=b'X').contains(&c.to_ascii_uppercase()))
}

/// The frame after a CQ.
pub(crate) fn call(body: &[u8]) -> Frame {
    let (call, end) = packed(body);
    match (call, end >> 4) {
        (Some(c), 1..=3) => Frame::Cq {
            from: with_ssid(c, end & 15),
            grid: None,
        },
        _ => Frame::Data,
    }
}

fn with_ssid(call: String, n: u8) -> String {
    match n {
        0 => call,
        16 => call + "-T",
        17 => call + "-R",
        18 => call + "-X",
        19 => call + "-L",
        n => format!("{call}-{n}"),
    }
}

struct Bits<'a>(&'a [u8], usize, usize);

impl Bits<'_> {
    fn take(&mut self, n: usize) -> Option<u32> {
        if self.1 + n > self.2 {
            return None;
        }
        let v =
            (self.1..self.1 + n).fold(0, |v, i| v << 1 | (self.0[i / 8] >> (7 - i % 8) & 1) as u32);
        self.1 += n;
        Some(v)
    }
    /// The run of equal bits that fills the last byte.
    fn strip(&mut self) {
        let bit = |i: usize| self.0[i / 8] >> (7 - i % 8) & 1;
        if self.2 > self.1 {
            let last = bit(self.2 - 1);
            while self.2 > self.1 && bit(self.2 - 1) == last {
                self.2 -= 1;
            }
        }
    }
}

const FIRST: &[u8] = b" ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789!:#$%&'()*+,-./;";

/// A compact address of at most `width` letters.
fn address(b: &mut Bits, width: usize) -> Option<String> {
    let c = *FIRST.get(b.take(6)? as usize)?;
    let numbered =
        |b: &mut Bits, root: &str, bits, base| Some(format!("{root}{:02}", b.take(bits)? + base));
    Some(match c {
        b'!' | b':' | b'#' | b'$' | b'%' => {
            let root = match c {
                b'!' => "WIDE",
                b':' => "PNW",
                b'#' => "MW",
                b'$' => "OR",
                _ => "WA",
            };
            let digit = b.take(1)? + 1;
            let mut n = b.take(1)?;
            if c == b'!' {
                n = n * 10 + b.take(1)?;
            }
            if n > 0 {
                format!("{root}{digit}-{n}")
            } else {
                format!("{root}{digit}")
            }
        }
        b'&' => "ALL".into(),
        b'\'' => "CQ".into(),
        b'(' => numbered(b, "APIN", 4, 20)?,
        b')' => numbered(b, "APWW", 3, 11)?,
        b'*' => numbered(b, "APDR", 5, 16)?,
        b'+' => "APBPQ1".into(),
        b',' => "APJYC1".into(),
        b'-' => "APOPYT".into(),
        b'.' => "APU25N".into(),
        b'/' => "APVARA".into(),
        _ => {
            let mut out = if c == b';' {
                "AP".to_string()
            } else {
                (c as char).to_string()
            };
            while out.len() < width {
                match *FIRST[..37].get(b.take(6)? as usize)? {
                    b' ' => break,
                    g => out.push(g as char),
                }
            }
            match if c == b';' { 0 } else { b.take(4)? } {
                0 => out,
                n => format!("{out}-{n}"),
            }
        }
    })
}

/// An APRS position: latitude, longitude.
fn position(b: &mut Bits, timed: bool) -> Option<(f64, f64)> {
    if timed {
        b.take(20)?;
    }
    let part = |v: u32, south: u32| {
        let min = (v % 10_000) as f64 / 100.0;
        (min < 60.0)
            .then_some(((v / 10_000) as f64 + min / 60.0) * if south == 1 { -1.0 } else { 1.0 })
    };
    let v = b.take(20)?;
    let lat = part(v, 1 - b.take(1)?)?;
    let table = b.take(1)?;
    b.take(if table == 1 { 3 } else { 7 })?;
    let v = b.take(21)?;
    let lon = part(v, 1 - b.take(1)?)?;
    b.take(7)?;
    (lat.abs() <= 90.0 && lon.abs() <= 180.0).then_some((lat, lon))
}

/// Mostly readable: what tells a broadcast from other traffic.
fn readable(n: usize, good: usize) -> bool {
    good as f64 >= 0.9 * n.max(1) as f64
}

fn printable(c: u32) -> bool {
    (32..127).contains(&c)
}

/// What a frame carries, without its filling, and whether it is compressed.
pub(crate) fn payload(body: &[u8]) -> (&[u8], bool) {
    let (&control, field) = body.split_last().unwrap();
    // the next frames' level sits last
    let n = field.len() - usize::from(control & 2 != 0);
    let field = &field[..n];
    let field = if control & 1 != 0 {
        field
    } else {
        &field[..field.iter().rposition(|&c| c == 0x14).unwrap_or(0)]
    };
    (field, control & 0x20 != 0)
}

#[derive(Default)]
pub(crate) struct Reader {
    /// The kind of the last broadcast, which a later one may refer to.
    last: u8,
}

impl Reader {
    /// The frame; `text` gets what one sent openly says.
    pub fn read(&mut self, body: &[u8], bandwidth: u16, level: usize, text: &mut Vec<u8>) -> Frame {
        let (&control, field) = body.split_last().unwrap();
        let full = control & 1 != 0;
        let next = control & 2 != 0;
        let compressed = control & 0x20 != 0;
        let end = |f: &[u8]| f.iter().rposition(|&c| c == 0x14).unwrap_or(0);
        if next && !compressed {
            let p = &field[..field.len() - 1];
            // (the shortest level is just filled by it)
            let p = if full { p } else { &p[..end(p)] };
            if p.len() == 8 && p[6] == 0 && p[7] & 0x80 != 0 {
                let (call, n) = packed(p);
                if let Some(c) = call {
                    return Frame::Open {
                        from: with_ssid(c, n & 31),
                    };
                }
            }
        }
        if bandwidth == 500 && matches!(level, 1 | 2 | 4) {
            let block = if full { field } else { &field[..end(field)] };
            if let Some(f) = self.broadcast(block, text) {
                return f;
            }
        }
        Frame::Data
    }

    fn broadcast(&mut self, block: &[u8], text: &mut Vec<u8>) -> Option<Frame> {
        let (&head, rest) = block.split_first()?;
        // the first of several blocks: its second byte is a part of their
        // checksum; the addresses are all here
        let several = head & 0x80 != 0;
        let rest = if several { rest.get(1..)? } else { rest };
        let kind = match head >> 4 & 3 {
            3 => self.last,
            k => k,
        };
        let f = if kind == 2 {
            chat(head, rest)
        } else {
            addressed(head, rest, kind, text)
        };
        if f.is_some() {
            self.last = kind;
        }
        f
    }
}

/// A chat program's record of 20 characters: 1 (CQ) or 2 (beacon), two
/// characters, locator, call, four more.
fn chat(head: u8, rest: &[u8]) -> Option<Frame> {
    let text: Vec<u8> = if head & 1 != 0 {
        let mut b = Bits(rest, 0, rest.len() * 8);
        b.strip();
        std::iter::from_fn(|| b.take(7).map(|c| c as u8)).collect()
    } else {
        rest.to_vec()
    };
    if text.len() != 20 || !text.is_ascii() {
        return None;
    }
    let part = |a: usize, b: usize| std::str::from_utf8(&text[a..b]).unwrap().trim().to_string();
    let (grid, from) = (part(3, 9), part(9, 16));
    if !is_grid(&grid) || !is_call(&from) {
        return None;
    }
    match text[0] {
        b'1' => Some(Frame::Cq {
            from,
            grid: Some(grid),
        }),
        b'2' => Some(Frame::Beacon { from, grid }),
        _ => None,
    }
}

fn addressed(head: u8, rest: &[u8], kind: u8, text: &mut Vec<u8>) -> Option<Frame> {
    let mut b = Bits(rest, 0, rest.len() * 8);
    let width = if kind == 1 { 7 } else { 6 };
    let hops = if head & 8 != 0 {
        (head & 7) as usize + 1
    } else {
        0
    };
    b.take(hops)?;
    let to = address(&mut b, width)?;
    let from = address(&mut b, width)?;
    if !is_call(&from) {
        return None;
    }
    let aprs = to.starts_with("AP");
    if hops > 0 && aprs && b.take(1)? == 1 {
        if b.take(3)? == 0 {
            return None;
        }
    } else {
        for _ in 0..hops {
            address(&mut b, width)?;
        }
    }
    let form = b.take(if aprs { 3 } else { 1 })?;
    let mut at = None;
    let bits = match (aprs, form) {
        (true, 5) => return None,
        (true, 2 | 3) => {
            at = Some(position(&mut b, form == 3)?);
            0
        }
        (true, 4) => {
            address(&mut b, width)?;
            0
        }
        (true, 6) => {
            address(&mut b, width)?;
            0
        }
        (_, 0) | (true, 7) => {
            b.strip();
            7
        }
        _ => 8,
    };
    if bits > 0 {
        let (mut n, mut good) = (0, 0);
        while let Some(c) = b.take(bits) {
            n += 1;
            good += usize::from(printable(c));
            text.push(c as u8);
        }
        if !readable(n, good) {
            text.clear();
            return None;
        }
    }
    Some(Frame::To {
        from,
        to,
        position: at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls() {
        for c in ["N0CALL", "W9XYZ-5", "K1ABC", "2E0ABC", "K1ABC-R"] {
            assert!(is_call(c), "{c}");
        }
        for c in ["", "ABC", "K1", "123456", "QQQQQ1", "HELLO", "K1ABC-123"] {
            assert!(!is_call(c), "{c}");
        }
        assert!(is_grid("FN42aa") && is_grid("FN42") && !is_grid("ZZ42") && !is_grid("FN4"));
    }

    #[test]
    fn traffic_is_dropped() {
        let mut r = Reader::default();
        let mut body = b"\x00Hello, this is private".to_vec();
        body.push(1);
        let mut text = vec![];
        assert_eq!(r.read(&body, 500, 2, &mut text), Frame::Data);
        assert_eq!(r.read(&body, 2300, 2, &mut text), Frame::Data);
        assert!(text.is_empty());
    }

    #[test]
    fn payloads() {
        assert_eq!(payload(b"full\x01"), (&b"full"[..], false));
        assert_eq!(payload(b"some\x14\0\0\x20"), (&b"some"[..], true));
        assert_eq!(payload(b"some\x14\0\x14\x02"), (&b"some"[..], false));
        assert_eq!(payload(b"\0\0\0"), (&b""[..], false));
    }
}
