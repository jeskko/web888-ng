// SPDX-License-Identifier: GPL-3.0-or-later
//! chrony told when the board's GPS stops and comes back (`[gps]
//! chrony_refid`).
//!
//! chrony keeps a refclock that has gone silent selected: with the
//! antenna unplugged it stayed `#* GPS` (reach 0, stratum 1) through
//! fresh NTP samples, and `reselect` alone only left every source waiting
//! for the silent one (second unit, 2026-12-03). So when the samples stop
//! web888d takes the refclock out of the choice (`selectopts REFID
//! +noselect`), asks for a selection now (`reselect`) and an NTP sample
//! to make one with (`burst 4/4`): chrony was on NTP and LF within
//! 10 s. When the pairs are steady again it lets the refclock back
//! (`-noselect`, `reselect`). The setting lives in chronyd only: a
//! restarted chronyd forgets it, and the first steady stretch after
//! web888d starts lets it back too (in case web888d stopped while it was
//! out).

use crate::ntpserve::chronyc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use web888_config::Config;

/// No sample to chrony for this long: the GPS is lost (chrony polls the
/// refclock every 16 s; a pulse is missed now and then).
pub const LOST: Duration = Duration::from_secs(10);
/// Steady pairs (s) before the GPS is let back.
pub const BACK_STEADY: u32 = 30;
/// A failed command is tried again after this.
const RETRY: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_secs(2);

/// What chrony is to be told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Take the refclock out: `selectopts REFID +noselect`, `reselect`,
    /// `burst 4/4`.
    Exclude,
    /// Let it back: `selectopts REFID -noselect`, `reselect`.
    Include,
}

impl Act {
    pub fn commands(self, refid: &str) -> Vec<Vec<String>> {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match self {
            Act::Exclude => vec![
                v(&["selectopts", refid, "+noselect"]),
                v(&["reselect"]),
                v(&["burst", "4/4"]),
            ],
            Act::Include => vec![v(&["selectopts", refid, "-noselect"]), v(&["reselect"])],
        }
    }
}

/// The decisions, from the samples sent and the steady count.
#[derive(Debug, Default)]
pub struct Watch {
    /// The sent count, and when it last moved.
    sent: u64,
    moved: Option<Instant>,
    /// Out of chrony's choice (as last told), and told at least once
    /// since start.
    excluded: bool,
    told: bool,
    /// A command failed: not before this again.
    hold: Option<Instant>,
}

impl Watch {
    /// What to tell chrony now, if anything.
    pub fn next(&mut self, now: Instant, sent: u64, steady: u32) -> Option<Act> {
        if sent != self.sent {
            self.sent = sent;
            self.moved = Some(now);
        }
        if self.hold.is_some_and(|h| now < h) {
            return None;
        }
        let flowing = self.moved.is_some_and(|m| now - m < LOST);
        if flowing && steady >= BACK_STEADY && (self.excluded || !self.told) {
            Some(Act::Include)
        } else if !flowing && self.moved.is_some() && !self.excluded {
            // it fed chrony once and stopped
            Some(Act::Exclude)
        } else {
            None
        }
    }

    /// The result of telling chrony `act`.
    pub fn done(&mut self, now: Instant, act: Act, ok: bool) {
        if ok {
            self.excluded = act == Act::Exclude;
            self.told = true;
            self.hold = None;
        } else {
            // The commands before the one that failed went through: after a
            // failed `Exclude` chrony may have the refclock out, so it's to
            // be let back whether or not the exclusion is tried again.
            self.told &= act != Act::Exclude;
            self.hold = Some(now + RETRY);
        }
    }

    pub fn excluded(&self) -> bool {
        self.excluded
    }
}

