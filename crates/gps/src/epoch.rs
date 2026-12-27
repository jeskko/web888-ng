// SPDX-License-Identifier: GPL-3.0-or-later
//! A receiver's sentences grouped by second, and what they say together.
//!
//! A receiver sends its sentences for one second in a burst, a little
//! after that second's PPS edge (at 9600 baud the Web-888's ~370 bytes
//! take ~0.4 s). The burst's first line marks when the second's report
//! began; a pause on the wire (between one line's end and the next one's
//! first byte: a 70-character line alone takes 73 ms at 9600 baud) or a
//! new time label starts the next. A burst ends when
//! the next begins, and then its time label, validity and position are
//! known together ([`Epoch`]).

use crate::nmea::{Sat, Sentence};
use std::collections::BTreeMap;

/// A pause between lines this long starts a new burst (s).
pub const GAP_S: f64 = 0.08;
/// Labels before this year aren't believed (a receiver's GPS week
/// rollover, or its clock before the first fix).
pub const MIN_YEAR: i64 = 2025;

/// One second's report.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Epoch {
    /// System time of the burst's first line (s).
    pub start: f64,
    /// The UTC second it reports (Unix seconds; whole seconds only), if
    /// it has a time, a date and a believable year.
    pub utc: Option<i64>,
    /// The receiver has a fix (RMC `A`, GGA quality > 0 or GSA 2D/3D).
    pub valid: bool,
    /// GSA's mode (1 none, 2 2D, 3 3D), GGA's quality and satellites used.
    pub mode: u8,
    pub quality: u8,
    pub used: u8,
    pub hdop: Option<f64>,
    pub alt: Option<f64>,
    pub pos: Option<(f64, f64)>,
    /// Over ground (m/s).
    pub speed: Option<f64>,
}

/// Groups sentences into [`Epoch`]s and keeps the satellites in view.
#[derive(Debug, Default)]
pub struct Tracker {
    cur: Option<Epoch>,
    /// The current burst's time of day (s) and date (days), as seen.
    tod: Option<f64>,
    day: Option<i64>,
    /// The last date seen, and the time of day then (a burst without a
    /// date takes it, unless the day has turned since).
    last_day: Option<(i64, f64)>,
    /// When the last line's end arrived.
    last_line: f64,
    /// GSV cycles per system, being collected and complete.
    gsv_part: BTreeMap<&'static str, Vec<Sat>>,
    pub sats: BTreeMap<&'static str, (f64, Vec<Sat>)>,
    /// PRNs used, per system (GSA), of the current burst and the last.
    used_part: BTreeMap<&'static str, Vec<u16>>,
    pub used: BTreeMap<&'static str, Vec<u16>>,
}

