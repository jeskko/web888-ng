// SPDX-License-Identifier: GPL-3.0-or-later
//! The chance of hearing a station here, now: for the live DX spots
//! ([`crate::dxspots`]), the FreeDV stations ([`crate::freedvrep`]) and
//! the DRM broadcasts of EiBi's schedule ([`crate::markers`]).
//!
//! From two things: VOACAP's reliability for the path at this hour (the
//! share of the month's days a signal of its kind gets through,
//! `[propagation]`'s inputs), and whether a receiver near this one hears
//! it. The forecast knows neither the station's power nor its antenna, so
//! the answer is one of three words, not a figure to trust.
//!
//! Measured in December 2026 at 65° N (`doc/m8-browser-decoders.md`
//! §2.11), with the 20 dB the forecasts take off ([`prop::SHORT_DB`]): of DX
//! spots of FT8 and FT4 with a good chance 23 % were heard within a quarter
//! of an hour of the spot, with a fair or poor one 3 %; of WSPR stations,
//! 7, 2 and 0.1 % were strong enough for RADE. Of those a receiver within
//! 1000 km heard, 19 % were heard in the same two minutes, 0.5 % of the
//! others.
//!
//! DRM broadcasts: the forecast alone, for a transmitter of 100 kW at the
//! schedule's site. Which way its antenna points isn't known: one aimed
//! elsewhere is weaker than its light.
//!
//! A path (from a 2 by 1 degree square) and kind of signal take one engine
//! run (~0.2 s on the receiver), computed when first asked for, one at a
//! time, and kept while the inputs stay (the month, the sunspot number,
//! the place, the settings).

use crate::prop::modes_turn;
use crate::session::Shared;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use web888_prop as prop;

/// The amateur bands forecast, as VOACAP takes them (from 2 MHz).
const BANDS_MHZ: [f64; 9] = [3.65, 5.38, 7.1, 10.13, 14.15, 18.12, 21.2, 24.93, 28.4];
/// The broadcast bands, for [`Kind::Drm`] (at 26 MHz DRM is local).
const DRM_MHZ: [f64; 11] = [
    3.3, 3.95, 4.9, 6.05, 7.3, 9.65, 11.85, 13.7, 15.45, 17.9, 21.65,
];
const _: () = assert!(BANDS_MHZ.len() <= prop::MAX_BANDS && DRM_MHZ.len() <= prop::MAX_BANDS);
/// A big broadcaster's power and a small one's (W).
const BIG_W: f64 = 100_000.0;
const SMALL_W: f64 = 100.0;
/// Paths kept (240 bytes each).
const MAX_PATHS: usize = 8192;
/// A pause after each engine run: the skimmers' decoders use the same
/// cores.
const PAUSE: Duration = Duration::from_millis(200);
/// A receiver this near (km) hears what is heard here.
pub const NEAR_KM: f64 = 1000.0;
/// From these reliabilities on it is good, or fair.
const GOOD: f64 = 0.5;
const FAIR: f64 = 0.1;
/// Heard near here with less than this (dB) isn't a good chance here.
const NEAR_SNR: f64 = 3.0;

/// The SNR a signal needs (dB in 1 Hz), by its kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// SSB, AM, FM: speech.
    Voice,
    /// RADE V2: 0 dB in 3 kHz (it decodes to about -4).
    Rade,
    /// CW, and keyboard modes such as RTTY.
    Cw,
    /// FT8 and its like.
    Weak,
    /// A DRM broadcast (of a small station): at least its name.
    Drm { small: bool },
}

impl Kind {
    fn needs_db(self) -> f64 {
        match self {
            Kind::Voice => 48.0,
            Kind::Rade => 35.0,
            Kind::Cw => 27.0,
            Kind::Weak => 13.0,
            // set by what was received (`doc/m8-browser-decoders.md` §2.12)
            Kind::Drm { .. } => 40.0,
        }
    }

