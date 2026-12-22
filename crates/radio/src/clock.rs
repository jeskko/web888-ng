// SPDX-License-Identifier: GPL-3.0-or-later
//! ADC clock estimate from GPS PPS periods (design §8).
//!
//! Each PPS period is the number of ADC clocks between two PPS edges. The
//! estimate is the trimmed mean of the last `WINDOW` plausible periods.
//! Periods far from nominal are rejected (missing or extra edges, no GPS
//! lock), as are outliers far from the current estimate. A new rate is
//! reported only when it moved by more than `retune_ppb`, so channels are
//! retuned rarely.
//!
//! Without a PPS, another reference may set the rate (`reference`: the
//! time-code stations' carriers); a PPS seen within `PPS_HOLD` wins.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const WINDOW: usize = 16;
/// A PPS period accepted this recently: the PPS sets the rate.
pub const PPS_HOLD: Duration = Duration::from_secs(30);

/// What set the rate in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockSource {
    Nominal,
    Pps,
    /// Another reference (`AdcClock::reference`).
    Reference,
}

pub struct AdcClock {
    nominal: f64,
    /// Accept periods within this many ppm of nominal.
    max_ppm: f64,
    /// Once settled, reject periods further than this from the estimate.
    outlier_ppm: f64,
    retune_ppb: f64,
    window: VecDeque<u32>,
    applied: f64,
    rejected: u64,
    source: ClockSource,
    /// When a period was last accepted.
    last_pps: Option<Instant>,
}

impl AdcClock {
    pub fn new(nominal: f64) -> Self {
        AdcClock {
            nominal,
            max_ppm: 100.0,
            outlier_ppm: 2.0,
            retune_ppb: 20.0,
            window: VecDeque::with_capacity(WINDOW),
            applied: nominal,
            rejected: 0,
            source: ClockSource::Nominal,
            last_pps: None,
        }
    }

    pub fn source(&self) -> ClockSource {
        self.source
    }

    /// A reference's measure of the clock's error (ppm, + fast), or none
    /// (it's withdrawn). Returns the new rate when it should be applied:
    /// never while a PPS sets it; at its withdrawal, back to nominal if
    /// it had set the rate (else the rate in use is kept).
    pub fn reference(&mut self, ppm: Option<f64>, now: Instant) -> Option<f64> {
        if self
            .last_pps
            .is_some_and(|t| now.saturating_duration_since(t) < PPS_HOLD)
        {
            return None;
        }
        let hz = match ppm {
            Some(p) if p.abs() <= self.max_ppm => self.nominal * (1.0 + p * 1e-6),
            Some(_) => return None,
            None if self.source == ClockSource::Reference => self.nominal,
            None => return None,
        };
        let src = if ppm.is_some() {
            ClockSource::Reference
        } else {
            ClockSource::Nominal
        };
        let moved = ((hz - self.applied) / self.applied).abs() > self.retune_ppb * 1e-9;
        // a small move keeps the rate, but the reference has it now
        self.source = src;
        if moved {
            self.applied = hz;
            Some(hz)
        } else {
            None
        }
    }

    /// Rate currently in use for NCO words.
    pub fn applied(&self) -> f64 {
        self.applied
    }

    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    /// Current estimate (trimmed mean), if there are enough periods.
    pub fn estimate(&self) -> Option<f64> {
        if self.window.len() < 4 {
            return None;
        }
        let mut v: Vec<u32> = self.window.iter().copied().collect();
        v.sort_unstable();
        let k = v.len() / 4;
        let mid = &v[k..v.len() - k];
        Some(mid.iter().map(|&x| x as f64).sum::<f64>() / mid.len() as f64)
    }

    /// The clock itself was moved (its PLL trimmed): the periods so far
    /// say nothing about it now, and kept, they would have every new one
    /// rejected as an outlier. The rate in use stays until the next
    /// estimate, a few periods on.
    pub fn stepped(&mut self) {
        self.window.clear();
    }

    /// Feed one PPS period. Returns the new rate when it should be applied.
    pub fn on_pps(&mut self, period: u32) -> Option<f64> {
        self.on_pps_at(period, Instant::now())
    }

