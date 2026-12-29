// SPDX-License-Identifier: GPL-3.0-or-later
//! Frames to messages: JS8Call sends a message as frames in consecutive
//! periods on one frequency, the first and the last marked. As
//! `applyJs8` in the web UI (`ui/src/js8.ts`), for programs that want
//! whole messages only.

use crate::frames::Frame;
use crate::message::{self, FIRST, LAST};
use crate::submode::Submode;

/// An open message takes frames this many tone spacings away.
const NEAR_TONES: f32 = 4.0;
/// An open message is over when no frame came in this many periods.
const STALE_PERIODS: f64 = 3.0;

/// A message as heard.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub submode: Submode,
    /// Start of the first and of the last frame's period (UTC, s).
    pub first: f64,
    pub last: f64,
    /// Of the last frame: audio frequency of tone 0 (Hz), start against
    /// the nominal (s), SNR in 2500 Hz (dB).
    pub freq: f32,
    pub dt: f32,
    pub snr: f32,
    pub text: String,
    /// Its first frame, and its last, were heard.
    pub begun: bool,
    pub ended: bool,
    /// The sender, its addressee and its locator, where a frame said.
    pub from: Option<String>,
    pub to: Option<String>,
    pub grid: Option<String>,
}

impl Message {
    /// The sender's locator: a frame's, or one sent as text (`N0ABC:
    /// K1ABC GRID FN42AB`), once the message is whole.
    pub fn locator(&self) -> Option<String> {
        if self.grid.is_some() || !self.ended {
            return self.grid.clone();
        }
        let mut words = self.text.split_whitespace();
        words.find(|w| *w == "GRID")?;
        let g = words.next()?.as_bytes();
        let within = |r: std::ops::Range<usize>, last: u8| {
            g[r].iter()
                .all(|c| (b'A'..=last).contains(&c.to_ascii_uppercase()))
        };
        let ok = matches!(g.len(), 4 | 6)
            && within(0..2, b'R')
            && g[2..4].iter().all(u8::is_ascii_digit)
            && within(4..g.len(), b'X');
        ok.then(|| String::from_utf8_lossy(g).into_owned())
    }
}

/// The messages going on, on one dial frequency.
#[derive(Debug, Default)]
pub struct Joiner {
    open: Vec<Message>,
}

