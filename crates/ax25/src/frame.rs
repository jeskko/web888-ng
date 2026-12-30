// SPDX-License-Identifier: GPL-3.0-or-later
//! What a frame says of who is on the air.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Sent to everybody (UI: a beacon, APRS).
    Beacon,
    /// A station asks another for a link (SABM).
    Connect,
    /// Anything within a link.
    Traffic,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub from: String,
    /// The other station; for a beacon what it is for ("ID", "APRS").
    pub to: String,
    /// The digipeaters named, and whether each has repeated it.
    pub via: Vec<(String, bool)>,
    pub kind: Kind,
    /// Latitude and longitude of the sender, from an APRS report.
    pub position: Option<(f64, f64)>,
    /// The control byte, and how many bytes of text follow.
    pub control: u8,
    pub bytes: usize,
    /// What it says. Empty unless asked for
    /// ([`Decoder::keep_contents`](crate::Decoder::keep_contents)).
    #[cfg(feature = "contents")]
    pub content: Vec<u8>,
}

/// Path names that aren't stations.
const ALIASES: [&str; 6] = ["WIDE", "RELAY", "TRACE", "TCPIP", "GATE", "ECHO"];

impl Frame {
    /// The station that was on the air: the last digipeater that repeated
    /// it (none when that went by an alias), else the sender.
    pub fn heard(&self) -> Option<&str> {
        match self.via.iter().rev().find(|v| v.1) {
            Some((v, _)) => is_call(v).then_some(v),
            None => Some(&self.from),
        }
    }

    /// Its type as packet programs write it: "UI", "I S3 R5" (its number and
    /// the one expected back), "RR R5".
    pub fn what(&self) -> String {
        let (c, back) = (self.control, self.control >> 5);
        match c & 0xef {
            0x03 => "UI".into(),
            0x2f => "SABM".into(),
            0x6f => "SABME".into(),
            0x43 => "DISC".into(),
            0x63 => "UA".into(),
            0x0f => "DM".into(),
            0x87 => "FRMR".into(),
            0xaf => "XID".into(),
            0xe3 => "TEST".into(),
            _ if c & 1 == 0 => format!("I S{} R{back}", c >> 1 & 7),
            _ => {
                let kind = ["RR", "RNR", "REJ", "SREJ"][(c >> 2 & 3) as usize];
                format!("{kind} R{back}")
            }
        }
    }

    /// A frame without its checksum. None if it isn't a station's.
    pub(crate) fn read(b: &[u8]) -> Option<Frame> {
        let last = b.iter().position(|b| b & 1 != 0)?;
        let n = (last + 1) / 7;
        if !(last + 1).is_multiple_of(7) || !(2..=10).contains(&n) || b.len() <= last + 1 {
            return None;
        }
        let mut all = b[..=last].chunks(7).map(address);
        let (to, _) = all.next()??;
        let (from, _) = all.next()??;
        let via = all.collect::<Option<Vec<_>>>()?;
        if !is_call(&from) {
            return None;
        }
        let control = b[last + 1];
        let kind = match control & 0xef {
            0x03 => Kind::Beacon,
            0x2f | 0x6f => Kind::Connect,
            // (information, supervisory and the link's other frames)
            c if c & 1 == 0
                || c & 3 == 1
                || matches!(c, 0x43 | 0x63 | 0x0f | 0x87 | 0xaf | 0xe3) =>
            {
                Kind::Traffic
            }
            _ => return None,
        };
        let position = match kind {
            // (0xf0: no layer 3)
            Kind::Beacon if b.get(last + 2) == Some(&0xf0) => position(&to, &b[last + 3..]),
            _ => None,
        };
        // (a protocol byte comes first where there is text)
        let pid = usize::from(control & 1 == 0 || kind == Kind::Beacon);
        let text = b.get(last + 2 + pid..).unwrap_or(&[]);
        Some(Frame {
            control,
            bytes: text.len(),
            #[cfg(feature = "contents")]
            content: text.to_vec(),
            from,
            to,
            via,
            kind,
            position,
        })
    }
}

/// An address field, and its "has been repeated" bit.
fn address(b: &[u8]) -> Option<(String, bool)> {
    let mut out = String::new();
    let mut ended = false;
    for &c in &b[..6] {
        match c >> 1 {
            b' ' => ended = true,
            c if !ended && (c.is_ascii_uppercase() || c.is_ascii_digit()) => out.push(c as char),
            _ => return None,
        }
    }
    if out.is_empty() {
        return None;
    }
    match b[6] >> 1 & 15 {
        0 => {}
        n => out += &format!("-{n}"),
    }
    Some((out, b[6] & 0x80 != 0))
}

