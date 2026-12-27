// SPDX-License-Identifier: GPL-3.0-or-later
//! Is what the receiver says believable? Checks against what doesn't
//! change (a fixed antenna's place) and against what doesn't come from
//! the satellites (NTP, the board's oscillator), for GNSS jamming and
//! spoofing, a fault in the receiver, an antenna moved or covered.
//!
//! They warn and change nothing: the pulse still goes to chrony and the
//! ADC clock. Position, height and speed need `[gps] static_location`;
//! the station's place is `static_position` or learned: the mean of a
//! day's 3D fixes ([`Place`]). A spoofer that keeps place, time and
//! signal strengths right isn't seen.
//!
//! Pure: [`Watch::tick`] takes each second's state and gives back what
//! changed. web888-web's `gpswatch` feeds it, logs and keeps the place.

use crate::{Fix, SatView};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// A fix further than this from the station's place (m), or than
/// [`SPREADS`] times the scatter seen while learning, whichever is more.
pub const POSITION_M: f64 = 50.0;
pub const HEIGHT_M: f64 = 100.0;
pub const SPREADS: f64 = 6.0;
/// A fixed antenna moving faster than this (m/s).
pub const SPEED_MPS: f64 = 1.0;
/// The oscillator's error moving more than this (ppb) in
/// [`OSC_SPAN_S`]: the pulses drift, not the crystal (15 days of two
/// units: at most 8.6 ppb in 5 minutes).
pub const OSC_PPB: f64 = 20.0;
pub const OSC_SPAN_S: f64 = 300.0;
/// Not judged this long after a start or a lost fix: the crystal warms
/// up, the estimate settles.
pub const OSC_WAIT_S: f64 = 1800.0;
/// The best [`BEST`] signals' mean C/N0 this far (dB) under its usual.
pub const SIGNALS_DB: f64 = 8.0;
pub const BEST: usize = 8;
/// The usual level: known after this long, then averaged over hours.
const USUAL_AFTER_S: f64 = 3600.0;
const USUAL_TAU_S: f64 = 6.0 * 3600.0;
/// A level that has stayed low this long is the new usual one (another
/// antenna).
const USUAL_AGAIN_S: f64 = 24.0 * 3600.0;
/// The C/N0 of the satellites used spread less than this (dB, standard
/// deviation): from one transmitter, not from all over the sky.
pub const EQUAL_DB: f64 = 2.0;
const EQUAL_SATS: usize = 8;

/// Fixes (one a second) to learn the place from, and before a
/// provisional mean is used.
pub const LEARN_FIXES: u64 = 86_400;
pub const LEARN_FIRST: u64 = 3600;
/// A finding without data this long is dropped.
const STALE_S: f64 = 600.0;

/// What is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Check {
    /// The fix's distance from the station's place (m).
    Position,
    /// Its height above (or below) it (m).
    Height,
    /// The speed the receiver reports (m/s).
    Speed,
    /// The GPS second against NTP and the time-code stations (s, + GPS
    /// ahead).
    Time,
    /// The oscillator's error against the pulses: its change (ppb).
    Oscillator,
    /// The best signals' level under the usual (dB).
    Signals,
    /// The spread of the used satellites' levels (dB).
    Strengths,
}

/// In [`Report::checks`]' order.
pub const CHECKS: [Check; 7] = [
    Check::Position,
    Check::Height,
    Check::Speed,
    Check::Time,
    Check::Oscillator,
    Check::Signals,
    Check::Strengths,
];

