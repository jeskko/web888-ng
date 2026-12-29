// SPDX-License-Identifier: GPL-3.0-or-later
//! What a transmission's words say: whom it calls, who sends it, the
//! messages and commands between. A frame is a calling cycle (TO, or THRU
//! while a group's stations scan), a message section (CMD) and a
//! conclusion with the sender's address (TIS, or TWAS when no answer is
//! wanted); a sounding is the conclusion alone, repeated (A.5.2.5).

use crate::demod::Heard;
use crate::word::{Preamble, Word};

/// In place of words that weren't readable.
pub const GAP: char = '…';

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// Calls or answers a station.
    Call,
    /// Only says who it is, for others to judge the channel.
    Sound,
    /// Neither end was heard.
    #[default]
    Part,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub kind: Kind,
    /// The stations called (`@?@`: all).
    pub to: Vec<String>,
    /// Who sends.
    pub from: Option<String>,
    /// How it ends: `Some(true)` with TIS (an answer is welcome),
    /// `Some(false)` with TWAS.
    pub open: Option<bool>,
    /// Text messages (AMD, and DTM where it's text).
    pub messages: Vec<String>,
    /// Other commands, shortly.
    pub commands: Vec<String>,
    /// A CRC sent with the message section matched it.
    pub checked: bool,
    /// Words were lost between the first and the last.
    pub gaps: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    None,
    To,
    From,
    Text,
    /// A command's data: text or not (DTM).
    Binary,
}

/// An address without the stuffing at its end.
fn plain(a: &str) -> String {
    let t = a.trim_end_matches('@');
    if t.is_empty() || a.starts_with('@') {
        a.into()
    } else {
        t.into()
    }
}

/// The distinct addresses, in order, the most heard first; a scanning
/// call's first words go with the whole address heard later.
fn distinct(all: Vec<String>) -> Vec<String> {
    let mut out: Vec<(String, usize)> = vec![];
    for a in all {
        match out.iter_mut().find(|o| o.0 == a) {
            Some(o) => o.1 += 1,
            None => out.push((a, 1)),
        }
    }
    let names: Vec<String> = out.iter().map(|o| o.0.clone()).collect();
    out.retain(|(a, _)| {
        let start = a.trim_end_matches(GAP);
        !names.iter().any(|n| {
            n != a && !n.ends_with(GAP) && n.starts_with(start) && {
                a.ends_with(GAP) || start.len() == 3
            }
        })
    });
    out.into_iter().map(|o| o.0).collect()
}