/// Letters and digits as in a call sign (an SSID aside): a digit within the
/// first four that isn't the first alone, a letter at the end.
pub fn is_call(s: &str) -> bool {
    let b = s.split('-').next().unwrap_or("").as_bytes();
    (3..=6).contains(&b.len())
        && b[b.len() - 1].is_ascii_uppercase()
        && b[1..b.len().min(4)].iter().any(u8::is_ascii_digit)
        && b.iter().filter(|c| c.is_ascii_uppercase()).count() >= 2
        && !ALIASES.iter().any(|a| s.starts_with(a))
}

/// The sender's own position in an APRS report (not an object's).
fn position(to: &str, info: &[u8]) -> Option<(f64, f64)> {
    let at = |n: usize| info.get(n..);
    let (lat, lon) = match *info.first()? {
        b'!' | b'=' => plain(at(1)?).or_else(|| compressed(at(1)?)),
        b'/' | b'@' => plain(at(8)?).or_else(|| compressed(at(8)?)),
        b'`' | b'\'' => mic_e(to, at(1)?),
        _ => None,
    }?;
    // (0, 0 is a tracker without a fix)
    (lat.abs() <= 90.0 && lon.abs() <= 180.0 && (lat, lon) != (0.0, 0.0)).then_some((lat, lon))
}

/// "4903.50N/07201.75W": spaces for digits left out on purpose.
fn plain(b: &[u8]) -> Option<(f64, f64)> {
    let part = |b: &[u8], degrees: usize, minus: u8, plus: u8| {
        let mut v = [0.0; 2];
        // the middle of what the digits left out could be
        let mut text = b[..degrees + 5].to_vec();
        if text[degrees + 2] != b'.' {
            return None;
        }
        if let Some(i) = text.iter().position(|&c| c == b' ') {
            text[i] = b'5';
            for c in &mut text[i + 1..] {
                if *c == b' ' {
                    *c = b'0';
                }
            }
        }
        let text = std::str::from_utf8(&text).ok()?;
        for (v, t) in v.iter_mut().zip([&text[..degrees], &text[degrees..]]) {
            *v = t
                .bytes()
                .all(|c| c.is_ascii_digit() || c == b'.')
                .then(|| t.parse().ok())??;
        }
        let sign = match b[degrees + 5].to_ascii_uppercase() {
            c if c == plus => 1.0,
            c if c == minus => -1.0,
            _ => return None,
        };
        (v[1] < 60.0).then_some(sign * (v[0] + v[1] / 60.0))
    };
    let b = b.get(..19)?;
    Some((
        part(&b[..8], 2, b'S', b'N')?,
        part(&b[9..18], 3, b'W', b'E')?,
    ))
}

/// Four base-91 digits each: "/5L!!<*e7>".
fn compressed(b: &[u8]) -> Option<(f64, f64)> {
    let b = b.get(..10)?;
    // (the symbol's table: a digit there would be a plain position)
    if !(matches!(b[0], b'/' | b'\\') || b[0].is_ascii_alphabetic()) {
        return None;
    }
    let part = |b: &[u8]| {
        b.iter().try_fold(0u32, |v, &c| {
            (33..=123).contains(&c).then(|| v * 91 + (c - 33) as u32)
        })
    };
    Some((
        90.0 - part(&b[1..5])? as f64 / 380_926.0,
        -180.0 + part(&b[5..9])? as f64 / 190_463.0,
    ))
}

