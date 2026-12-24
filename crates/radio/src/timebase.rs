// SPDX-License-Identifier: GPL-3.0-or-later
//! The RX stream's sample counter to UTC (`doc/api.md` §8.5).
//!
//! The hardware numbers its frames but doesn't timestamp them. Each block
//! is read at a host clock time, late by the transfer and scheduling
//! delay; the least late block of each second is the best estimate of
//! when its frames were made. A line fitted through those minima over the
//! last minutes gives every frame a UTC time, without the reads' jitter,
//! and its slope the stream's real rate against the host clock (the ADC
//! clock's error, measured against whatever disciplines the host clock).
//!
//! What the host clock is worth comes from outside ([`Timebase::set_system`]:
//! the kernel's synchronisation state). Left without a reference the clock
//! carries on (`holdover`) and the uncertainty grows.
//!
//! With GPS the FPGA latches each stream's position at every PPS edge
//! ([`Timebase::anchor`]): frames then get their time from a line through
//! those (frame, UTC) points instead, to the stream's delay (`gps`), while
//! they keep coming.

use std::collections::VecDeque;

/// Where the time comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// GPS PPS edges, the stream's position latched at each.
    Gps,
    /// The host clock, synchronised (NTP, or chrony with any source).
    Ntp,
    /// It was, and isn't now: carried on by the local oscillators.
    Holdover,
    /// Never synchronised since the start.
    None,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Gps => "gps",
            Source::Ntp => "ntp",
            Source::Holdover => "holdover",
            Source::None => "none",
        }
    }
}

/// What the timebase says of itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeInfo {
    pub source: Source,
    /// One standard uncertainty of a sample's UTC (s).
    pub uncertainty: f64,
    /// The stream's rate against the host clock, ppm from nominal (the
    /// ADC clock's error when the host clock is good); none until the
    /// fit spans a minute.
    pub adc_ppm: Option<f64>,
}

/// Frames per bucket: about a second's.
fn bucket_frames(rate: f64) -> u64 {
    rate.round().max(1.0) as u64
}

/// Buckets kept: ten minutes.
const KEEP: usize = 600;
/// The fit's points before it is used.
const MIN_POINTS: usize = 5;
/// A jump of the offset beyond this is a new time base (the host clock
/// stepped, the stream restarted).
const JUMP_S: f64 = 0.5;
/// The transfer's least delay isn't known: until a time-code station or
/// GPS measures it, this much uncertainty is allowed for it (s).
const LATENCY_ALLOWANCE: f64 = 1e-3;
/// The host clock's error when its daemon doesn't say (s): an NTP
/// client over the internet is typically within a few ms.
const UNREPORTED: f64 = 5e-3;
/// Holdover: how fast the uncertainty grows (the oscillator's drift
/// against the last reference, s/s; ~ the host clock's unsteered
/// stability).
const HOLDOVER_RATE: f64 = 1e-6;
/// GPS anchors kept: ten minutes' (one a second).
const KEEP_ANCHORS: usize = 600;
/// Without an anchor for this long (host s), back to the host clock.
const GPS_STALE_S: f64 = 10.0;
/// An anchor this far from the synchronised host clock's time names the
/// wrong second: refused.
const ANCHOR_AGREE_S: f64 = 0.2;
/// An anchor this far off the anchors' line starts a new one.
const ANCHOR_JUMP_S: f64 = 1e-3;

#[derive(Clone, Copy, Debug)]
struct Fit {
    /// resid(frame) = a + b * (frame - f_ref)
    f_ref: f64,
    a: f64,
    b: f64,
    sigma: f64,
    span: f64,
}