impl Check {
    pub fn name(self) -> &'static str {
        match self {
            Check::Position => "position",
            Check::Height => "height",
            Check::Speed => "speed",
            Check::Time => "time",
            Check::Oscillator => "oscillator",
            Check::Signals => "signals",
            Check::Strengths => "strengths",
        }
    }

    fn needs_place(self) -> bool {
        matches!(self, Check::Position | Check::Height | Check::Speed)
    }

    /// Seconds over the limit before it warns, and under it before the
    /// warning ends.
    fn holds(self) -> (f64, f64) {
        match self {
            Check::Position | Check::Height => (30.0, 60.0),
            Check::Speed => (10.0, 60.0),
            Check::Time => (120.0, 120.0),
            Check::Oscillator => (20.0, 60.0),
            Check::Signals => (60.0, 300.0),
            Check::Strengths => (300.0, 60.0),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Not checked: it needs `static_location`.
    #[default]
    Off,
    /// Nothing to compare with yet (learning, no fix, no NTP).
    Waiting,
    Ok,
    Warn,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Row {
    pub check: Check,
    pub state: State,
    /// The latest figure and the limit it is held to, in the check's
    /// unit.
    pub value: Option<f64>,
    pub limit: Option<f64>,
    /// Warning since (Unix s), and warnings since the start.
    pub since: Option<f64>,
    pub warnings: u64,
}

/// The station's place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub lat: f64,
    pub lon: f64,
    /// Above mean sea level (m).
    pub alt_m: Option<f64>,
    /// Fixes averaged; the scatter of position and height about the mean
    /// (m, rms).
    pub fixes: u64,
    pub spread_m: f64,
    pub spread_alt_m: f64,
    /// Given in the configuration, not learned.
    #[serde(default)]
    pub entered: bool,
}

/// One degree of latitude (m).
const DEG_M: f64 = 111_195.0;

/// A longitude (or a difference of two) within -180 to 180.
fn wrap(lon: f64) -> f64 {
    (lon + 540.0).rem_euclid(360.0) - 180.0
}

/// Metres north and east from `a` to `b` (lat, lon; near each other or
/// not, across the date line too).
fn metres(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    let mid = ((a.0 + b.0) / 2.0).to_radians();
    ((b.0 - a.0) * DEG_M, wrap(b.1 - a.1) * DEG_M * mid.cos())
}

impl Place {
    pub fn entered(lat: f64, lon: f64, alt_m: Option<f64>) -> Place {
        Place {
            lat,
            lon,
            alt_m,
            entered: true,
            ..Default::default()
        }
    }

    pub fn learned(&self) -> bool {
        self.entered || self.fixes >= LEARN_FIXES
    }

    fn usable(&self) -> bool {
        self.entered || self.fixes >= LEARN_FIRST
    }

    /// Average another fix in.
    fn add(&mut self, pos: (f64, f64), alt: Option<f64>) {
        if self.fixes == 0 {
            (self.lat, self.lon) = pos;
        }
        self.fixes += 1;
        let n = self.fixes as f64;
        let (dn, de) = metres((self.lat, self.lon), pos);
        self.lat += dn / n / DEG_M;
        self.lon = wrap(self.lon + wrap(pos.1 - self.lon) / n);
        // Welford: the mean square about the running mean
        let msq = |old: f64, d2: f64| (old * old * (n - 1.0) + d2 * (n - 1.0) / n) / n;
        self.spread_m = msq(self.spread_m, dn * dn + de * de).sqrt();
        if let Some(h) = alt {
            let m = *self.alt_m.get_or_insert(h);
            self.alt_m = Some(m + (h - m) / n);
            self.spread_alt_m = msq(self.spread_alt_m, (h - m) * (h - m)).sqrt();
        }
    }
}

/// Another clock's word (an NTP server, the time-code stations): how far
/// the system clock is ahead of it (s), and its bound on the error (s).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Other {
    pub ahead_s: f64,
    pub error_s: f64,
}

/// A second's state.
#[derive(Clone, Copy, Debug)]
pub struct Input<'a> {
    /// A clock that only runs forward (s), and the Unix time.
    pub now: f64,
    pub unix: f64,
    /// The receiver is talking.
    pub alive: bool,
    pub fix: &'a Fix,
    pub sats: &'a [SatView],
    /// UTC by GPS minus the system clock (s), while the pulses pair.
    pub gps_offset_s: Option<f64>,
    pub others: &'a [Other],
    pub oscillator_ppb: Option<f64>,
}