/// Follow the GPS status, telling chrony as [`Watch`] decides.
pub async fn run(live: watch::Receiver<Arc<Config>>, gps: Arc<Mutex<web888_gps::Status>>) {
    let mut w = Watch::default();
    let mut last_err = String::new();
    loop {
        tokio::time::sleep(POLL).await;
        let cfg = live.borrow().gps.clone();
        // (the device or socket cleared while it ran: no more samples, so
        // the refclock is taken out like a receiver gone silent)
        if cfg.chrony_refid.is_empty() {
            continue;
        }
        let (sent, steady) = {
            let s = gps.lock().unwrap();
            (s.pps.sent, s.pps.steady)
        };
        let now = Instant::now();
        let Some(act) = w.next(now, sent, steady) else {
            continue;
        };
        let refid = cfg.chrony_refid.clone();
        let r = tokio::task::spawn_blocking(move || {
            act.commands(&refid)
                .iter()
                .try_for_each(|c| chronyc(&c.iter().map(String::as_str).collect::<Vec<_>>()))
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        let was = w.excluded();
        w.done(now, act, r.is_ok());
        match r {
            Ok(()) => {
                last_err.clear();
                let s = &cfg.chrony_refid;
                match act {
                    Act::Exclude => eprintln!(
                        "gps: no samples to chrony for {} s: {s} taken out of its choice (NTP, LF)",
                        LOST.as_secs()
                    ),
                    // quiet at start when it wasn't out
                    Act::Include if was => {
                        eprintln!("gps: steady again for {BACK_STEADY} s: chrony may select {s}")
                    }
                    Act::Include => {}
                }
            }
            Err(e) if e != last_err => {
                eprintln!("gps: telling chrony: {e}");
                last_err = e;
            }
            Err(_) => {}
        }
        gps.lock().unwrap().pps.chrony_noselect = w.excluded();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t0: Instant, s: u64) -> Instant {
        t0 + Duration::from_secs(s)
    }

    #[test]
    fn commands() {
        assert_eq!(
            Act::Exclude.commands("GPS"),
            vec![
                vec!["selectopts", "GPS", "+noselect"],
                vec!["reselect"],
                vec!["burst", "4/4"]
            ]
        );
        assert_eq!(
            Act::Include.commands("GPS"),
            vec![vec!["selectopts", "GPS", "-noselect"], vec!["reselect"]]
        );
    }

    /// A run: (seconds, sent, steady) each second, the acts and when.
    fn run(w: &mut Watch, t0: Instant, steps: &[(u64, u64, u32)]) -> Vec<(u64, Act)> {
        let mut out = Vec::new();
        for &(s, sent, steady) in steps {
            if let Some(a) = w.next(at(t0, s), sent, steady) {
                w.done(at(t0, s), a, true);
                out.push((s, a));
            }
        }
        out
    }

    #[test]
    fn nothing_without_samples_ever() {
        // the remote unit: a receiver without an antenna never pairs
        let (mut w, t0) = (Watch::default(), Instant::now());
        let steps: Vec<_> = (0..120).map(|s| (s, 0, 0)).collect();
        assert!(run(&mut w, t0, &steps).is_empty());
    }

    #[test]
    fn let_back_once_after_start_then_out_and_back() {
        let (mut w, t0) = (Watch::default(), Instant::now());
        let mut steps = Vec::new();
        // fed from the start, steady climbing
        for s in 0..60 {
            steps.push((s, s, s as u32));
        }
        // antenna out at 60: nothing sent, steady 0
        for s in 60..200 {
            steps.push((s, 59, 0));
        }
        // back at 200
        for s in 200..260 {
            steps.push((s, 59 + s - 199, (s - 200) as u32));
        }
        let acts = run(&mut w, t0, &steps);
        assert_eq!(
            acts,
            vec![
                // the start's -noselect at 30 steady seconds
                (30, Act::Include),
                // 10 s after the last sample (at 59)
                (69, Act::Exclude),
                (230, Act::Include),
            ]
        );
        assert!(!w.excluded());
    }

    #[test]
    fn a_short_gap_does_nothing() {
        let (mut w, t0) = (Watch::default(), Instant::now());
        let mut steps: Vec<_> = (0..40).map(|s| (s, s, s as u32)).collect();
        // 6 s without a sample, then on
        steps.extend((40..46).map(|s| (s, 39, 0)));
        steps.extend((46..80).map(|s| (s, s, (s - 46) as u32)));
        assert_eq!(run(&mut w, t0, &steps), vec![(30, Act::Include)]);
    }

    #[test]
    fn a_failed_command_waits_a_minute() {
        let (mut w, t0) = (Watch::default(), Instant::now());
        for s in 0..30 {
            assert_eq!(w.next(at(t0, s), s, s as u32), None);
        }
        let a = w.next(at(t0, 30), 30, 30).unwrap();
        w.done(at(t0, 30), a, false);
        assert_eq!(w.next(at(t0, 31), 31, 31), None);
        assert_eq!(w.next(at(t0, 90), 90, 90), Some(Act::Include));
    }

    /// `+noselect` went through and `reselect` didn't, and the GPS is back
    /// before the retry: chrony must still hear `-noselect`.
    #[test]
    fn a_half_failed_exclusion_is_undone() {
        let (mut w, t0) = (Watch::default(), Instant::now());
        let steps: Vec<_> = (0..40).map(|s| (s, s, s as u32)).collect();
        assert_eq!(run(&mut w, t0, &steps), vec![(30, Act::Include)]);
        assert_eq!(w.next(at(t0, 49), 39, 0), Some(Act::Exclude));
        w.done(at(t0, 49), Act::Exclude, false);
        let steps: Vec<_> = (50..150).map(|s| (s, s, (s - 50) as u32)).collect();
        assert_eq!(run(&mut w, t0, &steps), vec![(109, Act::Include)]);
    }

    #[test]
    fn lost_before_ever_steady_is_still_taken_out() {
        // fed a few samples, then lost before 30 steady seconds
        let (mut w, t0) = (Watch::default(), Instant::now());
        let mut steps: Vec<_> = (0..5).map(|s| (s, s, s as u32)).collect();
        steps.extend((5..30).map(|s| (s, 4, 0)));
        assert_eq!(run(&mut w, t0, &steps), vec![(14, Act::Exclude)]);
    }
}
