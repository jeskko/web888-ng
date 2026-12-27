// SPDX-License-Identifier: GPL-3.0-or-later
//! The board GPS's checks ([`web888_gps::watch`]) kept running: each
//! second's state with what they compare it to (chrony's other sources,
//! the board oscillator's error from [`crate::extclk`]), the warnings to
//! the log, syslog and MQTT, and the station's place learned for
//! `[gps] static_location` kept in the state directory.
//!
//! The place is in `gps-place.json` (`[web] state_dir`), readable by the
//! owner only, and in `GET /api/admin/clock`; never in the log or the
//! metrics. `POST /api/admin/gps/learn` forgets it.

use crate::admin::AdminOnly;
use axum::Json;
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use web888_config::Config;
use web888_gps::watch::{Input, Other, Place, Watch};
use web888_skim::events::{self, Level};

const FILE: &str = "gps-place.json";
/// chrony is asked this often.
const OTHERS_EVERY: Duration = Duration::from_secs(60);
/// The place is saved this often while it is learned.
const SAVE_EVERY: Duration = Duration::from_secs(1800);

/// Asked to learn the place anew.
static LEARN: AtomicBool = AtomicBool::new(false);

/// `POST /api/admin/gps/learn`: the antenna has moved.
pub async fn learn(_: AdminOnly) -> Json<Value> {
    LEARN.store(true, Relaxed);
    Json(json!({ "learning": true }))
}

fn read(dir: &Path) -> Option<Place> {
    let p: Place = serde_json::from_slice(&std::fs::read(dir.join(FILE)).ok()?).ok()?;
    let sane = p.lat.abs() <= 90.0 && p.lon.abs() <= 180.0 && p.spread_m.is_finite();
    (sane && !p.entered).then_some(p)
}

fn write(dir: &Path, p: &Place) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{FILE}.new"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(serde_json::to_string(p)?.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(tmp, dir.join(FILE))
}

/// Keep the checks; on the web runtime.
pub async fn run(
    live: watch::Receiver<Arc<Config>>,
    gps: Arc<Mutex<web888_gps::Status>>,
    dir: PathBuf,
) {
    let t0 = Instant::now();
    let mut w = Watch::default();
    let mut settings = None;
    let mut others: Vec<Other> = Vec::new();
    let mut asked: Option<Instant> = None;
    // the fixes in the place as last saved, and when
    let mut saved = (0u64, Instant::now());
    let mut save_failed = false;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let c = live.borrow().gps.clone();
        if c.device.is_empty() {
            if settings.take().is_some() {
                w = Watch::default();
                gps.lock().unwrap().watch = Default::default();
            }
            continue;
        }
        let again = LEARN.swap(false, Relaxed);
        let now_set = (c.static_location, c.static_position.clone());
        if again || settings.as_ref() != Some(&now_set) {
            if again {
                let _ = std::fs::remove_file(dir.join(FILE));
            }
            // (refused by the admin page; in a hand-written file: learned)
            let entered = c.place().unwrap_or_else(|e| {
                eprintln!("gps: {e}");
                None
            });
            let place = match entered {
                Some((lat, lon, alt)) => Some(Place::entered(lat, lon, alt)),
                None => read(&dir),
            };
            saved = (place.map_or(0, |p| p.fixes), Instant::now());
            w.set_place(c.static_location, place);
            settings = Some(now_set);
        }
        if !c.chrony_refid.is_empty() && asked.is_none_or(|t| t.elapsed() >= OTHERS_EVERY) {
            asked = Some(Instant::now());
            let refid = c.chrony_refid.clone();
            others = tokio::task::spawn_blocking(move || crate::clockview::others(&refid))
                .await
                .unwrap_or_default();
        }
        let s = gps.lock().unwrap().clone();
        let changes = w.tick(&Input {
            now: t0.elapsed().as_secs_f64(),
            unix: web888_skim::unix_now(),
            alive: s.open && s.last_error.is_none() && s.last_sentence.is_some(),
            fix: &s.fix,
            sats: &s.satellites,
            gps_offset_s: s.pps.offset_s.filter(|_| s.fix.valid),
            others: &others,
            oscillator_ppb: crate::extclk::snapshot().and_then(|x| x.oscillator_ppb),
        });
        gps.lock().unwrap().watch = w.report().clone();
        for c in changes {
            let level = if c.warn {
                Level::Warning
            } else {
                Level::Notice
            };
            events::emit(level, "gps", format!("check: {}", c.text));
        }
        if let Some(p) = w.place().filter(|p| !p.entered && p.fixes > saved.0)
            && (p.learned() || saved.1.elapsed() >= SAVE_EVERY)
        {
            let (p, dir) = (*p, dir.clone());
            saved = (p.fixes, Instant::now());
            let r = tokio::task::spawn_blocking(move || write(&dir, &p)).await;
            match r.map_err(std::io::Error::other).and_then(|r| r) {
                Ok(()) if p.learned() => events::emit(
                    Level::Notice,
                    "gps",
                    format!(
                        "the station's place is learned (scatter {:.1} m)",
                        p.spread_m
                    ),
                ),
                Ok(()) => save_failed = false,
                Err(e) if !save_failed => {
                    eprintln!("gps: {FILE}: {e}");
                    save_failed = true;
                }
                Err(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_place_is_kept_for_the_owner() {
        let dir = std::env::temp_dir().join(format!("web888-gpswatch-{}", std::process::id()));
        assert_eq!(read(&dir), None);
        let p = Place {
            lat: 42.5,
            lon: -71.25,
            alt_m: Some(12.0),
            fixes: 7200,
            spread_m: 3.5,
            spread_alt_m: 6.0,
            entered: false,
        };
        write(&dir, &p).unwrap();
        assert_eq!(read(&dir), Some(p));
        let mode = std::fs::metadata(dir.join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::write(dir.join(FILE), "{\"lat\": 420}").unwrap();
        assert_eq!(read(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
