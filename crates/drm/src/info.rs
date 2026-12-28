// SPDX-License-Identifier: GPL-3.0-or-later
//! What the station says: the FAC's services, the SDC's data entities
//! (clause 6.4.3), text messages (6.5), and the audio frames of a stream
//! (5.3.1).

use crate::code::{bits, crc8, crc16};
use crate::rx::Protection;
use std::collections::BTreeMap;

/// Reads fields off a string of bits.
pub(crate) struct Reader<'a>(pub &'a [u8]);

impl Reader<'_> {
    pub fn left(&self) -> usize {
        self.0.len()
    }
    /// 0 past the end.
    pub fn get(&mut self, n: usize) -> u32 {
        let (a, b) = self.0.split_at(n.min(self.0.len()));
        self.0 = b;
        a.iter().fold(0, |v, b| v << 1 | *b as u32)
    }
    fn octets(&mut self) -> Vec<u8> {
        let n = self.left() / 8;
        (0..n).map(|_| self.get(8) as u8).collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Coding {
    Aac,
    XheAac,
    Other,
}

/// How a service's audio is coded (data entity 9).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Audio {
    pub stream: u8,
    pub coding: Coding,
    /// AAC only.
    pub sbr: bool,
    /// 0 mono, 1 parametric stereo, 2 stereo.
    pub mode: u8,
    /// Hz, of the core coder; 0: reserved.
    pub rate: u32,
    pub text: bool,
    pub surround: u8,
    /// xHE-AAC's static configuration.
    pub config: Vec<u8>,
}

/// One of up to four services, by its short id.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Service {
    pub id: u32,
    pub label: String,
    /// Table 18's number, and the programme type (table 19) or the data
    /// application.
    pub language: u8,
    pub data: bool,
    pub kind: u8,
    /// Scrambled.
    pub closed: bool,
    /// ISO 639-2 and ISO 3166 codes, if sent.
    pub language_code: String,
    pub country: String,
    pub audio: Option<Audio>,
    pub text: String,
}

#[derive(Default)]
pub struct Info {
    pub services: BTreeMap<u8, Service>,
    /// Octets of each stream in the higher and the lower protected part.
    pub streams: Vec<(usize, usize)>,
    /// (Modified Julian Date, minutes of the day UTC, local offset in half
    /// hours), as last sent.
    pub time: Option<(u32, u32, Option<i32>)>,
    /// Whether the signal says that this isn't for the public.
    pub test: bool,
    /// What a FAC said once of each service: its CRC is short, so anything
    /// new takes two.
    claim: [Vec<u8>; 4],
}

impl Info {
    /// The FAC's bits 20 to 64.
    pub fn fac(&mut self, block: &[u8]) {
        let said = &block[20..64];
        let mut r = Reader(said);
        let id = r.get(24);
        let short = r.get(2) as u8;
        let closed = r.get(1) == 1;
        let language = r.get(4) as u8;
        let data = r.get(1) == 1;
        let kind = r.get(5) as u8;
        let closed = closed || r.get(1) == 1;
        // 30 and 31 say something else than the kind
        let same = |s: &Service| {
            (s.id, s.closed, s.language, s.data) == (id, closed, language, data)
                && (kind >= 30 || s.kind == kind)
        };
        let known = self.services.get(&short).is_some_and(same);
        let claim = &mut self.claim[short as usize];
        if !known && claim != said {
            *claim = said.to_vec();
            return;
        }
        if self.services.get(&short).is_some_and(|s| s.id != id) {
            // another station, or another multiplex
            *self = Self::default();
        }
        let s = self.services.entry(short).or_default();
        s.id = id;
        s.language = language;
        s.data = data;
        self.test = kind == 31;
        if kind < 30 {
            s.kind = kind;
        }
        s.closed = closed;
    }