/// The text in a data message (DTM), if it is text: 7-bit characters with
/// spaces and line ends. Takes it.
fn plain_text(data: &mut String) -> Option<String> {
    let d = std::mem::take(data);
    let t = d.trim_matches(|c: char| c == '\0' || c == '\u{7f}' || c.is_whitespace());
    let printable = |c: char| matches!(c, ' '..='~' | '\r' | '\n' | '\t' | GAP);
    (t.chars().filter(|c| c.is_ascii_alphanumeric()).count() >= 3 && t.chars().all(printable))
        .then(|| t.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// X^16 + X^12 + X^5 + 1 over words, as HDLC does it (ones first, the
/// result inverted).
pub fn crc(words: &[Word]) -> u16 {
    let mut c = 0xffffu16;
    for w in words {
        for i in (0..24).rev() {
            let top = (c >> 15) as u32 ^ (w.0 >> i & 1);
            c = c << 1 ^ if top != 0 { 0x1021 } else { 0 };
        }
    }
    !c
}

/// A command that isn't text, by its first character (table A-XVI).
fn command(w: Word) -> String {
    let c = w.chars();
    let name = match c[0] {
        b'`' => "LQA+",
        b'a' => {
            let v = w.0;
            let sinad = v >> 5 & 31;
            let ask = if v >> 13 & 1 != 0 { "?" } else { "" };
            return if sinad == 31 {
                format!("LQA{ask}")
            } else {
                format!("LQA{ask} SINAD {sinad} dB")
            };
        }
        b'b' => "DBM",
        b'c' => "channels",
        b'd' => "DTM",
        b'f' => "frequency",
        b'm' => "mode",
        b'n' => "noise report",
        b'p' => "power",
        b'r' => "LQA report",
        b't' => "schedule",
        b'v' => "version",
        b'|' => "user function",
        b'~' => "time",
        c => return format!("CMD {}", c as char),
    };
    name.into()
}

/// Reads a transmission's words (`None`: not readable).
pub fn read(words: &[Option<Heard>]) -> Frame {
    let mut f = Frame::default();
    let (mut to, mut from): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let mut part = Part::None;
    // the message section so far, for its CRC
    let mut section: Vec<Word> = vec![];
    let mut whole = true;
    let mut data = String::new();
    let mut before = None;
    for h in words {
        let Some(Heard { word: w, .. }) = *h else {
            f.gaps = true;
            whole = false;
            if part == Part::Binary && !data.ends_with(GAP) {
                data.push(GAP);
            }
            let open = match part {
                Part::To => to.last_mut(),
                Part::From => from.last_mut(),
                Part::Text => f.messages.last_mut(),
                _ => None,
            };
            if let Some(s) = open
                && !s.ends_with(GAP)
            {
                s.push(GAP);
            }
            before = None;
            continue;
        };
        let p = w.preamble();
        if !matches!(p, Preamble::Data | Preamble::Rep) {
            f.messages.extend(plain_text(&mut data));
        }
        let s: String = w.chars().iter().map(|&c| c as char).collect();
        match p {
            Preamble::To | Preamble::Thru => {
                part = Part::To;
                to.push(s);
            }
            Preamble::From | Preamble::Tis | Preamble::Twas => {
                part = Part::From;
                from.push(s);
                if p != Preamble::From {
                    f.open = Some(p == Preamble::Tis);
                }
            }
            Preamble::Cmd => {
                let c = w.chars()[0];
                part = if w.text() { Part::Text } else { Part::Binary };
                if w.text() {
                    f.messages.push(s);
                } else if (b'x'..=b'{').contains(&c) {
                    f.checked |= whole && crc(&section) as u32 == w.0 & 0xffff;
                    section.clear();
                    whole = true;
                } else {
                    f.commands.push(command(w));
                }
            }
            Preamble::Data | Preamble::Rep => match part {
                // REP right after the first word: another station
                Part::To
                    if p == Preamble::Rep && !matches!(before, Some(Preamble::Data) | None) =>
                {
                    to.push(s)
                }
                Part::To if w.address() => to.last_mut().unwrap().push_str(&s),
                Part::From if w.address() => from.last_mut().unwrap().push_str(&s),
                Part::Text if w.text() => f.messages.last_mut().unwrap().push_str(&s),
                Part::Binary => data.push_str(&s),
                Part::None if w.text() => {
                    // from the middle: a message or an address, no telling
                    f.messages.push(format!("{GAP}{s}"));
                    part = Part::Text;
                }
                _ => {}
            },
        }
        let crc_word = p == Preamble::Cmd && (b'x'..=b'{').contains(&w.chars()[0]);
        if part != Part::To && !crc_word && !matches!(p, Preamble::Tis | Preamble::Twas) {
            section.push(w);
        }
        before = Some(p);
    }
    f.messages.extend(plain_text(&mut data));
    f.to = distinct(to.iter().map(|a| plain(a)).collect());
    f.from = distinct(from.iter().map(|a| plain(a)).collect())
        .into_iter()
        .next();
    for m in &mut f.messages {
        *m = m.trim_end().into();
    }
    f.kind = match (f.to.is_empty(), &f.from) {
        (false, _) => Kind::Call,
        (true, Some(_)) if f.messages.is_empty() && f.commands.is_empty() => Kind::Sound,
        _ => Kind::Part,
    };
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synth::{address, message};

    fn heard(w: &[Word]) -> Vec<Option<Heard>> {
        w.iter()
            .map(|&word| Some(Heard { word, fit: 1.0 }))
            .collect()
    }

    #[test]
    fn calls() {
        // a scanning call: the first word again and again, then all of it
        let mut w = vec![Word::new(Preamble::To, "MIA"); 6];
        w.extend(address(Preamble::To, "MIAMI"));
        w.extend(address(Preamble::To, "MIAMI"));
        w.extend(address(Preamble::Tis, "N0CALL"));
        let f = read(&heard(&w));
        assert_eq!(f.to, ["MIAMI"]);
        assert_eq!(f.from.as_deref(), Some("N0CALL"));
        assert_eq!((f.kind, f.open, f.gaps), (Kind::Call, Some(true), false));
        // a group: three-letter stations in turn
        let mut g = vec![];
        for _ in 0..2 {
            g.push(Word::new(Preamble::Thru, "ABC"));
            g.push(Word::new(Preamble::Rep, "DEF"));
        }
        g.push(Word::new(Preamble::To, "ABC"));
        g.push(Word::new(Preamble::Rep, "DEF"));
        g.push(Word::new(Preamble::Twas, "XYZ"));
        let f = read(&heard(&g));
        assert_eq!(f.to, ["ABC", "DEF"]);
        assert_eq!((f.from.as_deref(), f.open), (Some("XYZ"), Some(false)));
        // all stations
        let f = read(&heard(&[Word::new(Preamble::To, "@?@")]));
        assert_eq!(f.to, ["@?@"]);
    }

    #[test]
    fn soundings() {
        let w: Vec<Word> = (0..4)
            .flat_map(|_| address(Preamble::Twas, "N0CALL"))
            .collect();
        let f = read(&heard(&w));
        assert_eq!((f.kind, f.from.as_deref()), (Kind::Sound, Some("N0CALL")));
        // one repeat broken, one word lost: still the whole address
        let mut h = heard(&w);
        h[1] = None;
        let f = read(&h);
        assert_eq!((f.from.as_deref(), f.gaps), (Some("N0CALL"), true));
        let f = read(&h[..2]);
        assert_eq!(f.from.as_deref(), Some("N0C…"));
    }

    #[test]
    fn messages() {
        let mut w = address(Preamble::To, "ABC");
        let mut m = message("HELLO FROM N0CALL 73");
        m.push(Word(0b1101_1000_0111_1101_1000_0000));
        let c = crc(&m) as u32;
        m.push(Word(0b110_11110 << 16 | c));
        w.extend(m);
        w.extend(address(Preamble::Tis, "XYZ"));
        let f = read(&heard(&w));
        assert_eq!(f.messages, ["HELLO FROM N0CALL 73"]);
        assert_eq!(f.commands, ["LQA? SINAD 12 dB"]);
        assert!(f.checked);
        let mut h = heard(&w);
        h[3] = None;
        let f = read(&h);
        assert_eq!(f.messages, ["HELLO …M N0CALL 73"]);
        assert!(!f.checked && f.gaps);
        assert_eq!(f.kind, Kind::Call);
    }
}