/// A warning that began or ended.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub check: Check,
    pub warn: bool,
    pub text: String,
}

/// The checks as they stand, for the Clock tab (admin only: the place).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Report {
    pub checks: Vec<Row>,
    pub static_location: bool,
    pub place: Option<Place>,
    /// How much of the learning is done (0-1; none: not learning).
    pub learning: Option<f64>,
}

#[derive(Debug, Default)]
struct Hold {
    over: Option<f64>,
    under: Option<f64>,
    seen: Option<f64>,
    warn: bool,
    since: Option<f64>,
    began: f64,
    warnings: u64,
}

#[derive(Debug, Default)]
pub struct Watch {
    fixed: bool,
    place: Option<Place>,
    holds: [Hold; 7],
    /// The last fixes, averaged against the receiver's jitter.
    recent: VecDeque<((f64, f64), Option<f64>)>,
    osc: VecDeque<(f64, f64)>,
    osc_from: Option<f64>,
    /// The best signals' level: the last minute's, the usual one, for
    /// how long it has been averaged, and since when it is low.
    level: Option<f64>,
    usual: Option<(f64, f64)>,
    level_at: Option<f64>,
    report: Report,
}

/// Fixes averaged for the distance.
const RECENT: usize = 10;

impl Watch {
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// `static_location` on or off, and the place to hold it to: entered,
    /// or the one learned so far (none: learn it).
    pub fn set_place(&mut self, fixed: bool, place: Option<Place>) {
        self.fixed = fixed;
        self.place = place.filter(|_| fixed);
        self.recent.clear();
        for (c, h) in CHECKS.iter().zip(self.holds.iter_mut()) {
            if c.needs_place() {
                *h = Hold {
                    warnings: h.warnings,
                    ..Default::default()
                };
            }
        }
    }

    pub fn place(&self) -> Option<&Place> {
        self.place.as_ref()
    }

    /// One second. What began or ended.
    pub fn tick(&mut self, i: &Input) -> Vec<Change> {
        let mut out = Vec::new();
        let mut rows = Vec::with_capacity(CHECKS.len());
        let figures = [
            self.position(i),
            self.height(),
            self.speed(i),
            time(i),
            self.oscillator(i),
            self.signals(i),
            strengths(i),
        ];
        for ((check, fig), h) in CHECKS.into_iter().zip(figures).zip(self.holds.iter_mut()) {
            let off = check.needs_place() && !self.fixed;
            let change = h.step(check, i, fig.filter(|_| !off).map(|f| f.over));
            let row = Row {
                check,
                state: match (off, h.warn, &fig) {
                    (true, ..) => State::Off,
                    (_, true, _) => State::Warn,
                    (_, _, None) => State::Waiting,
                    _ => State::Ok,
                },
                value: fig.map(|f| f.value),
                limit: fig.map(|f| f.limit),
                since: h.since.filter(|_| h.warn),
                warnings: h.warnings,
            };
            match change {
                Some(true) => out.push(Change {
                    check,
                    warn: true,
                    text: describe(&row),
                }),
                Some(false) => out.push(Change {
                    check,
                    warn: false,
                    text: format!(
                        "{} normal again after {}",
                        label(check),
                        took(i.now - h.began)
                    ),
                }),
                None => {}
            }
            rows.push(row);
        }
        // learned from fixes that aren't in doubt
        let doubt = self.holds[..3].iter().any(|h| h.warn || h.over.is_some());
        if self.fixed && !doubt && good(i.fix) {
            let p = self.place.get_or_insert_with(Place::default);
            if !p.learned()
                && let (Some(lat), Some(lon)) = (i.fix.lat, i.fix.lon)
            {
                p.add((lat, lon), i.fix.alt_m);
            }
        }
        self.report = Report {
            checks: rows,
            static_location: self.fixed,
            place: self.place.filter(|p| p.entered || p.fixes > 0),
            learning: self
                .fixed
                .then(|| self.place.unwrap_or_default())
                .filter(|p| !p.learned())
                .map(|p| p.fixes as f64 / LEARN_FIXES as f64),
        };
        out
    }

