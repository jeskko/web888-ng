// SPDX-License-Identifier: GPL-3.0-or-later
//! Space weather for listeners (`doc/m2-web-ui.md` §13.1), from NOAA
//! SWPC's public files (`[propagation] space_url`): the planetary K index
//! and its forecast, NOAA's storm scales, the solar flux and A index, the
//! solar wind, the Sun's X-rays, and at the receiver and along each
//! region's path to it, aurora and absorption in the D layer, and the
//! highest frequency the F2 layer carries there (GloTEC).
//!
//! Files are fetched only when a request asks for what they hold and the
//! copy here is old: the few figures of the page's status bar
//! (`GET /api/spaceweather`) need two small ones, the propagation panel
//! (`/api/propagation` `space`) all of them. A request is answered at once
//! with what there is; `pending` says that newer is on its way.

use crate::admin;
use crate::session::Shared;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tokio::sync::{Notify, watch};
use web888_config::{Config, Propagation};
use web888_prop::{iono, space};

/// Data older than this (s) isn't shown.
const OLD: f64 = 3.0 * 3600.0;
/// A failed file is tried again after this (s).
const RETRY: f64 = 300.0;
/// Files fetched at a time.
const AT_ONCE: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Scales,
    Indices,
    Kp,
    WindSpeed,
    WindBz,
    Xray,
    Absorption,
    Aurora,
    Ionosphere,
}

struct File {
    what: What,
    path: &'static str,
    /// Fetched again when older (s).
    every: f64,
    /// The largest taken, uncompressed.
    max: usize,
}

const fn file(what: What, path: &'static str, every: f64, max: usize) -> File {
    File {
        what,
        path,
        every,
        max,
    }
}

/// The first [`BRIEF`] are what the status bar shows.
const FILES: [File; 9] = [
    file(What::Scales, "/products/noaa-scales.json", 280.0, 64 << 10),
    file(What::Indices, "/text/wwv.txt", 1700.0, 64 << 10),
    file(
        What::Kp,
        "/products/noaa-planetary-k-index-forecast.json",
        1700.0,
        256 << 10,
    ),
    file(
        What::WindSpeed,
        "/products/summary/solar-wind-speed.json",
        280.0,
        64 << 10,
    ),
    file(
        What::WindBz,
        "/products/summary/solar-wind-mag-field.json",
        280.0,
        64 << 10,
    ),
    file(
        What::Xray,
        "/json/goes/primary/xray-flares-latest.json",
        280.0,
        64 << 10,
    ),
    file(
        What::Absorption,
        "/text/drap_global_frequencies.txt",
        280.0,
        256 << 10,
    ),
    // ~160 kB as it is sent
    file(
        What::Aurora,
        "/json/ovation_aurora_latest.json",
        880.0,
        3 << 20,
    ),
    // 2.5 MB, sent as it is; the name goes on with the time ([`glotec`])
    file(
        What::Ionosphere,
        "/products/glotec/geojson_2d_urt/glotec_icao_",
        1700.0,
        4 << 20,
    ),
];
const BRIEF: usize = 2;

enum Got {
    Scales(space::Scales),
    Indices(space::Indices),
    Kp(Vec<space::KpBin>),
    WindSpeed(space::Reading),
    WindBz(space::Reading),
    Xray(space::Xray),
    Absorption(space::Grid),
    Aurora(space::Grid),
    Ionosphere(iono::Iono),
}

fn parse(what: What, b: &[u8]) -> Result<Got, String> {
    Ok(match what {
        What::Scales => Got::Scales(space::parse_scales(b)?),
        What::Indices => Got::Indices(space::parse_wwv(b)?),
        What::Kp => Got::Kp(space::parse_kp_series(b)?),
        What::WindSpeed => Got::WindSpeed(space::parse_wind_speed(b)?),
        What::WindBz => Got::WindBz(space::parse_wind_bz(b)?),
        What::Xray => Got::Xray(space::parse_xray(b)?),
        What::Absorption => Got::Absorption(space::parse_absorption(b)?),
        What::Aurora => Got::Aurora(space::parse_aurora(b)?),
        What::Ionosphere => Got::Ionosphere(iono::parse_glotec(b)?),
    })
}

