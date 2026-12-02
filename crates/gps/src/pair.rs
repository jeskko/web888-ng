// SPDX-License-Identifier: GPL-3.0-or-later
//! PPS edges named by the receiver's reports.
//!
//! The kernel stamps each PPS edge with the system time (pps-gpio: the
//! interrupt's time, microseconds late at most). The edge marks the
//! start of a UTC second; which one, the receiver says in the report
//! that follows it: an epoch beginning within [`MAX_LAG_S`] after an edge
//! names that edge (the usual convention; `label_shift_s` corrects a
//! receiver that names the next second instead). Then
//! `offset = second - edge` is the system clock's error, as exact as the
//! edge's timestamp: what chrony gets ([`crate::chrony`]).
//!
//! An edge is only used once [`STEADY`] seconds in a row have paired
//! with offsets agreeing within [`AGREE_S`]: a missed or extra edge, or a
//! report out of step, then never reaches chrony.

use std::collections::VecDeque;

/// A report starting later than this after an edge isn't its (s).
pub const MAX_LAG_S: f64 = 0.95;
/// Paired seconds in a row before the offsets are used.
pub const STEADY: u32 = 3;
/// Consecutive offsets must agree this well (s; the system clock is
/// slewed at most 0.5 ms/s, so this only catches wrong pairings).
pub const AGREE_S: f64 = 0.01;

/// An edge with its UTC second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pair {
    /// The edge's system time (s).
    pub edge: f64,
    /// The UTC second it marks (Unix s).
    pub utc: i64,
    /// utc - edge (s): the system clock's error.
    pub offset: f64,
}

#[derive(Debug, Default)]
pub struct Pairer {
    edges: VecDeque<f64>,
    last: Option<Pair>,
    /// Seconds in a row paired consistently.
    pub run: u32,
    /// Labels with no edge before them, and pairs that broke a run.
    pub unpaired: u64,
    pub breaks: u64,
}

impl Pairer {
    /// A PPS edge at system time `t`.
    pub fn edge(&mut self, t: f64) {
        if self.edges.len() == 4 {
            self.edges.pop_front();
        }
        self.edges.push_back(t);
    }

    /// A report that began at system time `start`, naming UTC second
    /// `utc` (with the receiver's fix). The pair to use, if it is steady.
    pub fn label(&mut self, start: f64, utc: i64) -> Option<Pair> {
        let Some(&edge) = self
            .edges
            .iter()
            .rev()
            .find(|&&e| start > e && start - e <= MAX_LAG_S)
        else {
            self.unpaired += 1;
            self.run = 0;
            return None;
        };
        if self.last.is_some_and(|l| l.edge == edge) {
            // two reports after one edge (a missed pulse): neither is sure
            self.run = 0;
            self.breaks += 1;
            return None;
        }
        let p = Pair {
            edge,
            utc,
            offset: utc as f64 - edge,
        };
        let follows = self.last.is_some_and(|l| {
            p.utc == l.utc + 1
                && (p.edge - l.edge - 1.0).abs() < AGREE_S
                && (p.offset - l.offset).abs() < AGREE_S
        });
        if follows {
            self.run += 1;
        } else {
            if self.run > 0 {
                self.breaks += 1;
            }
            self.run = 1;
        }
        self.last = Some(p);
        (self.run >= STEADY).then_some(p)
    }

    /// The fix was lost: start over.
    pub fn reset(&mut self) {
        self.run = 0;
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_796_210_000;

    /// A system clock `err` s behind UTC: an edge for UTC second u is
    /// stamped at u - err, its report starts `lag` later.
    fn second(p: &mut Pairer, u: i64, err: f64, lag: f64) -> Option<Pair> {
        let e = u as f64 - err;
        p.edge(e);
        p.label(e + lag, u)
    }

    #[test]
    fn steady_seconds_pair() {
        let mut p = Pairer::default();
        let got: Vec<_> = (0..5)
            .map(|i| second(&mut p, T0 + i, 0.000_25, 0.12))
            .collect();
        assert!(got[0].is_none() && got[1].is_none());
        let q = got[2].unwrap();
        assert_eq!(q.utc, T0 + 2);
        // f64 at 1.8e9 s: ~0.2 µs resolution
        assert!((q.offset - 0.000_25).abs() < 1e-6, "{}", q.offset);
        assert!(got[4].is_some());
    }

    #[test]
    fn a_clock_far_off_pairs_too() {
        // a board started without network: its clock days behind
        let mut p = Pairer::default();
        let got: Vec<_> = (0..4)
            .map(|i| second(&mut p, T0 + i, 3e5 + 0.4, 0.3))
            .collect();
        let q = got[3].unwrap();
        assert!((q.offset - (3e5 + 0.4)).abs() < 1e-6);
    }

    #[test]
    fn a_missed_edge_breaks_the_run() {
        let mut p = Pairer::default();
        for i in 0..4 {
            second(&mut p, T0 + i, 0.0, 0.1);
        }
        // the edge of T0+4 missed: its report finds T0+3's edge too old
        assert!(p.label((T0 + 4) as f64 + 0.1, T0 + 4).is_none());
        assert_eq!(p.unpaired, 1);
        // then it takes STEADY seconds again
        assert!(second(&mut p, T0 + 5, 0.0, 0.1).is_none());
        assert!(second(&mut p, T0 + 6, 0.0, 0.1).is_none());
        assert!(second(&mut p, T0 + 7, 0.0, 0.1).is_some());
    }

    #[test]
    fn a_report_slower_than_a_second_is_left() {
        let mut p = Pairer::default();
        for i in 0..5 {
            assert!(second(&mut p, T0 + i, 0.0, 0.97).is_none());
        }
    }

    #[test]
    fn a_label_out_of_step_breaks_the_run() {
        let mut p = Pairer::default();
        for i in 0..4 {
            second(&mut p, T0 + i, 0.0, 0.1);
        }
        // the receiver names a second twice (a glitch): not used
        let e = (T0 + 4) as f64;
        p.edge(e);
        assert!(p.label(e + 0.1, T0 + 3).is_none());
        assert!(p.breaks >= 1);
    }
}