    fn position(&mut self, i: &Input) -> Option<Figure> {
        match (good(i.fix), i.fix.lat, i.fix.lon) {
            (true, Some(lat), Some(lon)) => {
                self.recent.push_back(((lat, lon), i.fix.alt_m));
                if self.recent.len() > RECENT {
                    self.recent.pop_front();
                }
            }
            _ => self.recent.clear(),
        }
        let p = self.place.filter(Place::usable)?;
        if self.recent.len() < RECENT {
            return None;
        }
        // the mean offset, not the mean of the distances: jitter cancels
        let (mut n, mut e) = (0.0, 0.0);
        for (pos, _) in &self.recent {
            let d = metres((p.lat, p.lon), *pos);
            (n, e) = (n + d.0, e + d.1);
        }
        let d = n.hypot(e) / RECENT as f64;
        Some(Figure::above(d, POSITION_M.max(SPREADS * p.spread_m)))
    }

    fn height(&self) -> Option<Figure> {
        let p = self.place.filter(Place::usable)?;
        let h0 = p.alt_m?;
        let v: Vec<f64> = self.recent.iter().filter_map(|r| r.1).collect();
        (v.len() == RECENT).then(|| {
            let d = v.iter().sum::<f64>() / RECENT as f64 - h0;
            Figure {
                over: d.abs() > HEIGHT_M.max(SPREADS * p.spread_alt_m),
                value: d,
                limit: HEIGHT_M.max(SPREADS * p.spread_alt_m),
            }
        })
    }

    fn speed(&self, i: &Input) -> Option<Figure> {
        let v = i.fix.speed_mps.filter(|_| good(i.fix))?;
        Some(Figure::above(v, SPEED_MPS))
    }

    fn oscillator(&mut self, i: &Input) -> Option<Figure> {
        let (Some(ppb), Some(_)) = (i.oscillator_ppb, i.gps_offset_s) else {
            // held without GPS, and measured afresh after it
            self.osc.clear();
            self.osc_from = None;
            return None;
        };
        let from = *self.osc_from.get_or_insert(i.now);
        if i.now - from < OSC_WAIT_S {
            return None;
        }
        self.osc.push_back((i.now, ppb));
        while self.osc.front().is_some_and(|o| i.now - o.0 > OSC_SPAN_S) {
            self.osc.pop_front();
        }
        let then = self.osc.front()?;
        (i.now - then.0 > OSC_SPAN_S * 0.9).then(|| Figure {
            over: (ppb - then.1).abs() > OSC_PPB,
            value: ppb - then.1,
            limit: OSC_PPB,
        })
    }

    fn signals(&mut self, i: &Input) -> Option<Figure> {
        let dt = i.now - self.level_at.replace(i.now).unwrap_or(i.now);
        if !i.alive {
            return None;
        }
        let mut v: Vec<f64> = i
            .sats
            .iter()
            .filter_map(|s| s.sat.snr)
            .map(f64::from)
            .collect();
        v.sort_by(|a, b| b.total_cmp(a));
        // fewer than BEST: the missing ones count as nothing heard
        let best = v.iter().take(BEST).sum::<f64>() / BEST as f64;
        let l = self.level.get_or_insert(best);
        *l += (best - *l) * (dt / 30.0).min(1.0);
        let l = *l;
        let h = &self.holds[5];
        if h.warn && i.now - h.began > USUAL_AGAIN_S {
            self.usual = None;
        }
        let (usual, age) = match &mut self.usual {
            // (no antenna yet: nothing usual about it)
            None if i.fix.valid => *self.usual.insert((l, 0.0)),
            None => return None,
            Some(u) => {
                if l > u.0 - SIGNALS_DB / 2.0 {
                    let tau = USUAL_TAU_S.min(u.1.max(60.0));
                    u.0 += (l - u.0) * (dt / tau).min(1.0);
                    u.1 += dt;
                }
                *u
            }
        };
        (age >= USUAL_AFTER_S).then(|| Figure::above(usual - l, SIGNALS_DB))
    }
}