impl Tracker {
    /// A sentence whose first byte arrived at system time `start` and
    /// its end at `at`; the finished epoch, if this line began the next.
    pub fn line(&mut self, start: f64, at: f64, s: &Sentence) -> Option<Epoch> {
        let gap = start - self.last_line > GAP_S;
        self.last_line = at;
        let tod = match s {
            Sentence::Rmc { time, .. }
            | Sentence::Gga { time, .. }
            | Sentence::Gll { time, .. }
            | Sentence::Zda { time, .. } => *time,
            _ => None,
        };
        let relabelled = matches!((tod, self.tod), (Some(a), Some(b)) if (a - b).abs() > 1e-3);
        let done = if gap || relabelled || self.cur.is_none() {
            let done = self.finish();
            self.cur = Some(Epoch {
                start,
                mode: 1,
                ..Default::default()
            });
            done
        } else {
            None
        };
        if tod.is_some() {
            self.tod = tod;
        }
        let e = self.cur.as_mut().unwrap();
        match s {
            Sentence::Rmc {
                valid,
                pos,
                speed,
                date,
                ..
            } => {
                e.valid |= *valid;
                e.speed = *speed;
                if *valid && pos.is_some() {
                    e.pos = *pos;
                }
                if date.is_some() {
                    self.day = *date;
                }
            }
            Sentence::Gga {
                quality,
                used,
                hdop,
                alt,
                pos,
                ..
            } => {
                e.quality = *quality;
                e.used = *used;
                e.hdop = *hdop;
                e.alt = *alt;
                if *quality > 0 {
                    e.valid = true;
                    if pos.is_some() {
                        e.pos = *pos;
                    }
                }
            }
            Sentence::Gll { valid, pos, .. } => {
                if *valid && e.pos.is_none() {
                    e.pos = *pos;
                }
            }
            Sentence::Gsa { mode, used, system } => {
                e.mode = e.mode.max(*mode);
                e.valid |= *mode >= 2;
                self.used_part
                    .entry(system.unwrap_or("any"))
                    .or_default()
                    .extend(used);
            }
            Sentence::Gsv {
                system,
                total,
                num,
                sats,
                ..
            } => {
                let part = self.gsv_part.entry(system).or_default();
                if *num <= 1 {
                    part.clear();
                }
                part.extend(sats.iter().cloned());
                if num >= total {
                    let all = std::mem::take(part);
                    // a system's several signal cycles (L1, L5): merge
                    let entry = self.sats.entry(system).or_insert((at, Vec::new()));
                    if at - entry.0 > 0.5 {
                        *entry = (at, Vec::new());
                    }
                    for s in all {
                        match entry.1.iter_mut().find(|x| x.prn == s.prn) {
                            Some(x) => {
                                if s.snr > x.snr {
                                    *x = s
                                }
                            }
                            None => entry.1.push(s),
                        }
                    }
                }
            }
            Sentence::Zda { date, .. } => {
                if date.is_some() {
                    self.day = *date;
                }
            }
            Sentence::Txt { .. } | Sentence::Other => {}
        }
        // systems not heard from for a while are out of view
        self.sats.retain(|_, (t, _)| at - *t < 10.0);
        done
    }

    /// End the current burst.
    fn finish(&mut self) -> Option<Epoch> {
        let mut e = self.cur.take()?;
        let tod = self.tod.take();
        let day = self.day.take();
        if let (Some(tod), Some(day)) = (tod, day) {
            self.last_day = Some((day, tod));
        }
        // a burst without a date: the last one's, if the day hasn't turned
        let day = day.or_else(|| {
            let (d, t) = self.last_day?;
            tod.filter(|&x| x >= t).map(|_| d)
        });
        if let (Some(tod), Some(day)) = (tod, day)
            && (tod - tod.round()).abs() < 1e-3
            && day >= crate::nmea::days_from_civil(MIN_YEAR, 1, 1)
        {
            e.utc = Some(day * 86_400 + tod.round() as i64);
        }
        self.used = std::mem::take(&mut self.used_part);
        Some(e)
    }

    /// End the burst now (the port went quiet or closed).
    pub fn flush(&mut self) -> Option<Epoch> {
        self.finish()
    }