#[derive(Debug, Default)]
pub struct Timebase {
    /// Nominal frames per second (0: none seen yet).
    nominal: f64,
    /// The current bucket: its number and least (frame, offset).
    cur: Option<(u64, f64, f64)>,
    /// Finished buckets' least (frame, offset): offset = arrival - frame / nominal.
    pts: VecDeque<(f64, f64)>,
    fit: Option<Fit>,
    /// The least offset seen since the last reset (before the fit).
    least: Option<f64>,
    synced: bool,
    ever_synced: bool,
    /// The host clock's estimated error when synchronised (s).
    esterror: f64,
    /// Host time when the reference was last good (s).
    last_sync: f64,
    /// Host time of the last block.
    now: f64,
    /// GPS: (frame, offset) at PPS edges (offset = UTC - frame / nominal),
    /// the newest last, and the line through them.
    anchors: VecDeque<(f64, f64)>,
    gps: Option<Fit>,
    /// Host time of the newest anchor.
    anchored_at: f64,
    /// What the stream's delay may still be off by (s).
    anchor_allowance: f64,
    /// Anchors refused: they disagreed with the synchronised host clock.
    pub refused: u64,
}

impl Timebase {
    /// A block ending at frame `end` (frames numbered since the stream
    /// started, at `nominal` per second) was read at host time `now` (less
    /// the stream's delay): its last frame, `end - 1`, is that old at
    /// least, as with [`Timebase::anchor`]'s positions.
    pub fn observe(&mut self, end: u64, now: f64, nominal: f64) {
        if nominal <= 0.0 || now <= 0.0 {
            return;
        }
        if self.nominal == 0.0 || (nominal / self.nominal - 1.0).abs() > 1e-3 {
            self.reset(nominal);
        }
        self.now = now;
        let f = end as f64 - 1.0;
        let o = now - f / self.nominal;
        // earlier than the clock allows (it stepped back, or the frames
        // restarted from a later point): a new time base
        if self.offset_at(f).is_some_and(|p| o < p - JUMP_S) {
            self.reset(nominal);
        }
        let k = end / bucket_frames(self.nominal);
        match &mut self.cur {
            Some((b, bf, bo)) if *b == k => {
                if o < *bo {
                    *bf = f;
                    *bo = o;
                }
            }
            _ => {
                if let Some((_, bf, bo)) = self.cur.take() {
                    // a whole second late: the clock stepped forward, or
                    // the frames restarted from 0
                    if self.offset_at(bf).is_some_and(|p| bo > p + JUMP_S) {
                        self.reset(nominal);
                    }
                    self.least = Some(self.least.map_or(bo, |l| l.min(bo)));
                    self.pts.push_back((bf, bo));
                    while self.pts.len() > KEEP {
                        self.pts.pop_front();
                    }
                    self.refit();
                }
                self.cur = Some((k, f, o));
            }
        }
    }

    fn reset(&mut self, nominal: f64) {
        self.nominal = nominal;
        self.cur = None;
        self.pts.clear();
        self.fit = None;
        self.least = None;
        self.anchors.clear();
        self.gps = None;
    }

    /// A GPS PPS edge: frame `frame` (fractional, the stream's delay taken
    /// off) was at UTC `utc`, seen at host time `now`; `allowance` (s) is
    /// what that delay may still be off by. Refused (false) before any
    /// block, and when the host clock, synchronised, puts the frame at
    /// another second (a mislabelled edge).
    pub fn anchor(&mut self, frame: f64, utc: f64, now: f64, allowance: f64) -> bool {
        if self.nominal == 0.0 {
            return false;
        }
        if self.synced
            && self
                .offset_at(frame)
                .is_some_and(|o| (o + frame / self.nominal - utc).abs() > ANCHOR_AGREE_S)
        {
            self.refused += 1;
            return false;
        }
        let o = utc - frame / self.nominal;
        // the stream restarted (frames from 0 again), or the line broke
        // (an edge missed and the next mislabelled, a stream glitch)
        if self.anchors.back().is_some_and(|&(f, _)| frame <= f)
            || self
                .gps_offset_at(frame)
                .is_some_and(|p| (o - p).abs() > ANCHOR_JUMP_S)
        {
            self.anchors.clear();
        }
        self.anchors.push_back((frame, o));
        while self.anchors.len() > KEEP_ANCHORS {
            self.anchors.pop_front();
        }
        self.anchored_at = now;
        self.anchor_allowance = allowance;
        self.refit_gps();
        true
    }