    /// The AFS index and the data field.
    pub fn sdc(&mut self, block: &[u8], protection: &mut Option<Protection>) {
        let mut r = Reader(&block[4..]);
        while r.left() >= 16 {
            let len = r.get(7) as usize;
            let next = r.get(1) == 1;
            let kind = r.get(4);
            let n = 4 + 8 * len;
            if len == 0 && kind == 0 || n > r.left() {
                break; // padding
            }
            let (body, rest) = r.0.split_at(n);
            r = Reader(rest);
            let mut b = Reader(body);
            match kind {
                0 if !next => {
                    let levels = [b.get(2) as u8, b.get(2) as u8];
                    self.streams = (0..len / 3)
                        .map(|_| (b.get(12) as usize, b.get(12) as usize))
                        .collect();
                    *protection = Some(Protection {
                        higher: self.streams.iter().map(|s| s.0).sum(),
                        levels,
                    });
                }
                1 => {
                    let short = b.get(2) as u8;
                    b.get(2);
                    let mut t = b.octets();
                    // a first octet below 16 is for right to left text
                    if t.first().is_some_and(|c| *c < 16) {
                        t.remove(0);
                    }
                    if let Some(s) = self.services.get_mut(&short) {
                        s.label = text(&t);
                    }
                }
                8 => {
                    let mjd = b.get(17);
                    let minutes = b.get(5) * 60 + b.get(6);
                    let local = (len >= 4).then(|| {
                        b.get(2);
                        let sign = if b.get(1) == 1 { -1 } else { 1 };
                        sign * b.get(5) as i32
                    });
                    self.time = Some((mjd, minutes, local));
                }
                9 if !next => {
                    let short = b.get(2) as u8;
                    let stream = b.get(2) as u8;
                    let coding = match b.get(2) {
                        0 => Coding::Aac,
                        3 => Coding::XheAac,
                        _ => Coding::Other,
                    };
                    let sbr = b.get(1) == 1;
                    let mode = b.get(2) as u8;
                    let rate = b.get(3) as usize;
                    let rate = match coding {
                        Coding::Aac => [0, 12_000, 0, 24_000, 0, 48_000, 0, 0][rate],
                        Coding::XheAac => {
                            [9600, 12_000, 16_000, 19_200, 24_000, 32_000, 38_400, 48_000][rate]
                        }
                        Coding::Other => 0,
                    };
                    let has_text = b.get(1) == 1;
                    b.get(1);
                    let surround = b.get(3) as u8;
                    b.get(3);
                    let config = b.octets();
                    if let Some(s) = self.services.get_mut(&short) {
                        s.audio = Some(Audio {
                            stream,
                            coding,
                            sbr,
                            mode,
                            rate,
                            text: has_text,
                            surround,
                            config,
                        });
                    }
                }
                12 => {
                    let short = b.get(2) as u8;
                    b.get(2);
                    let t = b.octets();
                    if let (Some(s), true) = (self.services.get_mut(&short), t.len() >= 5) {
                        s.language_code = text(&t[..3]).replace('-', "");
                        s.country = text(&t[3..5]).replace('-', "");
                    }
                }
                _ => {}
            }
        }
    }

    /// A stream's logical frame out of a multiplex frame, the higher
    /// protected part first.
    pub fn stream(&self, block: &[u8], stream: usize) -> Option<Vec<u8>> {
        let (a, b) = *self.streams.get(stream)?;
        let before_a: usize = self.streams[..stream].iter().map(|s| s.0).sum();
        let all_a: usize = self.streams.iter().map(|s| s.0).sum();
        let before_b: usize = self.streams[..stream].iter().map(|s| s.1).sum();
        let mut v = Reader(block.get(8 * before_a..8 * (before_a + a))?).octets();
        let at = 8 * (all_a + before_b);
        v.extend(Reader(block.get(at..at + 8 * b)?).octets());
        Some(v)
    }
}