/// Mic-E: the latitude is in the destination's letters.
fn mic_e(to: &str, info: &[u8]) -> Option<(f64, f64)> {
    let to = to.split('-').next()?.as_bytes();
    if to.len() != 6 || info.len() < 8 {
        return None;
    }
    let mut digits = [0.0; 6];
    for (d, &c) in digits.iter_mut().zip(to) {
        *d = match c {
            b'0'..=b'9' => c - b'0',
            b'A'..=b'J' => c - b'A',
            b'P'..=b'Y' => c - b'P',
            // (left out on purpose)
            b'K' | b'L' | b'Z' => 0,
            _ => return None,
        } as f64;
    }
    let high = |i: usize| to[i] >= b'P';
    let minutes = digits[2] * 10.0 + digits[3] + digits[4] / 10.0 + digits[5] / 100.0;
    let lat = digits[0] * 10.0 + digits[1] + minutes / 60.0;
    let v = |i: usize| (28..=127).contains(&info[i]).then(|| info[i] as i32 - 28);
    let mut d = v(0)? + if high(4) { 100 } else { 0 };
    if (180..190).contains(&d) {
        d -= 80;
    } else if (190..200).contains(&d) {
        d -= 190;
    }
    let mut m = v(1)?;
    if m >= 60 {
        m -= 60;
    }
    let lon = d as f64 + (m as f64 + v(2)? as f64 / 100.0) / 60.0;
    (minutes < 60.0).then_some((
        if high(3) { lat } else { -lat },
        if high(5) { -lon } else { lon },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::frame;

    fn near(p: Option<(f64, f64)>, lat: f64, lon: f64) {
        let p = p.unwrap();
        assert!(
            (p.0 - lat).abs() < 1e-3 && (p.1 - lon).abs() < 1e-3,
            "{p:?}"
        );
    }

    /// The APRS specification's own examples.
    #[test]
    fn positions() {
        near(
            position("APRS", b"!4903.50N/07201.75W-Test"),
            49.0583,
            -72.0292,
        );
        near(
            position("APRS", b"@092345z4903.50N/07201.75W>"),
            49.0583,
            -72.0292,
        );
        near(position("APRS", b"=/5L!!<*e7>7P["), 49.5, -72.75);
        near(position("S32U6T", b"`(_fn\"Oj/"), 33.4273, -12.1290);
        near(position("S32UVT", b"`(_fn\"Oj/"), 33.4273, -112.1290);
        // (two digits left out)
        near(position("APRS", b"!4903.  N/07201.  W-"), 49.0583, -72.0250);
        for s in [
            "!",
            "!4903.50N",
            ">hello",
            "!9999.99N/07201.75W-",
            "T#005,199",
        ] {
            assert_eq!(position("APRS", s.as_bytes()), None, "{s}");
        }
    }

    #[test]
    fn who_is_heard() {
        let f = |via: &[(&str, bool)]| {
            let b = frame("N0CALL-7", "APRS", via, 0x03, b"\xf0>hi");
            Frame::read(&b[..b.len() - 2]).unwrap()
        };
        assert_eq!(f(&[]).heard(), Some("N0CALL-7"));
        assert_eq!(f(&[("WIDE2-1", false)]).heard(), Some("N0CALL-7"));
        assert_eq!(
            f(&[("K1ABC-1", true), ("WIDE2-1", false)]).heard(),
            Some("K1ABC-1")
        );
        assert_eq!(f(&[("K1ABC-1", true), ("WIDE2", true)]).heard(), None);
        assert_eq!(f(&[]).kind, Kind::Beacon);
    }

    #[test]
    fn kinds_and_rubbish() {
        let f = |c| {
            let b = frame("K1ABC", "W9XYZ-3", &[], c, b"");
            Frame::read(&b[..b.len() - 2]).map(|f| (f.to, f.kind))
        };
        assert_eq!(f(0x3f), Some(("W9XYZ-3".into(), Kind::Connect)));
        let what = |c| {
            let b = frame("K1ABC", "W9XYZ-3", &[], c, b"\xf0hello");
            let f = Frame::read(&b[..b.len() - 2]).unwrap();
            (f.what(), f.bytes)
        };
        assert_eq!(what(0x03), ("UI".into(), 5));
        assert_eq!(what(0xb6), ("I S3 R5".into(), 5));
        assert_eq!(what(0x73).0, "UA");
        assert_eq!(what(0x3f).0, "SABM");
        assert_eq!(what(0xa1).0, "RR R5");
        assert_eq!(what(0x29).0, "REJ R1");
        assert_eq!(f(0x00), Some(("W9XYZ-3".into(), Kind::Traffic)));
        assert_eq!(f(0x73), Some(("W9XYZ-3".into(), Kind::Traffic)));
        assert_eq!(Frame::read(b"rubbish that isn't one"), None);
        for c in ["N0CALL", "K1ABC-15", "4X1AB", "SM0X"] {
            assert!(is_call(c), "{c}");
        }
        for c in ["APRS", "WIDE1-1", "BEACON", "ID", "123456", "K1"] {
            assert!(!is_call(c), "{c}");
        }
    }
}