    /// The ADC clock's own frequency stepped (the clock chip retrimmed):
    /// the anchors' line starts over from the next edge, as one straight
    /// line through ten minutes on both sides of a step would bend by
    /// microseconds (0.26 ppm: ~20 µs). Until then the last line holds.
    pub fn restart_gps(&mut self) {
        self.anchors.clear();
    }

    /// The line through the anchors; through one, the host clock's slope.
    fn refit_gps(&mut self) {
        let Some(&(f_ref, o_ref)) = self.anchors.back() else {
            self.gps = None;
            return;
        };
        let p: Vec<(f64, f64)> = self
            .anchors
            .iter()
            .map(|&(f, o)| (f - f_ref, o - o_ref))
            .collect();
        let (a, b) = match line(&p) {
            Some((a, b)) if p.len() >= 2 => (a + o_ref, b),
            _ => (o_ref, self.fit.map_or(0.0, |f| f.b)),
        };
        let sigma = if p.len() > 2 {
            let ss: f64 = p
                .iter()
                .map(|&(x, y)| y + o_ref - (a + b * x))
                .map(|r| r * r)
                .sum();
            (ss / (p.len() - 2) as f64).sqrt()
        } else {
            0.0
        };
        self.gps = Some(Fit {
            f_ref,
            a,
            b,
            sigma,
            span: -p[0].0,
        });
    }

    fn gps_offset_at(&self, f: f64) -> Option<f64> {
        self.gps.map(|g| g.a + g.b * (f - g.f_ref))
    }

    /// While the time comes from GPS: seconds since the newest anchor
    /// (by the last block's host time).
    pub fn gps_age(&self) -> Option<f64> {
        self.gps_now()
            .map(|_| (self.now - self.anchored_at).max(0.0))
    }

    /// The anchors' line, while they keep coming.
    fn gps_now(&self) -> Option<Fit> {
        self.gps
            .filter(|_| (self.now - self.anchored_at).abs() <= GPS_STALE_S)
    }

    /// Least squares through the buckets' minima; then again without the
    /// ones well above the line (buckets whose every block was late).
    fn refit(&mut self) {
        if self.pts.len() < MIN_POINTS {
            self.fit = None;
            return;
        }
        let f_ref = self.pts.back().map_or(0.0, |p| p.0);
        let mut use_: Vec<(f64, f64)> = self.pts.iter().map(|&(f, o)| (f - f_ref, o)).collect();
        let mut fit = None;
        for _ in 0..2 {
            let Some((a, b)) = line(&use_) else { return };
            let r: Vec<f64> = use_.iter().map(|&(x, y)| y - (a + b * x)).collect();
            let mut s: Vec<f64> = r.iter().map(|v| v.abs()).collect();
            s.sort_by(f64::total_cmp);
            let mad = s[s.len() / 2].max(1e-6);
            let sigma = (r.iter().map(|v| v * v).sum::<f64>() / r.len() as f64).sqrt();
            let span = (use_.last().map_or(0.0, |p| p.0) - use_.first().map_or(0.0, |p| p.0)).abs();
            fit = Some(Fit {
                f_ref,
                a,
                b,
                sigma,
                span,
            });
            let keep: Vec<(f64, f64)> = use_
                .iter()
                .zip(&r)
                .filter(|&(_, &v)| v < 3.0 * 1.4826 * mad)
                .map(|(&p, _)| p)
                .collect();
            if keep.len() < MIN_POINTS || keep.len() == use_.len() {
                break;
            }
            use_ = keep;
        }
        self.fit = fit;
    }

    /// The offset (UTC - frame / nominal) at frame `f`.
    fn offset_at(&self, f: f64) -> Option<f64> {
        match self.fit {
            Some(t) => Some(t.a + t.b * (f - t.f_ref)),
            None => match (self.least, self.cur.map(|c| c.2)) {
                (Some(l), Some(c)) => Some(l.min(c)),
                (l, c) => l.or(c),
            },
        }
    }