    /// The bands its forecasts are made for.
    fn bands(self) -> &'static [f64] {
        match self {
            Kind::Drm { .. } => &DRM_MHZ,
            _ => &BANDS_MHZ,
        }
    }

    /// The transmitter's power where it isn't the settings' (an ordinary
    /// amateur station's).
    fn power_w(self) -> Option<f64> {
        match self {
            Kind::Drm { small } => Some(if small { SMALL_W } else { BIG_W }),
            _ => None,
        }
    }

    /// From a DX spot's mode and its family ("CW", "PHONE", "DATA").
    pub fn of_spot(mode: &str, mode_type: &str) -> Kind {
        match mode.to_ascii_uppercase().as_str() {
            "FT8" | "FT4" | "FT2" | "JS8" | "LQ8" | "JT65" | "JT9" | "FST4" | "Q65" | "MSK144" => {
                Kind::Weak
            }
            "CW" | "RTTY" | "PSK" | "HELL" | "OLIVIA" | "JTTY" | "FSK" | "VARA" | "PACKET"
            | "PACTOR" | "DATA" => Kind::Cw,
            "" => match mode_type.to_ascii_uppercase().as_str() {
                "CW" | "DATA" => Kind::Cw,
                _ => Kind::Voice,
            },
            _ => Kind::Voice,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Good,
    Fair,
    Poor,
}

/// A receiver near this one that hears the station.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Near {
    pub by: String,
    pub km: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snr: Option<f64>,
    /// Seconds ago.
    pub ago: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Chance {
    pub level: Level,
    /// The forecast's reliability, 0 to 1, none: not (yet) computed, or a band without one.
    pub forecast: Option<f64>,
    pub near: Option<Near>,
}

impl Chance {
    /// One heard well near here has a good chance, whatever the forecast.
    pub fn new(forecast: Option<f64>, near: Option<Near>) -> Option<Chance> {
        let level = match (&near, forecast) {
            (Some(n), _) if n.snr.is_none_or(|s| s >= NEAR_SNR) => Level::Good,
            (_, Some(f)) if f >= GOOD => Level::Good,
            (Some(_), _) => Level::Fair,
            (None, Some(f)) if f >= FAIR => Level::Fair,
            (None, Some(_)) => Level::Poor,
            (None, None) => return None,
        };
        Some(Chance {
            level,
            forecast,
            near,
        })
    }
}

/// A square of 2 by 1 degrees (a 4-character locator's).
type Square = (i16, i16);
type Path = (Square, Kind);

fn square(p: (f64, f64)) -> Square {
    (
        p.0.clamp(-90.0, 89.99).floor() as i16,
        (p.1.clamp(-180.0, 179.99) / 2.0).floor() as i16,
    )
}

fn centre(s: Square) -> (f64, f64) {
    (s.0 as f64 + 0.5, s.1 as f64 * 2.0 + 1.0)
}

/// Which of the kind's bands `hz` is on.
fn band_of(hz: f64, kind: Kind) -> Option<usize> {
    kind.bands()
        .iter()
        .position(|b| (hz / 1e6 / b - 1.0).abs() < 0.06)
}

/// Per band and hour in per cent; 255: none.
type Table = Box<[[u8; 24]]>;
const NONE: u8 = 255;

fn table(rel: &[Vec<Option<f64>>]) -> Table {
    let band = |r: &Vec<Option<f64>>| {
        let mut t = [NONE; 24];
        for (t, r) in t.iter_mut().zip(r) {
            if let Some(r) = r {
                *t = (r.clamp(0.0, 1.0) * 100.0).round() as u8;
            }
        }
        t
    };
    rel.iter().map(band).collect()
}

#[derive(Default)]
struct Store {
    /// What the paths were computed from; none: no forecasts.
    req: Option<prop::Request>,
    /// None: the engine failed on it (not tried again).
    done: HashMap<Path, Option<Table>>,
}

#[derive(Default)]
struct Forecasts {
    store: Mutex<Store>,
    computing: AtomicBool,
}

fn global() -> &'static Forecasts {
    static G: OnceLock<Forecasts> = OnceLock::new();
    G.get_or_init(Forecasts::default)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The forecasts for one answer: looks them up, and has the missing ones
/// computed for the next ([`Asker::finish`]).
pub struct Asker {
    f: &'static Forecasts,
    /// The receiver's place.
    pub here: Option<(f64, f64)>,
    now: f64,
    missing: Vec<Path>,
}

impl Asker {
    pub fn new(sh: &Shared, now: f64) -> Asker {
        let c = sh.live.borrow().clone();
        let gps = sh.skim.as_ref().and_then(|s| s.fix_locator.clone());
        let loc = crate::prop::locator(&c, gps.as_deref());
        let f = global();
        let req = crate::prop::request(&c, &loc, &BANDS_MHZ, now).ok();
        {
            // other inputs: start over
            let mut s = lock(&f.store);
            if s.req != req {
                *s = Store {
                    req,
                    done: HashMap::new(),
                };
            }
        }
        Asker {
            f,
            here: crate::kiwi::locator_pos(&loc),
            now,
            missing: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn test(here: Option<(f64, f64)>, now: f64) -> Asker {
        Asker {
            f: Box::leak(Box::default()),
            here,
            now,
            missing: Vec::new(),
        }
    }

    /// The reliability for a signal of `kind` from `from` on `hz` at this
    /// hour.
    pub fn forecast(&mut self, from: (f64, f64), hz: f64, kind: Kind) -> Option<f64> {
        let band = band_of(hz, kind)?;
        let path = (square(from), kind);
        let hour = (self.now.rem_euclid(86_400.0) / 3600.0) as usize % 24;
        let s = lock(&self.f.store);
        s.req.as_ref()?;
        match s.done.get(&path) {
            Some(t) => {
                let v = t.as_ref()?.get(band)?[hour];
                (v != NONE).then_some(v as f64 / 100.0)
            }
            None => {
                if !self.missing.contains(&path) {
                    self.missing.push(path);
                }
                None
            }
        }
    }

    /// The distance (km) to `p`, if it is near.
    pub fn near(&self, p: (f64, f64)) -> Option<f64> {
        let h = self.here?;
        let km = prop::distance_bearing(h.0, h.1, p.0, p.1).0;
        (km <= NEAR_KM).then(|| km.round())
    }

    /// Has the missing paths computed, unless some are being computed (the
    /// next answer asks again for what is left). How many are missing.
    pub fn finish(self) -> usize {
        let n = self.missing.len();
        if n > 0 && !self.f.computing.swap(true, Relaxed) {
            tokio::spawn(compute(self.f, self.missing));
        }
        n
    }
}

async fn compute(f: &'static Forecasts, paths: Vec<Path>) {
    struct Done(&'static AtomicBool);
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.store(false, Relaxed);
        }
    }
    let _done = Done(&f.computing);
    for path in paths {
        let Some(req) = lock(&f.store).req.clone() else {
            return;
        };
        let (lat, lon) = centre(path.0);
        let t = prop::Target {
            name: String::new(),
            lat,
            lon,
        };
        // in turn with the other forecasts asked for
        let turn = modes_turn().clone().acquire_owned().await;
        let mut r = req.clone();
        r.bands_mhz = path.1.bands().to_vec();
        r.power_w = path.1.power_w().unwrap_or(r.power_w);
        let got = tokio::task::spawn_blocking(move || {
            let _turn = turn;
            prop::reliability(&r, &t, path.1.needs_db())
        })
        .await;
        {
            let mut s = lock(&f.store);
            if s.req.as_ref() != Some(&req) {
                return;
            }
            if s.done.len() >= MAX_PATHS {
                s.done.clear();
            }
            s.done
                .insert(path, got.ok().and_then(Result::ok).map(|r| table(&r)));
        }
        tokio::time::sleep(PAUSE).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOON: f64 = 12.0 * 3600.0;

    #[test]
    fn three_levels() {
        let with = |f, snr| {
            let near = Near {
                by: "N0CALL".into(),
                km: 300.0,
                snr,
                ago: 0.0,
            };
            Chance::new(f, Some(near)).map(|c| c.level)
        };
        let level = |f, near: bool| match near {
            true => with(f, None),
            false => Chance::new(f, None).map(|c| c.level),
        };
        assert_eq!(level(Some(0.5), false), Some(Level::Good));
        assert_eq!(level(Some(0.49), false), Some(Level::Fair));
        assert_eq!(level(Some(0.09), false), Some(Level::Poor));
        assert_eq!(level(None, false), None);
        // heard near here counts more than the forecast
        assert_eq!(level(Some(0.0), true), Some(Level::Good));
        assert_eq!(level(None, true), Some(Level::Good));
        // unless it is weak there
        assert_eq!(with(Some(0.0), Some(4.0)), Some(Level::Good));
        assert_eq!(with(Some(0.0), Some(-2.0)), Some(Level::Fair));
        assert_eq!(with(Some(0.6), Some(-2.0)), Some(Level::Good));
    }

    #[test]
    fn kinds_of_spots() {
        assert_eq!(Kind::of_spot("ft8", "DATA"), Kind::Weak);
        assert_eq!(Kind::of_spot("CW", ""), Kind::Cw);
        assert_eq!(Kind::of_spot("RTTY", "DATA"), Kind::Cw);
        assert_eq!(Kind::of_spot("", "CW"), Kind::Cw);
        assert_eq!(Kind::of_spot("", ""), Kind::Voice);
        assert_eq!(Kind::of_spot("SSB", "PHONE"), Kind::Voice);
    }

    #[test]
    fn squares_and_bands() {
        for p in [
            (42.02, -71.96),
            (-33.9, 151.2),
            (90.0, 180.0),
            (-90.0, -180.0),
        ] {
            let c = centre(square(p));
            assert!((c.0 - p.0).abs() <= 0.5 + 1e-9 && (c.1 - p.1).abs() <= 1.0 + 1e-9);
        }
        assert_eq!(band_of(14_236_000.0, Kind::Cw), Some(4));
        assert_eq!(band_of(3_500_000.0, Kind::Cw), Some(0));
        assert_eq!(band_of(7_300_000.0, Kind::Cw), Some(2));
        assert_eq!(band_of(21_450_000.0, Kind::Cw), Some(6));
        assert_eq!(band_of(29_700_000.0, Kind::Cw), Some(8));
        assert_eq!(band_of(1_867_000.0, Kind::Cw), None);
        assert_eq!(band_of(50_313_000.0, Kind::Cw), None);
        // every shortwave broadcast band
        let drm = Kind::Drm { small: false };
        for (lo, hi) in [
            (3200, 3400),
            (3900, 4000),
            (4750, 5060),
            (5800, 6300),
            (7200, 7600),
            (9250, 9990),
            (11_500, 12_160),
            (13_570, 13_870),
            (15_030, 15_825),
            (17_480, 17_900),
            (18_900, 18_970),
            (21_450, 21_850),
        ] {
            for khz in [lo, hi] {
                assert!(band_of(khz as f64 * 1e3, drm).is_some(), "{khz}");
            }
        }
    }

    /// Missing paths are asked for once, computed, and there the next time.
    #[tokio::test]
    async fn paths_are_computed_when_asked_for() {
        let from = (51.5, -1.0);
        let mut a = Asker::test(Some((42.02, -71.96)), NOON);
        // no forecasts at all: nothing is missing either
        assert_eq!(a.forecast(from, 14.1e6, Kind::Cw), None);
        assert!(a.missing.is_empty());
        let mut c = web888_config::Config::default();
        c.propagation.ssn = Some(80.0);
        let req = crate::prop::request(&c, "FN42aa", &BANDS_MHZ, 1_794_916_800.0).unwrap();
        lock(&a.f.store).req = Some(req);
        assert_eq!(a.forecast(from, 14.1e6, Kind::Cw), None);
        assert_eq!(a.forecast(from, 7.1e6, Kind::Cw), None);
        assert_eq!(a.forecast(from, 1.9e6, Kind::Cw), None);
        assert_eq!(a.missing, [((51, -1), Kind::Cw)]);
        let drm = Kind::Drm { small: false };
        assert_eq!(a.forecast(from, 15.4e6, drm), None);
        let f = a.f;
        assert_eq!(a.finish(), 2);
        for _ in 0..500 {
            if !f.computing.load(Relaxed) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut a = Asker {
            f,
            here: None,
            now: NOON,
            missing: Vec::new(),
        };
        let v = a.forecast(from, 14.1e6, Kind::Cw).unwrap();
        assert!((0.0..=1.0).contains(&v));
        // across the Atlantic at noon: 20 m, not 80 m
        assert!(v > a.forecast(from, 3.6e6, Kind::Cw).unwrap());
        // a broadcaster's is on its own bands
        let v = a.forecast(from, 15.4e6, drm).unwrap();
        assert!(v > a.forecast(from, 3.3e6, drm).unwrap());
        assert_eq!(a.finish(), 0);
    }
}