#[derive(Clone, Copy, Debug)]
struct Figure {
    over: bool,
    value: f64,
    limit: f64,
}

impl Figure {
    fn above(value: f64, limit: f64) -> Figure {
        Figure {
            over: value > limit,
            value,
            limit,
        }
    }
}

/// A fix worth a place: 3D, with satellites to spare.
fn good(f: &Fix) -> bool {
    f.valid && f.mode >= 3 && f.used >= 5 && f.hdop.is_none_or(|h| h < 3.0)
}

/// GPS against the others: outside the error bounds of most of them.
fn time(i: &Input) -> Option<Figure> {
    let g = i.gps_offset_s?;
    if i.others.len() < 2 {
        return None;
    }
    let mid = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    // (GPS - system) + (system - other)
    let d: Vec<f64> = i.others.iter().map(|o| g + o.ahead_s).collect();
    let out = d
        .iter()
        .zip(i.others)
        .filter(|(d, o)| d.abs() > o.error_s)
        .count();
    Some(Figure {
        over: 2 * out > d.len(),
        value: mid(d),
        limit: mid(i.others.iter().map(|o| o.error_s).collect()),
    })
}

fn strengths(i: &Input) -> Option<Figure> {
    if !i.fix.valid {
        return None;
    }
    let v: Vec<f64> = i
        .sats
        .iter()
        .filter(|s| s.used)
        .filter_map(|s| s.sat.snr)
        .map(f64::from)
        .collect();
    if v.len() < EQUAL_SATS {
        return None;
    }
    let n = v.len() as f64;
    let m = v.iter().sum::<f64>() / n;
    let sd = (v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / n).sqrt();
    Some(Figure {
        over: sd < EQUAL_DB,
        value: sd,
        limit: EQUAL_DB,
    })
}

impl Hold {
    /// The check is over its limit (or not, or can't tell) now. A warning
    /// that begins (true) or ends (false).
    fn step(&mut self, check: Check, i: &Input, over: Option<bool>) -> Option<bool> {
        let (set, clear) = check.holds();
        match over {
            Some(true) => {
                self.under = None;
                self.seen = Some(i.now);
                let t = *self.over.get_or_insert(i.now);
                if !self.warn && i.now - t >= set {
                    self.warn = true;
                    self.since = Some(i.unix);
                    self.began = i.now;
                    self.warnings += 1;
                    return Some(true);
                }
            }
            Some(false) => {
                self.over = None;
                self.seen = Some(i.now);
                let t = *self.under.get_or_insert(i.now);
                if self.warn && i.now - t >= clear {
                    self.warn = false;
                    return Some(false);
                }
            }
            None => {
                self.over = None;
                self.under = None;
                if self.warn && self.seen.is_none_or(|t| i.now - t > STALE_S) {
                    self.warn = false;
                    return Some(false);
                }
            }
        }
        None
    }
}

fn label(c: Check) -> &'static str {
    match c {
        Check::Position => "the position is",
        Check::Height => "the height is",
        Check::Speed => "the speed is",
        Check::Time => "the time is",
        Check::Oscillator => "the pulses' rate is",
        Check::Signals => "the signals are",
        Check::Strengths => "the signals' spread is",
    }
}