    /// UTC (s) of frame `frame` (fractional: a point between frames).
    pub fn utc(&self, frame: f64) -> Option<f64> {
        if self.nominal == 0.0 {
            return None;
        }
        if let Some(g) = self.gps_now() {
            return Some(g.a + g.b * (frame - g.f_ref) + frame / self.nominal);
        }
        self.offset_at(frame).map(|o| o + frame / self.nominal)
    }

    /// The host clock lately, as one point (frame, host time): the last
    /// `n` seconds' least-late reads, each moved to their mean frame with
    /// the stream taken to run at `rate` frames per second of true time
    /// (a reference's rate, not the host clock's). For measuring the host
    /// clock while something steers it: [`Timebase::utc`]'s fit spans
    /// minutes, so against a clock being slewed it lags by minutes, and a
    /// loop closed over it oscillates (the LF-only chrony trial of
    /// 2026-11-20). The point is as old as the reads' middle.
    pub fn recent(&self, n: usize, rate: f64) -> Option<(f64, f64)> {
        let n = n.max(MIN_POINTS);
        if self.nominal == 0.0 || rate <= 0.0 || self.pts.len() < MIN_POINTS {
            return None;
        }
        let p: Vec<(f64, f64)> = self
            .pts
            .iter()
            .rev()
            .take(n)
            .map(|&(f, o)| (f, o + f / self.nominal))
            .collect();
        let fa = p.iter().map(|x| x.0).sum::<f64>() / p.len() as f64;
        let mut h: Vec<f64> = p.iter().map(|&(f, t)| t + (fa - f) / rate).collect();
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        // as the fit: again without the reads well above the rest
        for _ in 0..2 {
            let m = mean(&h);
            let mut s: Vec<f64> = h.iter().map(|v| (v - m).abs()).collect();
            s.sort_by(f64::total_cmp);
            let mad = s[s.len() / 2].max(1e-6);
            let keep: Vec<f64> = h
                .iter()
                .copied()
                .filter(|v| v - m < 3.0 * 1.4826 * mad)
                .collect();
            if keep.len() < MIN_POINTS || keep.len() == h.len() {
                break;
            }
            h = keep;
        }
        Some((fa, mean(&h)))
    }

    /// How much later (s) the host clock saw the last seconds' frames than
    /// GPS dates them: with the host clock right, the reads' own delay and
    /// what the stream's stated delay is off by.
    pub fn read_late(&self, n: usize) -> Option<f64> {
        let g = self.gps_now()?;
        let rate = 1.0 / (1.0 / self.nominal + g.b);
        let (f, host) = self.recent(n, rate)?;
        Some(host - (g.a + g.b * (f - g.f_ref) + f / self.nominal))
    }

    /// The stream's frames per second by the host clock.
    pub fn rate(&self) -> Option<f64> {
        if self.nominal == 0.0 {
            return None;
        }
        Some(match self.fit {
            Some(t) => 1.0 / (1.0 / self.nominal + t.b),
            None => self.nominal,
        })
    }

    /// The host clock's state: synchronised or not, and its estimated
    /// error (s), at host time `now`.
    pub fn set_system(&mut self, synced: bool, esterror: f64, now: f64) {
        self.synced = synced;
        if synced {
            self.ever_synced = true;
            // timesyncd leaves it at 0: not "exact", just not said
            self.esterror = if esterror > 0.0 { esterror } else { UNREPORTED };
            self.last_sync = now;
        }
    }