    /// Whether the last line is old enough that its burst is over.
    pub fn quiet(&self, now: f64) -> bool {
        self.cur.is_some() && now - self.last_line > 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nmea::{parse, with_checksum};

    fn feed(t: &mut Tracker, at: f64, lines: &[String]) -> Vec<Epoch> {
        lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                let a = at + i as f64 * 0.03;
                t.line(a, a, &parse(l).unwrap())
            })
            .collect()
    }

    pub(crate) fn burst(hms: &str, dmy: &str, fix: bool) -> Vec<String> {
        let (a, q, m) = if fix { ("A", 1, 3) } else { ("V", 0, 1) };
        vec![
            with_checksum(&format!(
                "GNGGA,{hms}.000,4221.4980,N,07103.6180,W,{q},08,1.0,12.3,M,-33.0,M,,"
            )),
            with_checksum(&format!("GNGSA,A,{m},05,13,15,,,,,,,,,,1.6,0.9,1.3,1")),
            with_checksum("GPGSV,2,1,05,05,40,083,46,13,60,200,44,15,20,300,38,18,05,010,,0"),
            with_checksum("GPGSV,2,2,05,20,10,120,30,0"),
            with_checksum(&format!(
                "GNRMC,{hms}.000,{a},4221.4980,N,07103.6180,W,0.00,0.00,{dmy},,,A,V"
            )),
            with_checksum(&format!(
                "GNZDA,{hms}.000,{},{},{}{},00,00",
                &dmy[0..2],
                &dmy[2..4],
                if &dmy[4..6] >= "80" { "19" } else { "20" },
                &dmy[4..6]
            )),
        ]
    }

    #[test]
    fn bursts_become_epochs() {
        let mut t = Tracker::default();
        assert!(feed(&mut t, 100.10, &burst("101502", "021226", true)).is_empty());
        let e = feed(&mut t, 101.12, &burst("101503", "021226", true));
        assert_eq!(e.len(), 1);
        let e = &e[0];
        assert_eq!(e.start, 100.10);
        assert_eq!(e.utc, Some(20_789 * 86_400 + 36_902));
        assert!(e.valid);
        assert_eq!((e.mode, e.quality, e.used), (3, 1, 8));
        assert!(e.pos.is_some());
        let sats = &t.sats["GPS"].1;
        assert_eq!(sats.len(), 5);
        assert_eq!(t.used["GPS"], vec![5, 13, 15]);
        // the port goes quiet: the last burst ends
        assert!(t.quiet(102.0));
        let e = t.flush().unwrap();
        assert_eq!(e.utc, Some(20_789 * 86_400 + 36_903));
    }

    #[test]
    fn long_lines_at_9600_baud_are_one_burst() {
        // each line's bytes follow the last's without a pause, but a
        // 70-character line takes 73 ms to arrive: line ends 90 ms apart
        let mut t = Tracker::default();
        let mut at = 100.05;
        let mut done = Vec::new();
        for sec in ["101502", "101503"] {
            for l in burst(sec, "021226", true) {
                let end = at + 0.09;
                done.extend(t.line(at, end, &parse(&l).unwrap()));
                at = end;
            }
            at += 0.4;
        }
        assert_eq!(done.len(), 1, "{done:?}");
        assert!(done[0].valid && done[0].utc.is_some());
        assert_eq!(done[0].start, 100.05);
    }

    #[test]
    fn a_new_label_without_a_pause_is_a_new_epoch() {
        let mut t = Tracker::default();
        let mut lines = burst("101502", "021226", true);
        lines.extend(burst("101503", "021226", true));
        let e = feed(&mut t, 100.0, &lines);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].utc, Some(20_789 * 86_400 + 36_902));
    }

    #[test]
    fn no_fix_no_label_from_the_web888_capture() {
        let text = include_str!("../tests/data/web888-noantenna.nmea");
        let mut t = Tracker::default();
        let mut epochs = Vec::new();
        // ~11 lines a second, 35 ms apart
        for (i, l) in text.lines().enumerate() {
            let at = (i / 11) as f64 + (i % 11) as f64 * 0.035;
            if let Some(s) = parse(l)
                && let Some(e) = t.line(at, at, &s)
            {
                epochs.push(e);
            }
        }
        assert!(epochs.len() >= 8, "{}", epochs.len());
        for e in &epochs {
            assert!(!e.valid && e.utc.is_none() && e.pos.is_none(), "{e:?}");
        }
        assert!(t.sats.contains_key("GLONASS"));
    }

    #[test]
    fn a_receivers_clock_before_its_first_fix_isnt_believed() {
        let mut t = Tracker::default();
        feed(&mut t, 1.0, &burst("000012", "060180", false));
        let e = t.flush().unwrap();
        assert_eq!(e.utc, None);
    }

    #[test]
    fn a_burst_without_a_date_takes_the_last() {
        let mut t = Tracker::default();
        feed(&mut t, 1.0, &burst("101502", "021226", true));
        let gga =
            with_checksum("GNGGA,101503.000,4221.4980,N,07103.6180,W,1,08,1.0,12.3,M,-33.0,M,,");
        t.line(2.0, 2.0, &parse(&gga).unwrap());
        let e = t.flush().unwrap();
        assert_eq!(e.utc, Some(20_789 * 86_400 + 36_903));
        // past midnight without a date: unknown
        let gga =
            with_checksum("GNGGA,000000.000,4221.4980,N,07103.6180,W,1,08,1.0,12.3,M,-33.0,M,,");
        t.line(3.0, 3.0, &parse(&gga).unwrap());
        assert_eq!(t.flush().unwrap().utc, None);
    }
}