    /// `on_pps` with the time it came.
    pub fn on_pps_at(&mut self, period: u32, now: Instant) -> Option<f64> {
        let p = period as f64;
        if ((p - self.nominal) / self.nominal).abs() > self.max_ppm * 1e-6 {
            self.rejected += 1;
            return None;
        }
        if let Some(est) = self.estimate()
            && self.window.len() >= 8
            && ((p - est) / est).abs() > self.outlier_ppm * 1e-6
        {
            self.rejected += 1;
            return None;
        }
        if self.window.len() == WINDOW {
            self.window.pop_front();
        }
        self.window.push_back(period);
        self.last_pps = Some(now);
        let est = self.estimate()?;
        // the first estimate takes over from another reference whatever
        // the difference
        let taken = self.source == ClockSource::Reference;
        self.source = ClockSource::Pps;
        if taken || ((est - self.applied) / self.applied).abs() > self.retune_ppb * 1e-9 {
            self.applied = est;
            Some(est)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOM: f64 = 122_880_000.0;

    #[test]
    fn converges_with_jitter_and_rejects_bad_periods() {
        let truth = NOM * (1.0 + 2.5e-6); // 122 880 307.2
        let mut c = AdcClock::new(NOM);
        let mut applied = Vec::new();
        for k in 0..40u32 {
            // integer periods dither around the true value
            let p = if k % 5 == 0 {
                truth.ceil()
            } else {
                truth.floor()
            } as u32;
            if let Some(r) = c.on_pps(p) {
                applied.push(r);
            }
            if k == 20 {
                assert_eq!(c.on_pps(NOM as u32 * 2), None); // missed edge
                assert_eq!(c.on_pps(p + 5000), None); // glitch, 40 ppm
            }
        }
        assert_eq!(c.rejected(), 2);
        let est = c.estimate().unwrap();
        assert!(((est - truth) / truth).abs() < 2e-9, "{est} vs {truth}");
        // applied once early (2.5 ppm away), then only small moves
        assert!(!applied.is_empty() && applied.len() < 5, "{applied:?}");
        assert!(((c.applied() - truth) / truth).abs() < 25e-9);
    }

    /// An oscillator 5 ppm off, trimmed to nominal: the new rate is in use
    /// within a few periods (without `stepped`, never).
    #[test]
    fn follows_a_trim_of_the_clock() {
        let mut c = AdcClock::new(NOM);
        let off = (NOM * (1.0 + 5e-6)).round() as u32;
        for _ in 0..30 {
            c.on_pps(off);
        }
        assert_eq!(c.applied(), off as f64);
        c.stepped();
        // the period the trim fell into is part old, part new
        c.on_pps((NOM * (1.0 + 2.6e-6)) as u32);
        for _ in 0..6 {
            c.on_pps(NOM as u32);
        }
        assert!((c.applied() / NOM - 1.0).abs() < 25e-9, "{}", c.applied());
        assert_eq!(c.rejected(), 0);
    }

    #[test]
    fn needs_a_few_periods() {
        let mut c = AdcClock::new(NOM);
        for _ in 0..3 {
            assert_eq!(c.on_pps(NOM as u32 + 300), None);
        }
        assert!(c.on_pps(NOM as u32 + 300).is_some());
    }

    /// A reference sets the rate without a PPS, a PPS takes over and
    /// holds it for `PPS_HOLD` after its last period; withdrawn, the
    /// reference's rate goes back to nominal, but not the PPS's.
    #[test]
    fn reference_without_pps() {
        let t0 = Instant::now();
        let mut c = AdcClock::new(NOM);
        let hz = c.reference(Some(-0.35), t0).unwrap();
        assert!((hz / NOM - 1.0 + 0.35e-6).abs() < 1e-12);
        assert_eq!(c.source(), ClockSource::Reference);
        // a few ppb: kept
        assert_eq!(c.reference(Some(-0.352), t0), None);
        assert_eq!(c.reference(Some(500.0), t0), None);
        // withdrawn: nominal
        assert_eq!(c.reference(None, t0), Some(NOM));
        assert_eq!(c.source(), ClockSource::Nominal);
        assert_eq!(c.reference(None, t0), None);
        // the PPS's first estimate takes over, even 10 ppb from the
        // reference's
        c.reference(Some(2.0), t0).unwrap();
        let p = (NOM * (1.0 + 2.01e-6)).round() as u32;
        let mut got = None;
        for k in 0..4 {
            got = c.on_pps_at(p, t0 + Duration::from_secs(k));
        }
        assert_eq!(got, Some(p as f64));
        assert_eq!(c.source(), ClockSource::Pps);
        let last = t0 + Duration::from_secs(3);
        assert_eq!(c.reference(Some(-1.0), last + PPS_HOLD / 2), None);
        assert_eq!(c.reference(None, last + PPS_HOLD * 2), None);
        assert_eq!(c.applied(), p as f64);
        // the PPS gone: the reference again
        assert!(c.reference(Some(-1.0), last + PPS_HOLD * 2).is_some());
        assert_eq!(c.source(), ClockSource::Reference);
    }
}