/// One of [`FILES`]: what it held, when it was fetched and tried, and why
/// the last try failed.
#[derive(Default)]
struct Kept {
    got: Option<(Got, f64)>,
    tried: f64,
    /// Being fetched.
    busy: bool,
    error: Option<String>,
}

impl Kept {
    fn due(&self, f: &File, now: f64) -> bool {
        let age = |t: f64| now - t;
        self.got.as_ref().is_none_or(|g| age(g.1) >= f.every)
            && (age(self.tried) >= if self.error.is_some() { RETRY } else { f.every })
    }
}

#[derive(Default)]
struct Store {
    kept: [Kept; FILES.len()],
}

struct Space {
    store: Mutex<Store>,
    /// A request came; it wants the panel's files too.
    wake: Notify,
    all: AtomicBool,
}

fn space() -> &'static Space {
    static S: OnceLock<Space> = OnceLock::new();
    S.get_or_init(|| Space {
        store: Mutex::default(),
        wake: Notify::new(),
        all: AtomicBool::new(false),
    })
}

fn lock(s: &Mutex<Store>) -> MutexGuard<'_, Store> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn on(c: &Propagation) -> bool {
    c.enabled && c.fetch
}

/// A measured time that isn't old.
fn fresh(time: &str, now: f64) -> bool {
    crate::freedvrep::iso_time(time).is_some_and(|t| now - t < OLD)
}

impl Store {
    /// Newer is on its way, or will be once asked for.
    fn pending(&self, n: usize, now: f64) -> bool {
        FILES
            .iter()
            .zip(&self.kept)
            .take(n)
            .any(|(f, k)| k.busy || k.due(f, now))
    }

    /// What there is, but nothing [`OLD`]: the status bar's, or with a
    /// receiver and its regions the panel's.
    fn answer(&self, panel: Option<&Paths>, now: f64) -> Value {
        let n = if panel.is_some() { FILES.len() } else { BRIEF };
        let mut v = json!({ "pending": self.pending(n, now) });
        let ends = panel.and_then(|p| p.as_ref());
        for k in &self.kept[..n] {
            let Some((got, _)) = k.got.as_ref().filter(|g| now - g.1 < OLD) else {
                continue;
            };
            // the highest on the way from each region, and at the receiver
            let along = |g: &space::Grid| {
                ends.map(|(rx, from)| {
                    json!({
                        "time": g.time,
                        "here": tenth(g.at(rx.0, rx.1)),
                        "paths": from.iter().map(|t| tenth(g.highest(*t, *rx))).collect::<Vec<f64>>(),
                    })
                })
            };
            match got {
                Got::Scales(s) if fresh(&s.time, now) => v["scales"] = json!(s),
                Got::Indices(i) => v["indices"] = json!(i),
                Got::Kp(k) => v["kp"] = json!(k),
                Got::WindSpeed(r) if fresh(&r.time, now) => v["wind_kms"] = json!(r),
                Got::WindBz(r) if fresh(&r.time, now) => v["bz_nt"] = json!(r),
                Got::Xray(x) if fresh(&x.time, now) => v["xray"] = json!(x),
                Got::Absorption(g) if fresh(&g.time, now) => v["absorbed_mhz"] = json!(along(g)),
                Got::Aurora(g) if fresh(&g.time, now) => v["aurora_pct"] = json!(along(g)),
                Got::Ionosphere(i) if fresh(&i.time, now) => {
                    v["muf"] = json!(ends.map(|(rx, from)| {
                        let paths = from.iter().map(|t| i.path(*t, *rx).map(rounded));
                        json!({ "time": i.time, "paths": paths.collect::<Vec<_>>() })
                    }))
                }
                _ => {}
            }
        }
        if panel.is_some() {
            let errors: Vec<&String> = self.kept.iter().filter_map(|k| k.error.as_ref()).collect();
            v["errors"] = json!(errors);
        }
        v
    }
}