/// UTF-8 as it is sent, without control characters.
fn text(t: &[u8]) -> String {
    String::from_utf8_lossy(t)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Text messages: four octets of each logical frame.
#[derive(Default)]
pub struct Texts {
    segment: Vec<u8>,
    running: bool,
    toggle: Option<bool>,
    parts: BTreeMap<u8, Vec<u8>>,
    last: Option<u8>,
}

impl Texts {
    /// The message, when it is complete (also a repeated one).
    pub fn push(&mut self, piece: [u8; 4]) -> Option<String> {
        if piece == [0xff; 4] {
            self.segment.clear();
            self.running = true;
            return None;
        }
        if !self.running {
            return None;
        }
        self.segment.extend(piece);
        let h = [self.segment[0], self.segment[1]];
        let (toggle, first, last) = (h[0] >> 7 == 1, h[0] >> 6 & 1 == 1, h[0] >> 5 & 1 == 1);
        let command = h[0] >> 4 & 1 == 1;
        let field = h[0] & 15;
        // a command to clear the display has no body
        let n = if command && field == 1 {
            2
        } else {
            2 + field as usize + 1
        };
        if self.segment.len() < n + 2 {
            return None;
        }
        self.running = false;
        let crc = u16::from_be_bytes([self.segment[n], self.segment[n + 1]]);
        if crc16(bits(&self.segment[..n])) != crc as u32 {
            return None;
        }
        if command {
            return (field == 1).then(String::new);
        }
        if self.toggle != Some(toggle) {
            self.parts.clear();
            self.last = None;
            self.toggle = Some(toggle);
        }
        let number = if first { 0 } else { h[1] >> 4 & 7 };
        self.parts.insert(number, self.segment[2..n].to_vec());
        if last {
            self.last = Some(number);
        }
        let last = self.last?;
        let whole = (0..=last)
            .map(|i| self.parts.get(&i).cloned())
            .collect::<Option<Vec<_>>>()?;
        Some(text(&whole.concat()))
    }
}

/// Audio frames out of xHE-AAC audio super frames.
#[derive(Default)]
pub struct Frames {
    /// The frame that goes on in the next super frame, if its start is
    /// known.
    open: Option<Vec<u8>>,
    /// The last octets of the last super frame's payload.
    tail: Vec<u8>,
}

impl Frames {
    /// `f(frame, whether its CRC is right)`.
    pub fn push(&mut self, s: &[u8], f: &mut dyn FnMut(&[u8], bool)) {
        if s.len() < 4 {
            return;
        }
        let count = if crc8(bits(&s[..1])) == s[1] as u32 {
            (s[0] >> 4) as usize
        } else {
            // each border says it too
            let c = (s[s.len() - 1] & 15) as usize;
            let same = |i: usize| {
                let at = s.len().checked_sub(2 * i);
                at.is_some_and(|at| at >= 2 && (s[at - 1] & 15) as usize == c)
            };
            if c < 2 || !(0..c).all(same) {
                self.open = None;
                self.tail.clear();
                return;
            }
            c
        };
        let Some(end) = s.len().checked_sub(2 * count).filter(|e| *e >= 2) else {
            self.open = None;
            return;
        };
        let payload = &s[2..end];
        let mut at = 0;
        for i in 0..count {
            let b = &s[s.len() - 2 * (i + 1)..];
            let border = (b[0] as usize) << 4 | b[1] as usize >> 4;
            let mut done = |o: Option<Vec<u8>>| {
                if let Some(o) = o.filter(|o| o.len() > 2) {
                    let (frame, crc) = o.split_at(o.len() - 2);
                    let ok = crc16(bits(frame)) == u16::from_be_bytes([crc[0], crc[1]]) as u32;
                    f(frame, ok);
                }
            };
            if border >= 0xffe {
                // it began in the last one or two octets of the one before
                let n = 0x1000 - border;
                let mut old = self.open.take();
                if let Some(o) = &mut old {
                    o.truncate(o.len().saturating_sub(n));
                }
                done(old);
                self.open =
                    (self.tail.len() >= n).then(|| self.tail[self.tail.len() - n..].to_vec());
                continue;
            }
            if border < at || border > payload.len() {
                self.open = None;
                break;
            }
            let mut old = self.open.take();
            if let Some(o) = &mut old {
                o.extend_from_slice(&payload[at..border]);
            }
            done(old);
            self.open = Some(Vec::new());
            at = border;
        }
        if let Some(o) = &mut self.open {
            o.extend_from_slice(&payload[at.min(payload.len())..]);
            if o.len() > 4096 {
                self.open = None;
            }
        }
        self.tail = payload[payload.len().saturating_sub(2)..].to_vec();
    }

    /// Something was lost in between.
    pub fn lost(&mut self) {
        self.open = None;
        self.tail.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fac(id: u32, short: u32, language: u32, kind: u32) -> Vec<u8> {
        let v =
            (id as u64) << 20 | (short as u64) << 18 | (language as u64) << 13 | (kind as u64) << 7;
        let mut b = vec![0; 20];
        b.extend((0..44).rev().map(|i| (v >> i & 1) as u8));
        b.resize(72, 0);
        b
    }

    #[test]
    fn anything_new_takes_two() {
        let mut i = Info::default();
        // two services, turn about
        i.fac(&fac(0x1001, 0, 3, 1));
        i.fac(&fac(0x1002, 1, 6, 2));
        assert!(i.services.is_empty());
        i.fac(&fac(0x1001, 0, 3, 1));
        i.fac(&fac(0x1002, 1, 6, 2));
        assert_eq!((i.services[&0].id, i.services[&1].language), (0x1001, 6));
        i.services.get_mut(&0).unwrap().label = "Name".into();
        // a chance match
        i.fac(&fac(0x1001, 0, 9, 28));
        i.fac(&fac(0x1001, 0, 3, 1));
        assert_eq!((i.services[&0].language, i.services[&0].kind), (3, 1));
        // another station
        i.fac(&fac(0x2001, 0, 3, 1));
        i.fac(&fac(0x2001, 0, 3, 1));
        assert_eq!(i.services.len(), 1);
        assert_eq!(i.services[&0].label, "");
    }
}