impl Joiner {
    /// The frames of the period from `start` (UTC, s) of `sm`; returns
    /// the messages that ended with it, or before.
    pub fn push(&mut self, sm: Submode, start: f64, frames: &[Frame]) -> Vec<Message> {
        let mut done = vec![];
        // (also when the clock stepped back)
        let stale = STALE_PERIODS * sm.period() as f64;
        let over = |m: &mut Message| m.submode == sm && (start - m.last).abs() > stale;
        done.extend(self.open.extract_if(.., over));
        for f in frames {
            let Some(u) = message::unpack(f.bits >> 3, f.kind) else {
                continue;
            };
            let near = NEAR_TONES * sm.baud();
            let at = self
                .open
                .iter()
                .position(|m| m.submode == sm && m.last < start && (m.freq - f.freq).abs() <= near);
            let mut m = match at {
                // a new message there: the old one's end wasn't heard
                Some(i) if f.kind & FIRST != 0 => {
                    done.push(self.open.swap_remove(i));
                    None
                }
                Some(i) => Some(self.open.swap_remove(i)),
                None => None,
            }
            .unwrap_or(Message {
                submode: sm,
                first: start,
                last: start,
                freq: f.freq,
                dt: f.dt,
                snr: f.snr,
                text: String::new(),
                begun: f.kind & FIRST != 0,
                ended: false,
                from: None,
                to: None,
                grid: None,
            });
            // the frames come in consecutive periods: one wasn't heard
            if start - m.last > 1.5 * sm.period() as f64 {
                m.text += "…";
            }
            (m.last, m.freq, m.dt, m.snr) = (start, f.freq, f.dt, f.snr);
            m.text += &u.text;
            m.ended = f.kind & LAST != 0;
            m.from = m.from.or(u.from);
            m.to = m.to.or(u.to);
            m.grid = m.grid.or(u.grid);
            if m.ended {
                done.push(m);
            } else {
                self.open.push(m);
            }
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data frame of old JS8Call's Huffman text " E", or a compound
    /// frame, at `freq`.
    fn frame(payload: u128, flags: u8, freq: f32) -> Frame {
        Frame {
            submode: Submode::Normal,
            freq,
            dt: 0.0,
            snr: -10.0,
            text: String::new(),
            kind: flags,
            bits: payload << 3 | flags as u128,
        }
    }

    /// " E": data (1), not compressed (0), 01 100, then a 0 and ones to
    /// the end.
    const E: u128 = (0b1001_1000 << 64) | ((1 << 64) - 1);

    #[test]
    fn frames_make_messages() {
        let mut j = Joiner::default();
        let sm = Submode::Normal;
        let p = |k: u32| 15.0 * k as f64;
        // two stations, one of them drifting a little
        let got = j.push(
            sm,
            p(1),
            &[frame(E, FIRST, 1000.0), frame(E, FIRST, 1500.0)],
        );
        assert!(got.is_empty());
        let got = j.push(sm, p(2), &[frame(E, 0, 1006.0), frame(E, LAST, 1500.0)]);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].text.as_str(), got[0].freq), (" E E", 1500.0));
        assert_eq!((got[0].first, got[0].last), (p(1), p(2)));
        assert!(got[0].begun && got[0].ended);
        // a period lost, then its last frame
        assert!(j.push(sm, p(3), &[]).is_empty());
        let got = j.push(sm, p(4), &[frame(E, LAST, 1010.0)]);
        assert_eq!(got[0].text, " E E… E");
        // begun by another message: the one before is over
        j.push(sm, p(5), &[frame(E, FIRST, 700.0)]);
        let got = j.push(sm, p(6), &[frame(E, FIRST | LAST, 700.0)]);
        assert_eq!(got.len(), 2);
        assert!(!got[0].ended && got[1].begun && got[1].ended);
        // heard from the middle, and never ended
        assert!(j.push(sm, p(7), &[frame(E, 0, 900.0)]).is_empty());
        assert!(j.push(sm, p(10), &[]).is_empty());
        let got = j.push(sm, p(11), &[]);
        assert_eq!(got.len(), 1);
        assert!(!got[0].begun && !got[0].ended);
        assert!(j.open.is_empty());
    }

    #[test]
    fn locators() {
        let mut m =
            Joiner::default().push(Submode::Normal, 15.0, &[frame(E, FIRST | LAST, 1000.0)]);
        let m = &mut m[0];
        for (text, grid) in [
            ("N0ABC: K1ABC GRID FN42", Some("FN42")),
            ("N0ABC: K1ABC GRID FN42AB \u{2662}", Some("FN42AB")),
            ("N0ABC: K1ABC GRID?", None),
            ("N0ABC: K1ABC GRID SOON", None),
            ("N0ABC: K1ABC GRID FN4", None),
            ("N0ABC: K1ABC GRID FN42\u{e9}", None),
            ("N0ABC: K1ABC GRID", None),
        ] {
            m.text = text.into();
            assert_eq!(m.locator().as_deref(), grid, "{text}");
        }
        m.text = "N0ABC: K1ABC GRID FN42".into();
        m.ended = false;
        assert_eq!(m.locator(), None);
    }

    #[test]
    fn one_frame_isnt_joined_to_another_of_its_period() {
        let mut j = Joiner::default();
        let f = [frame(E, FIRST, 1000.0), frame(E, 0, 1010.0)];
        assert!(j.push(Submode::Normal, 15.0, &f).is_empty());
        assert_eq!(j.open.len(), 2);
    }
}