fn rounded(m: iono::PathMuf) -> iono::PathMuf {
    iono::PathMuf {
        mhz: tenth(m.mhz),
        whole: m.whole,
        usual_pct: m.usual_pct.round(),
    }
}

fn tenth(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// The receiver, and where the forecast's paths start; none when the
/// receiver's place is unknown.
pub(crate) type Paths = Option<((f64, f64), Vec<(f64, f64)>)>;

/// The space weather for a listener, who thereby asks for newer: for the
/// panel with `panel`, else for the status bar. None when it is off.
pub(crate) fn ask(c: &Propagation, panel: Option<&Paths>) -> Option<Value> {
    if !on(c) {
        return None;
    }
    let s = space();
    let v = lock(&s.store).answer(panel, unix_now());
    if v["pending"] == true {
        if panel.is_some() {
            s.all.store(true, Relaxed);
        }
        s.wake.notify_one();
    }
    Some(v)
}

/// `GET /api/spaceweather`: the figures of the status bar.
pub(crate) async fn brief(State(sh): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if !admin::may_read(&sh, &headers) {
        return (StatusCode::UNAUTHORIZED, "login required").into_response();
    }
    let c = sh.live.borrow().propagation.clone();
    let mut v = ask(&c, None).unwrap_or_else(|| json!({ "pending": false }));
    v["enabled"] = json!(on(&c));
    if on(&c) {
        v["kp_now"] = crate::prop::kp_now();
    }
    Json(v).into_response()
}

/// Fetches what requests ask for; on the web runtime.
pub async fn run(live: watch::Receiver<Arc<Config>>) {
    let s = space();
    loop {
        s.wake.notified().await;
        let c = live.borrow().propagation.clone();
        if !on(&c) {
            continue;
        }
        let n = if s.all.swap(false, Relaxed) {
            FILES.len()
        } else {
            BRIEF
        };
        let now = unix_now();
        let due: Vec<usize> = {
            let mut st = lock(&s.store);
            let due: Vec<usize> = (0..n).filter(|&i| st.kept[i].due(&FILES[i], now)).collect();
            for &i in &due {
                (st.kept[i].tried, st.kept[i].busy) = (now, true);
            }
            due
        };
        futures_util::stream::iter(due)
            .map(|i| {
                let c = &c;
                async move { (i, get(c, &FILES[i]).await) }
            })
            .buffer_unordered(AT_ONCE)
            .for_each(|(i, r)| async move {
                let mut st = lock(&s.store);
                let k = &mut st.kept[i];
                k.busy = false;
                match r {
                    Ok(g) => (k.got, k.error) = (Some((g, unix_now())), None),
                    Err(e) => {
                        // (once: it may stay so for long)
                        if k.error.is_none() {
                            eprintln!("space weather: {}: {e}", FILES[i].path);
                        }
                        k.error = Some(e);
                    }
                }
            })
            .await;
    }
}

async fn get(c: &Propagation, f: &'static File) -> Result<Got, String> {
    let base = c.space_url.trim_end_matches('/');
    let paths = if f.what == What::Ionosphere {
        glotec(f.path, unix_now())
    } else {
        vec![f.path.to_string()]
    };
    let mut b = Err(String::new());
    for p in paths {
        b = crate::dxspots::fetch_gzip(&format!("{base}{p}"), &c.ca_file, "*/*", f.max).await;
        // (not there yet, or left out: the one before)
        if !matches!(&b, Err(e) if e.ends_with("HTTP 404")) {
            break;
        }
    }
    let b = b?;
    tokio::task::spawn_blocking(move || parse(f.what, &crate::dxspots::gunzip(b, f.max)?))
        .await
        .map_err(|e| e.to_string())?
}

/// The newest GloTEC files there may be, the newest first: one for every
/// ten minutes (at 5, 15...), there about 25 minutes later.
fn glotec(prefix: &str, now: f64) -> Vec<String> {
    let newest = ((now - 21.0 * 60.0 - 300.0) / 600.0).floor() * 600.0 + 300.0;
    (0..4)
        .map(|i| {
            let t = web888_skim::utc::utc(newest - 600.0 * f64::from(i));
            format!(
                "{prefix}{:04}{:02}{:02}T{:02}{:02}00Z.geojson",
                t.year, t.month, t.day, t.hour, t.min
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_798_315_500.0; // 2026-12-26 20:05 UTC

    fn with(i: usize, body: &str, at: f64) -> Store {
        let mut s = Store::default();
        s.kept[i].got = Some((parse(FILES[i].what, body.as_bytes()).unwrap(), at));
        s.kept[i].tried = at;
        s
    }

    #[test]
    fn a_file_is_due_when_old_and_after_a_failure_later() {
        let f = &FILES[0];
        let mut k = Kept::default();
        assert!(k.due(f, NOW));
        k.tried = NOW;
        // being fetched
        assert!(!k.due(f, NOW + 1.0));
        k.error = Some("no answer".into());
        assert!(!k.due(f, NOW + RETRY - 1.0));
        assert!(k.due(f, NOW + RETRY));
    }

    #[test]
    fn the_bar_needs_only_the_small_files() {
        let mut s = with(1, "Solar flux 96 and estimated planetary A-index 14.", NOW);
        s.kept[0].tried = NOW;
        s.kept[0].busy = true;
        assert_eq!(s.answer(None, NOW)["pending"], true);
        s.kept[0].busy = false;
        let v = s.answer(None, NOW);
        assert_eq!(v["pending"], false);
        assert_eq!(v["indices"]["sfi"], 96.0);
        assert!(v.get("errors").is_none());
        // the panel wants more
        assert_eq!(s.answer(Some(&None), NOW)["pending"], true);
        // too old to show
        assert!(s.answer(None, NOW + OLD).get("indices").is_none());
    }

    #[test]
    fn what_was_measured_long_ago_is_left_out() {
        let i = FILES.iter().position(|f| f.what == What::WindBz).unwrap();
        let body = |t: &str| format!(r#"[{{"bz_gsm":-12,"time_tag":"{t}"}}]"#);
        let v = with(i, &body("2026-12-26T20:01:00Z"), NOW).answer(Some(&None), NOW);
        assert_eq!(v["bz_nt"]["value"], -12.0);
        let v = with(i, &body("2026-12-26T10:01:00Z"), NOW).answer(Some(&None), NOW);
        assert!(v.get("bz_nt").is_none());
    }

    #[test]
    fn absorption_here_and_on_the_paths() {
        let i = FILES
            .iter()
            .position(|f| f.what == What::Absorption)
            .unwrap();
        let body = "# Product Valid At : 2026-12-26 20:02 UTC\n -135 -45 45 135\n\
                    45 | 1 2 3 4\n0 | 5 6 7 8\n-45 | 9 9 9 9\n";
        let s = with(i, body, NOW);
        let ends = Some(((45.0, 45.0), vec![(0.0, 45.0), (45.0, 50.0)]));
        let v = s.answer(Some(&ends), NOW);
        assert_eq!(v["absorbed_mhz"]["here"], 3.0);
        assert_eq!(v["absorbed_mhz"]["paths"], json!([7.0, 3.0]));
        // no place, no figures for it
        assert_eq!(s.answer(Some(&None), NOW)["absorbed_mhz"], Value::Null);
    }

    #[test]
    fn the_ionospheres_files_by_time() {
        // 20:05: the one of 19:35 may be the newest
        let f = glotec("/g_", NOW);
        assert_eq!(f[0], "/g_20261226T193500Z.geojson");
        assert_eq!(f[3], "/g_20261226T190500Z.geojson");
        // over midnight
        assert_eq!(
            glotec("", NOW + 4.25 * 3600.0)[0],
            "20261226T235500Z.geojson"
        );
    }
}