    pub fn info(&self) -> TimeInfo {
        if let Some(g) = self.gps_now() {
            let a = self.anchor_allowance;
            return TimeInfo {
                source: Source::Gps,
                uncertainty: (a * a + g.sigma * g.sigma).sqrt(),
                // against UTC itself: the ADC clock's error
                adc_ppm: (g.span >= 60.0 * self.nominal)
                    .then_some((1.0 / (1.0 + g.b * self.nominal) - 1.0) * 1e6),
            };
        }
        let fit_sigma = self.fit.map_or(LATENCY_ALLOWANCE, |f| f.sigma);
        let (source, clock) = if self.synced {
            (Source::Ntp, self.esterror)
        } else if self.ever_synced {
            let since = (self.now - self.last_sync).max(0.0);
            (Source::Holdover, self.esterror + HOLDOVER_RATE * since)
        } else {
            (Source::None, f64::INFINITY)
        };
        let uncertainty =
            (clock * clock + fit_sigma * fit_sigma + LATENCY_ALLOWANCE * LATENCY_ALLOWANCE).sqrt();
        // a slope over less than a minute says little
        let adc_ppm = self
            .fit
            .filter(|f| f.span >= 60.0 * self.nominal)
            .and_then(|_| self.rate())
            .map(|r| (r / self.nominal - 1.0) * 1e6);
        TimeInfo {
            source,
            uncertainty,
            adc_ppm,
        }
    }
}