/// A warning for the log (no coordinates).
fn describe(r: &Row) -> String {
    let (v, l) = (r.value.unwrap_or(0.0), r.limit.unwrap_or(0.0));
    match r.check {
        Check::Position => {
            format!("the position is {v:.0} m from the station's place (limit {l:.0} m)")
        }
        Check::Height => format!("the height is {v:+.0} m from the station's (limit {l:.0} m)"),
        Check::Speed => format!("a fixed antenna moving at {v:.1} m/s"),
        Check::Time => format!(
            "GPS time is {:+.1} ms from the other clocks (their bound: {:.1} ms)",
            v * 1e3,
            l * 1e3
        ),
        Check::Oscillator => format!(
            "the pulses' rate moved {v:+.0} ppb against the oscillator in {:.0} minutes",
            OSC_SPAN_S / 60.0
        ),
        Check::Signals => {
            format!("the signals are {v:.0} dB weaker than usual (jamming, or the antenna)")
        }
        Check::Strengths => {
            format!("all satellites are equally strong ({v:.1} dB spread): one transmitter?")
        }
    }
}

fn took(s: f64) -> String {
    if s < 120.0 {
        format!("{s:.0} s")
    } else if s < 7200.0 {
        format!("{:.0} min", s / 60.0)
    } else {
        format!("{:.0} h", s / 3600.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nmea::Sat;

    fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
        let (n, e) = metres(a, b);
        n.hypot(e)
    }

    const AT: (f64, f64) = (42.0214, -71.9811);

    fn fix() -> Fix {
        Fix {
            valid: true,
            mode: 3,
            quality: 1,
            used: 10,
            hdop: Some(0.9),
            lat: Some(AT.0),
            lon: Some(AT.1),
            alt_m: Some(120.0),
            speed_mps: Some(0.1),
            ..Default::default()
        }
    }

    fn sats(snr: &[u8]) -> Vec<SatView> {
        snr.iter()
            .enumerate()
            .map(|(k, &s)| SatView {
                sat: Sat {
                    system: "GPS",
                    prn: k as u16 + 1,
                    elevation: Some(40),
                    azimuth: Some(10 * k as u16),
                    snr: Some(s),
                },
                used: true,
            })
            .collect()
    }

    const SKY: [u8; 10] = [48, 45, 42, 40, 36, 33, 30, 27, 24, 20];
    const NTP: [Other; 3] = [
        Other {
            ahead_s: 1e-4,
            error_s: 0.006,
        },
        Other {
            ahead_s: -1e-4,
            error_s: 0.007,
        },
        Other {
            ahead_s: 2e-4,
            error_s: 0.009,
        },
    ];

    struct Rig {
        w: Watch,
        t: f64,
        fix: Fix,
        sats: Vec<SatView>,
        gps: Option<f64>,
        others: Vec<Other>,
        osc: Option<f64>,
        alive: bool,
    }

    impl Rig {
        fn new(fixed: bool, place: Option<Place>) -> Rig {
            let mut w = Watch::default();
            w.set_place(fixed, place);
            Rig {
                w,
                t: 0.0,
                fix: fix(),
                sats: sats(&SKY),
                gps: Some(1e-6),
                others: NTP.to_vec(),
                osc: Some(-180.0),
                alive: true,
            }
        }

        /// `n` seconds; the changes, with the second they came.
        fn run(&mut self, n: u32) -> Vec<(u32, Change)> {
            let mut out = Vec::new();
            for k in 1..=n {
                self.t += 1.0;
                let c = self.w.tick(&Input {
                    now: self.t,
                    unix: 1.8e9 + self.t,
                    alive: self.alive,
                    fix: &self.fix,
                    sats: &self.sats,
                    gps_offset_s: self.gps,
                    others: &self.others,
                    oscillator_ppb: self.osc,
                });
                out.extend(c.into_iter().map(|c| (k, c)));
            }
            out
        }

        fn state(&self, c: Check) -> State {
            self.w
                .report()
                .checks
                .iter()
                .find(|r| r.check == c)
                .unwrap()
                .state
        }
    }

    fn here() -> Option<Place> {
        Some(Place::entered(AT.0, AT.1, Some(120.0)))
    }

    #[test]
    fn metres_across_the_date_line() {
        assert!((distance((0.0, 179.9999), (0.0, -179.9999)) - 22.24).abs() < 0.01);
        assert!((distance((60.0, 25.0), (60.0, 25.001)) - 55.6).abs() < 0.1);
        let mut p = Place::default();
        for lon in [179.9999, -179.9999, 179.9999, -179.9999] {
            p.add((0.0, lon), None);
        }
        assert!(distance((p.lat, p.lon), (0.0, 180.0)) < 0.1, "{p:?}");
        assert!((p.spread_m - 11.1).abs() < 0.1, "{p:?}");
    }

    #[test]
    fn all_well_says_nothing() {
        let mut r = Rig::new(true, here());
        assert_eq!(r.run(2 * 3600), vec![]);
        for c in CHECKS {
            assert_eq!(r.state(c), State::Ok, "{c:?}");
        }
        assert_eq!(r.w.report().learning, None);
    }

    #[test]
    fn a_moving_station_isn_t_held_to_a_place() {
        let mut r = Rig::new(false, None);
        r.fix.speed_mps = Some(20.0);
        r.run(100);
        r.fix.lat = Some(43.0);
        assert_eq!(r.run(200), vec![]);
        assert_eq!(r.state(Check::Position), State::Off);
        assert_eq!(r.w.report().place, None);
    }

    #[test]
    fn a_false_position_is_seen_and_its_end() {
        let mut r = Rig::new(true, here());
        r.run(60);
        // 300 m north, 200 m up
        r.fix.lat = Some(AT.0 + 0.0027);
        r.fix.alt_m = Some(320.0);
        let c = r.run(60);
        let kinds: Vec<_> = c.iter().map(|(_, c)| (c.check, c.warn)).collect();
        assert_eq!(kinds, [(Check::Position, true), (Check::Height, true)]);
        assert!(c.iter().all(|(k, _)| (30..45).contains(k)), "{c:?}");
        assert!(c[0].1.text.contains("limit 50 m"), "{}", c[0].1.text);
        assert!(!c[0].1.text.contains("42."), "no coordinates in the log");
        r.fix = fix();
        let c = r.run(120);
        assert_eq!(c.len(), 2);
        assert!(c.iter().all(|(_, c)| !c.warn), "{c:?}");
        assert_eq!(r.w.report().checks[0].warnings, 1);
    }

    #[test]
    fn a_short_hop_is_let_be() {
        let mut r = Rig::new(true, here());
        r.run(60);
        r.fix.lat = Some(AT.0 + 0.0027);
        assert_eq!(r.run(20), vec![]);
        r.fix = fix();
        assert_eq!(r.run(100), vec![]);
    }

    #[test]
    fn the_place_is_learned_then_kept() {
        let mut r = Rig::new(true, None);
        // jitter of 5 m north and south
        for k in 0..LEARN_FIRST {
            r.fix.lat = Some(AT.0 + if k % 2 == 0 { 5.0 } else { -5.0 } / DEG_M);
            assert_eq!(r.run(1), vec![]);
        }
        let p = *r.w.place().unwrap();
        assert!(distance((p.lat, p.lon), AT) < 0.1, "{p:?}");
        assert!((p.spread_m - 5.0).abs() < 0.1, "{p:?}");
        assert!(!p.learned());
        assert_eq!(r.state(Check::Position), State::Waiting);
        r.fix = fix();
        r.run(20);
        assert_eq!(r.state(Check::Position), State::Ok);
        // a false position meanwhile isn't averaged in
        r.fix.lat = Some(AT.0 + 0.01);
        let c = r.run(600);
        assert_eq!(c.len(), 1, "{c:?}");
        let q = *r.w.place().unwrap();
        assert!(distance((q.lat, q.lon), AT) < 5.0, "{q:?}");
        // taken up again after a restart
        let mut r = Rig::new(
            true,
            Some(Place {
                fixes: LEARN_FIXES - 5,
                ..q
            }),
        );
        assert!(r.w.report().learning.is_none());
        r.run(3);
        assert!(r.w.report().learning.unwrap() > 0.99);
        r.run(10);
        assert_eq!(r.w.place().unwrap().fixes, LEARN_FIXES);
        assert_eq!(r.w.report().learning, None);
    }

    #[test]
    fn time_outside_most_others_bounds() {
        let mut r = Rig::new(false, None);
        r.gps = Some(0.004);
        assert_eq!(r.run(600), vec![]);
        // 8 ms: outside two of three
        r.gps = Some(0.008);
        let c = r.run(130);
        assert_eq!(
            (c[0].0, c[0].1.check, c[0].1.warn),
            (121, Check::Time, true)
        );
        // one other clock alone decides nothing
        let mut r = Rig::new(false, None);
        r.others.truncate(1);
        r.gps = Some(1.0);
        assert_eq!(r.run(600), vec![]);
        assert_eq!(r.state(Check::Time), State::Waiting);
    }

    #[test]
    fn time_dragged_away_shows_against_the_oscillator() {
        let mut r = Rig::new(false, None);
        // the crystal's own wander: 1.5 ppb a minute
        for k in 0..60 {
            r.osc = Some(-180.0 + 1.5 * k as f64);
            assert_eq!(r.run(60), vec![]);
        }
        let last = r.osc.unwrap();
        r.run(600);
        // 40 ns/s from now
        r.osc = Some(last - 40.0);
        let c = r.run(60);
        assert_eq!((c[0].1.check, c[0].1.warn), (Check::Oscillator, true));
        assert!(c[0].1.text.contains("-40 ppb"), "{}", c[0].1.text);
        // GPS lost and found with another figure: no warning
        let mut r = Rig::new(false, None);
        r.run(3600);
        r.gps = None;
        r.run(60);
        r.gps = Some(0.0);
        r.osc = Some(100.0);
        assert_eq!(r.run(3600), vec![]);
    }

    #[test]
    fn jamming_and_an_antenna_gone() {
        let mut r = Rig::new(false, None);
        r.run(5000);
        r.sats = sats(&SKY.map(|s| s - 12));
        let c = r.run(300);
        assert_eq!((c[0].1.check, c[0].1.warn), (Check::Signals, true));
        r.sats = sats(&SKY);
        let c = r.run(500);
        assert!(!c[0].1.warn, "{c:?}");
        // all gone, the fix too
        r.sats.clear();
        r.fix = Fix::default();
        let c = r.run(300);
        assert_eq!((c[0].1.check, c[0].1.warn), (Check::Signals, true));
        // the receiver silent: that is another fault, told elsewhere
        let mut r = Rig::new(false, None);
        r.run(5000);
        r.sats.clear();
        r.fix = Fix::default();
        r.alive = false;
        assert_eq!(r.run(300), vec![]);
    }

    #[test]
    fn another_antenna_becomes_the_usual() {
        let mut r = Rig::new(false, None);
        r.run(5000);
        r.sats = sats(&SKY.map(|s| s - 12));
        assert_eq!(r.run(300).len(), 1);
        let c = r.run(26 * 3600);
        assert_eq!(c.len(), 1, "{c:?}");
        assert!(!c[0].1.warn);
        assert_eq!(r.state(Check::Signals), State::Ok);
    }

    #[test]
    fn equal_strengths() {
        let mut r = Rig::new(false, None);
        r.sats = sats(&[44, 45, 44, 43, 44, 45, 44, 44, 45, 44]);
        let c = r.run(400);
        assert_eq!((c[0].0, c[0].1.check), (301, Check::Strengths));
    }

    #[test]
    fn a_warning_without_data_ends() {
        let mut r = Rig::new(true, here());
        r.fix.lat = Some(AT.0 + 0.01);
        assert_eq!(r.run(60).len(), 1);
        r.fix = Fix::default();
        let c = r.run(700);
        assert!(
            c.iter().any(|(_, c)| c.check == Check::Position && !c.warn),
            "{c:?}"
        );
    }
}