/// Least-squares line y = a + b x.
fn line(p: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = p.len() as f64;
    let (sx, sy) = p.iter().fold((0.0, 0.0), |s, &(x, y)| (s.0 + x, s.1 + y));
    let (mx, my) = (sx / n, sy / n);
    let (sxx, sxy) = p.iter().fold((0.0, 0.0), |s, &(x, y)| {
        (s.0 + (x - mx) * (x - mx), s.1 + (x - mx) * (y - my))
    });
    if sxx <= 0.0 {
        return None;
    }
    let b = sxy / sxx;
    Some((my - b * mx, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Blocks of 256 frames from a stream `ppm` off nominal, read late by
    /// 0.2-5 ms (a few blocks much later), host clock from `t0`.
    fn feed(tb: &mut Timebase, t0: f64, ppm: f64, secs: f64) {
        let nominal = 48_000.0;
        let real = nominal * (1.0 + ppm * 1e-6);
        let mut end = 0u64;
        let mut k = 0u64;
        while (end as f64) < secs * real {
            end += 256;
            k += 1;
            // deterministic "random" lateness
            let late = 0.0002
                + 0.0048 * ((k * 7919 % 1000) as f64 / 1000.0)
                + if k.is_multiple_of(97) { 0.05 } else { 0.0 };
            tb.observe(end, t0 + end as f64 / real + late, nominal);
        }
    }

    #[test]
    fn frames_get_their_time_and_the_rate_its_error() {
        let mut tb = Timebase::default();
        assert_eq!(tb.utc(0.0), None);
        let t0 = 1.8e9;
        feed(&mut tb, t0, 0.31, 300.0);
        let real = 48_000.0 * (1.0 + 0.31e-6);
        // the least lateness (0.2 ms) is what remains
        for f in [0.0, 1e6, 1.4e7] {
            let want = t0 + f / real + 0.0002;
            let got = tb.utc(f).unwrap();
            assert!(
                (got - want).abs() < 50e-6,
                "frame {f}: {} us",
                (got - want) * 1e6
            );
        }
        let i = tb.info();
        assert_eq!(i.source, Source::None);
        assert!((i.adc_ppm.unwrap() - 0.31).abs() < 0.05, "{:?}", i.adc_ppm);
        tb.set_system(true, 0.002, t0 + 300.0);
        assert_eq!(tb.info().source, Source::Ntp);
        let i = tb.info();
        assert_eq!(i.source, Source::Ntp);
        assert!(
            i.uncertainty > 0.002 && i.uncertainty < 0.003,
            "{}",
            i.uncertainty
        );
        // unsynchronised later: holdover, growing
        tb.set_system(false, 0.0, t0 + 300.0);
        feed(&mut tb, t0, 0.31, 1300.0);
        let i = tb.info();
        assert_eq!(i.source, Source::Holdover);
        assert!(i.uncertainty > 0.002 + 0.9e-3, "{}", i.uncertainty);
    }

    #[test]
    fn a_stepped_clock_or_a_restarted_stream_starts_over() {
        let mut tb = Timebase::default();
        feed(&mut tb, 1.8e9, 0.0, 30.0);
        assert!(tb.fit.is_some());
        // the stream restarts: frame numbers from 0 again, an hour later
        feed(&mut tb, 1.8e9 + 3600.0, 0.0, 10.0);
        let got = tb.utc(0.0).unwrap();
        assert!(
            (got - (1.8e9 + 3600.0 + 0.0002)).abs() < 1e-3,
            "{}",
            got - 1.8e9
        );
        // the host clock steps back a minute
        feed(&mut tb, 1.8e9 + 3540.0, 0.0, 10.0);
        let got = tb.utc(0.0).unwrap();
        assert!(
            (got - (1.8e9 + 3540.0 + 0.0002)).abs() < 1e-3,
            "{}",
            got - 1.8e9
        );
        // another nominal rate: a new stream
        tb.observe(256, 1.9e9, 24_000.0);
        assert_eq!(tb.pts.len(), 0);
    }

    /// A stream 0.31 ppm fast read through a host clock 3 ms off, a GPS
    /// edge anchored each second: `secs` of it (no anchors after
    /// `gps_until`); returns the last frame.
    fn feed_gps(tb: &mut Timebase, secs: f64, gps_until: f64) -> u64 {
        let (nominal, t0) = (48_000.0, 1.8e9);
        let real = nominal * (1.0 + 0.31e-6);
        let (mut end, mut edge) = (0u64, 1.0);
        while (end as f64) < secs * real {
            end += 256;
            let t = end as f64 / real;
            tb.observe(end, t0 + t + 0.003 + 0.0005, nominal);
            if t >= edge {
                if edge <= gps_until {
                    assert!(tb.anchor(edge * real, t0 + edge, t0 + t + 0.003, 10e-6));
                }
                edge += 1.0;
            }
        }
        end
    }

    #[test]
    fn gps_edges_time_the_frames_to_the_microsecond() {
        let mut tb = Timebase::default();
        tb.set_system(true, 0.002, 1.8e9);
        let end = feed_gps(&mut tb, 120.0, f64::INFINITY);
        let real = 48_000.0 * (1.0 + 0.31e-6);
        let i = tb.info();
        assert_eq!(i.source, Source::Gps);
        assert!(i.uncertainty < 11e-6, "{}", i.uncertainty);
        assert!((i.adc_ppm.unwrap() - 0.31).abs() < 0.01, "{:?}", i.adc_ppm);
        for f in [1e6, 5e6, end as f64] {
            let err = tb.utc(f).unwrap() - (1.8e9 + f / real);
            assert!(err.abs() < 1e-6, "frame {f}: {} us", err * 1e6);
        }
        // a second named wrong: the synchronised host clock refuses it
        let f = end as f64;
        assert!(!tb.anchor(f, 1.8e9 + f / real + 1.0, 1.8e9 + 120.0, 10e-6));
        assert_eq!(tb.refused, 1);
        assert_eq!(tb.info().source, Source::Gps);
    }

    /// A stream whose rate steps from -0.26 ppm to 0 at `step` s (the ADC
    /// clock disciplined), GPS edges throughout; `restart` at the step.
    /// The largest error of the frames' times over the last minute.
    fn stepped(restart: bool) -> f64 {
        let (nominal, t0, step) = (48_000.0, 1.8e9, 300.0);
        let mut tb = Timebase::default();
        tb.set_system(true, 0.002, t0);
        let r0 = nominal * (1.0 - 0.26e-6);
        // frame -> true time, and back
        let f_step = step * r0;
        let time = |f: f64| {
            if f < f_step {
                f / r0
            } else {
                step + (f - f_step) / nominal
            }
        };
        let frame = |t: f64| {
            if t < step {
                t * r0
            } else {
                f_step + (t - step) * nominal
            }
        };
        let (mut end, mut edge, mut restarted) = (0u64, 1.0, false);
        let mut worst = 0.0f64;
        while time(end as f64) < 420.0 {
            end += 256;
            let t = time(end as f64);
            tb.observe(end, t0 + t + 0.0035, nominal);
            if restart && !restarted && t >= step {
                tb.restart_gps();
                restarted = true;
            }
            if t >= edge {
                assert!(tb.anchor(frame(edge), t0 + edge, t0 + t + 0.003, 10e-6));
                edge += 1.0;
            }
            if t > 360.0 {
                worst = worst.max((tb.utc(end as f64).unwrap() - (t0 + t)).abs());
            }
        }
        worst
    }

    #[test]
    fn a_rate_step_bends_the_line_unless_it_restarts() {
        let (bent, kept) = (stepped(false), stepped(true));
        assert!(bent > 3e-6, "without: {} us", bent * 1e6);
        // (0.24 µs: an f64 ulp of a 2027 UTC in seconds)
        assert!(kept < 0.5e-6, "with: {} us", kept * 1e6);
    }

    #[test]
    fn without_edges_the_host_clock_takes_over() {
        let mut tb = Timebase::default();
        tb.set_system(true, 0.002, 1.8e9);
        feed_gps(&mut tb, 60.0, 30.0);
        let i = tb.info();
        assert_eq!(i.source, Source::Ntp);
        // the host clock's 3 ms error is back
        let real = 48_000.0 * (1.0 + 0.31e-6);
        let err = tb.utc(1e6).unwrap() - (1.8e9 + 1e6 / real);
        assert!((err - 0.0035).abs() < 0.2e-3, "{} ms", err * 1e3);
        // the stream restarts: the old anchors go with the old frames
        for k in 1..=400u64 {
            tb.observe(
                256 * k,
                1.8e9 + 3600.0 + k as f64 * 256.0 / 48_000.0,
                48_000.0,
            );
        }
        assert!(tb.anchors.is_empty());
    }

    /// A clock steered by a simple PI loop (a chrony stand-in) from the
    /// offset it measures each 64 s through the timebase, the stream's
    /// rate known (as from a station's carrier): the host clock's error
    /// (s) each minute over `secs`.
    fn steer(recent: bool, secs: f64) -> Vec<f64> {
        let (nominal, block) = (48_000.0, 480u64);
        let real = nominal * (1.0 + 0.4e-6);
        let t0 = 1.8e9;
        let mut tb = Timebase::default();
        // the host clock's error (s), its oscillator's (s/s), the loop's
        // frequency correction and phase slew
        let (mut x, f_err, mut f_corr, mut slew) = (0.005, 20e-6, 0.0, 0.0);
        let (mut end, mut k, mut next) = (0u64, 0u64, 64.0);
        let mut out = Vec::new();
        let dt = block as f64 / real;
        while (end as f64) / real < secs {
            end += block;
            k += 1;
            x += (f_err + f_corr + slew) * dt;
            let t = end as f64 / real;
            let late = 0.0048 * ((k * 7919 % 1000) as f64 / 1000.0);
            tb.observe(end, t0 + t + x + late, nominal);
            if t >= next {
                next += 64.0;
                // true minus host time, as the stations give it
                let o = if recent {
                    tb.recent(20, real).map(|(fa, sa)| t0 + fa / real - sa)
                } else {
                    let f = end as f64 - 30.0 * real;
                    tb.utc(f).map(|u| t0 + f / real - u)
                };
                if let Some(o) = o {
                    slew = 0.5 * o / 64.0;
                    f_corr += 0.1 * o / 64.0;
                }
            }
            if k % (60 * real as u64 / block) == 0 {
                out.push(x);
            }
        }
        out
    }

    /// Measured through the fit (minutes long) the loop swings ever wider,
    /// as the 2026-11-20 trial did; through the recent reads it settles.
    #[test]
    fn a_loop_over_the_recent_reads_settles() {
        let worst = |v: &[f64]| v[v.len() - 30..].iter().fold(0.0f64, |m, x| m.max(x.abs()));
        let r = steer(true, 7200.0);
        let f = steer(false, 7200.0);
        eprintln!(
            "recent {:.3} ms, fit {:.3} ms",
            worst(&r) * 1e3,
            worst(&f) * 1e3
        );
        assert!(worst(&r) < 0.3e-3, "{:?}", r);
        assert!(worst(&f) > 10.0 * worst(&r), "{:?}", f);
    }
}
