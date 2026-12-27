// SPDX-License-Identifier: GPL-3.0-or-later
//! The stations on the FreeDV Reporter (`[freedv]`), for the FreeDV panel:
//! which ones are on the air, where, and the chance of hearing them here.
//!
//! The reporter (<https://qso.freedv.org>, source:
//! <https://bitbucket.org/tmiw/freedv-reporter>) is a Socket.IO server.
//! FreeDV programs tell it their frequency, when they transmit and whom
//! they hear; anyone may follow in its "view" role, as its own page does.
//! That is all web888d does: it sends nothing but that role and its
//! User-Agent. One connection, whatever the number of listeners, and only
//! while somebody asks: each `GET /api/freedv/stations` keeps it for
//! [`KEEP`].
//!
//! The chance of hearing each comes from [`crate::chance`]: the forecast
//! for its path, and the reporter's reception reports from receivers near
//! this one.

use crate::admin;
use crate::chance::{Asker, Chance, Kind, Near};
use crate::dxspots::{Base, connector};
use crate::session::Shared;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use web888_config::{Config, FreedvReporter};
use web888_prop as prop;

/// The connection stays this long after the last request.
const KEEP: Duration = Duration::from_secs(60);
const FIRST_RETRY: Duration = Duration::from_secs(10);
const LAST_RETRY: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Silent this long, the connection is dead (the server pings every 5 s),
/// or longer when the server says it pings less often ([`idle`]).
const IDLE: Duration = Duration::from_secs(30);
const MAX_IDLE: Duration = Duration::from_secs(300);
/// Limits on what the server can make us hold.
const MAX_MESSAGE: usize = 4 << 20;
const MAX_STATIONS: usize = 2000;
const MAX_HEARD: usize = 2000;
const MAX_HEARERS: usize = 200;
/// Of all stations together (some 5 MB at most).
const MAX_REPORTS: usize = 20_000;
const MAX_TEXT: usize = 24;
/// Stations that transmitted within this (s) are listed.
const LISTED: f64 = 3600.0;
/// Reception reports count for this long (s).
const HEARD: f64 = 600.0;

/// A station connected to the reporter.
#[derive(Clone, Debug, Default, PartialEq)]
struct Station {
    call: String,
    grid: String,
    /// The dial (Hz); 0: not said.
    hz: f64,
    /// "usb", "lsb" or "" (not said).
    side: &'static str,
    mode: String,
    tx: bool,
    /// When it last transmitted (Unix time); 0: not since it connected.
    last_tx: f64,
}

/// A receiver's report of a station.
#[derive(Clone, Debug, PartialEq)]
struct Hearer {
    grid: String,
    snr: f64,
    time: f64,
}

#[derive(Default)]
struct Store {
    /// By the server's connection id.
    stations: HashMap<String, Station>,
    /// By the station heard, then the receiver.
    heard: HashMap<String, HashMap<String, Hearer>>,
}

/// What is followed, and how the connection is doing.
#[derive(Default)]
pub struct Reporter {
    store: Mutex<Store>,
    /// When a listener last asked.
    asked: Mutex<Option<Instant>>,
    wake: Notify,
    pub connected: AtomicBool,
    pub errors: AtomicU64,
    last_error: Mutex<Option<String>>,
}

pub fn global() -> &'static Reporter {
    static G: OnceLock<Reporter> = OnceLock::new();
    G.get_or_init(Reporter::default)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// "2026-12-26T16:29:34.356524+00:00" (always UTC there) as Unix time.
pub(crate) fn iso_time(s: &str) -> Option<f64> {
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, min, sec) = (n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // days from 1970-01-01, the year starting in March
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
    Some((days * 86_400 + h * 3600 + min * 60 + sec) as f64)
}

/// A field's text, printable and of a bounded length.
fn text(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect()
}

/// A locator's place; longer ones are cut to 6 characters.
fn place(grid: &str) -> Option<(f64, f64)> {
    let g = match grid.len() {
        0..=5 => grid.get(..4)?,
        _ => grid.get(..6)?,
    };
    crate::kiwi::locator_pos(g).or_else(|| crate::kiwi::locator_pos(grid.get(..4)?))
}

impl Store {
    /// One of the server's events.
    fn event(&mut self, name: &str, d: &Value, now: f64) {
        match name {
            "bulk_update" => {
                for e in d.as_array().into_iter().flatten() {
                    if let (Some(n), Some(d)) = (e.get(0).and_then(Value::as_str), e.get(1))
                        && n != "bulk_update"
                    {
                        self.event(n, d, now);
                    }
                }
            }
            "remove_connection" => {
                if let Some(sid) = d.get("sid").and_then(Value::as_str) {
                    self.stations.remove(sid);
                }
            }
            "new_connection" | "freq_change" | "tx_report" => self.station(name, d, now),
            "rx_report" => self.report(d, now),
            // chat, messages: not ours
            _ => {}
        }
    }

    fn station(&mut self, name: &str, d: &Value, now: f64) {
        let Some(sid) = d.get("sid").and_then(Value::as_str) else {
            return;
        };
        let call = text(d, "callsign").to_ascii_uppercase();
        if call.is_empty() || sid.len() > 64 {
            return;
        }
        if !self.stations.contains_key(sid) && self.stations.len() >= MAX_STATIONS {
            return;
        }
        let s = self.stations.entry(sid.to_string()).or_default();
        s.call = call;
        s.grid = text(d, "grid_square");
        match name {
            "freq_change" => {
                let hz = d.get("freq").and_then(Value::as_f64).unwrap_or(0.0);
                s.hz = if hz > 0.0 { hz } else { 0.0 };
                s.side = match d.get("sideband").and_then(Value::as_str) {
                    Some("USB") => "usb",
                    Some("LSB") => "lsb",
                    _ => "",
                };
            }
            "tx_report" => {
                s.mode = text(d, "mode");
                s.tx = d.get("transmitting").and_then(Value::as_bool) == Some(true);
                let last = d
                    .get("last_tx")
                    .and_then(Value::as_str)
                    .and_then(iso_time)
                    .unwrap_or(0.0);
                s.last_tx = if s.tx {
                    now
                } else {
                    s.last_tx.max(last.min(now))
                };
            }
            _ => {}
        }
    }

    fn report(&mut self, d: &Value, now: f64) {
        let (call, by) = (
            text(d, "callsign").to_ascii_uppercase(),
            text(d, "receiver_callsign").to_ascii_uppercase(),
        );
        let Some(snr) = d.get("snr").and_then(Value::as_f64) else {
            return;
        };
        if call.is_empty() || by.is_empty() {
            return;
        }
        if !self.heard.contains_key(&call) && self.heard.len() >= MAX_HEARD {
            return;
        }
        let known = self.heard.get(&call);
        if !known.is_some_and(|of| of.contains_key(&by))
            && (known.is_some_and(|of| of.len() >= MAX_HEARERS)
                || self.heard.values().map(HashMap::len).sum::<usize>() >= MAX_REPORTS)
        {
            return;
        }
        let of = self.heard.entry(call).or_default();
        let grid = text(d, "receiver_grid_square");
        of.insert(
            by,
            Hearer {
                grid,
                snr,
                time: now,
            },
        );
    }

    /// Drops reports older than [`HEARD`].
    fn prune(&mut self, now: f64) {
        self.heard.retain(|_, by| {
            by.retain(|_, h| now - h.time < HEARD);
            !by.is_empty()
        });
    }

    /// The stations in `lo..=hi` Hz that transmit or did lately, once per
    /// call and frequency.
    fn listed(&self, lo: f64, hi: f64, now: f64) -> Vec<&Station> {
        let mut v: Vec<&Station> = self
            .stations
            .values()
            .filter(|s| s.hz > 0.0 && (lo..=hi).contains(&s.hz))
            .filter(|s| s.tx || now - s.last_tx < LISTED)
            .collect();
        v.sort_by(|a, b| {
            (b.tx, b.last_tx)
                .partial_cmp(&(a.tx, a.last_tx))
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.call.cmp(&b.call))
        });
        let mut seen = HashSet::new();
        v.retain(|s| seen.insert((s.call.as_str(), s.hz as i64)));
        v
    }
}

impl Reporter {
    pub fn len(&self) -> usize {
        lock(&self.store).stations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A listener wants the stations: how long since the last one did.
    fn ask(&self) {
        *lock(&self.asked) = Some(Instant::now());
        self.wake.notify_one();
    }

    fn wanted(&self) -> bool {
        lock(&self.asked).is_some_and(|t| t.elapsed() < KEEP)
    }

    fn clear(&self) {
        *lock(&self.store) = Store::default();
    }

    /// The answer to a listener, for a receiver of `lo..=hi` Hz.
    fn answer(&self, a: &mut Asker, lo: f64, hi: f64, now: f64) -> Vec<Value> {
        let st = lock(&self.store);
        st.listed(lo, hi, now)
            .into_iter()
            .map(|s| {
                let at = place(&s.grid);
                let way = a
                    .here
                    .zip(at)
                    .map(|(h, p)| prop::distance_bearing(h.0, h.1, p.0, p.1));
                let heard: Vec<(&String, &Hearer)> = st
                    .heard
                    .get(&s.call)
                    .into_iter()
                    .flatten()
                    .filter(|(_, h)| now - h.time < HEARD)
                    .collect();
                // the best report from a receiver near this one
                let near = heard
                    .iter()
                    .filter_map(|(by, h)| {
                        Some(Near {
                            by: by.to_string(),
                            km: a.near(place(&h.grid)?)?,
                            snr: Some(h.snr),
                            ago: (now - h.time).round(),
                        })
                    })
                    .max_by(|a, b| a.snr.partial_cmp(&b.snr).unwrap_or(Ordering::Equal));
                let forecast = at.and_then(|p| a.forecast(p, s.hz, Kind::Rade));
                json!({
                    "call": s.call,
                    "grid": s.grid,
                    "hz": s.hz,
                    "sideband": (!s.side.is_empty()).then_some(s.side),
                    "mode": s.mode,
                    "tx": s.tx,
                    "ago": if s.tx { 0.0 } else { (now - s.last_tx).round() },
                    "km": way.map(|w| w.0.round()),
                    "bearing": way.map(|w| w.1.round()),
                    "chance": Chance::new(forecast, near),
                    "heard_by": heard.len(),
                })
            })
            .collect()
    }
}

pub fn routes() -> Router<Arc<Shared>> {
    Router::new().route("/api/freedv/stations", get(stations))
}

async fn stations(State(sh): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if !admin::may_read(&sh, &headers) {
        return (StatusCode::UNAUTHORIZED, "login required").into_response();
    }
    let c = sh.live.borrow().clone();
    if !c.freedv.enabled {
        return Json(json!({ "enabled": false, "connected": false, "stations": [] }))
            .into_response();
    }
    let g = global();
    g.ask();
    let now = unix_now();
    let mut a = Asker::new(&sh, now);
    let list = g.answer(&mut a, sh.radio.rf_lo, sh.radio.rf_hi, now);
    a.finish();
    let connected = g.connected.load(Relaxed);
    Json(json!({
        "enabled": true,
        "connected": connected,
        "error": if connected { None } else { lock(&g.last_error).clone() },
        "online": g.len(),
        "stations": list,
    }))
    .into_response()
}

/// Follows the reporter as `[freedv]` says (live), while somebody asks.
/// Runs until the configuration's sender is gone.
pub async fn run(mut live: watch::Receiver<Arc<Config>>) {
    let g = global();
    let mut retry = FIRST_RETRY;
    let mut warned = String::new();
    loop {
        let c = live.borrow_and_update().freedv.clone();
        if !c.enabled || !g.wanted() {
            g.clear();
            *lock(&g.last_error) = None;
            retry = FIRST_RETRY;
            tokio::select! {
                _ = g.wake.notified() => {}
                r = live.changed() => if r.is_err() { return },
            }
            continue;
        }
        let r = tokio::select! {
            r = follow(g, &c) => r,
            r = live.wait_for(|n| n.freedv != c) => {
                if r.is_err() {
                    return;
                }
                Ok(())
            }
        };
        if g.connected.swap(false, Relaxed) {
            retry = FIRST_RETRY;
        }
        let Err(e) = r else {
            g.clear();
            continue;
        };
        // what was known is out of date by the next connection
        g.clear();
        g.errors.fetch_add(1, Relaxed);
        *lock(&g.last_error) = Some(e.clone());
        let w = format!("freedv: {}: {e}", c.server);
        if w != warned {
            eprintln!("{w}; trying again in {} s", retry.as_secs());
            warned = w;
        }
        tokio::select! {
            _ = tokio::time::sleep(retry) => {}
            r = live.wait_for(|n| n.freedv != c) => if r.is_err() { return },
        }
        retry = (retry * 2).min(LAST_RETRY);
    }
}

/// How long the server may be silent, from its Engine.IO open packet (the
/// JSON after the 0): its ping's interval and timeout, in ms.
fn idle(open: &str) -> Duration {
    let v: Value = serde_json::from_str(open).unwrap_or_default();
    let ms = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    let said = ms("pingInterval").saturating_add(ms("pingTimeout"));
    Duration::from_millis(said).clamp(IDLE, MAX_IDLE)
}

/// One connection: until nobody wants it (Ok) or it fails.
async fn follow(g: &Reporter, c: &FreedvReporter) -> Result<(), String> {
    let base = Base::parse(&c.server)?;
    let tls = if base.tls {
        Some(connector(&c.ca_file)?)
    } else {
        None
    };
    let io = base.open(tls.as_ref()).await?;
    let mut req = format!(
        "ws{}://{}{}/socket.io/?EIO=4&transport=websocket",
        if base.tls { "s" } else { "" },
        base.authority(),
        base.prefix
    )
    .into_client_request()
    .map_err(|e| e.to_string())?;
    req.headers_mut().insert(
        "User-Agent",
        axum::http::HeaderValue::from_static(concat!(
            "web888d/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/jeskko/web888-ng)"
        )),
    );
    let limits = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let (mut ws, _) = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio_tungstenite::client_async_with_config(req, io, Some(limits)),
    )
    .await
    .map_err(|_| "no answer".to_string())?
    .map_err(|e| e.to_string())?;
    let mut pruned = Instant::now();
    let mut silent = IDLE;
    loop {
        let m = tokio::time::timeout(silent, ws.next())
            .await
            .map_err(|_| "went silent".to_string())?
            .ok_or("closed by the server")?
            .map_err(|e| e.to_string())?;
        let t = match &m {
            Message::Text(t) => t.as_str(),
            Message::Close(_) => return Err("closed by the server".into()),
            _ => continue,
        };
        // Engine.IO: 0 open, 2 ping, 4 a Socket.IO packet: 0 connected,
        // 1 disconnected, 2 an event, 4 refused
        let reply = match t.as_bytes() {
            [b'0', ..] => {
                silent = idle(&t[1..]);
                Some(format!(
                    "40{}",
                    json!({ "role": "view", "protocol_version": 2 })
                ))
            }
            [b'2', ..] => Some("3".to_string()),
            [b'4', b'0', ..] => {
                g.connected.store(true, Relaxed);
                None
            }
            [b'4', b'1', ..] => return Err("closed by the server".into()),
            [b'4', b'4', ..] => return Err("refused by the server".into()),
            [b'4', b'2', ..] => {
                if let Ok(v) = serde_json::from_str::<Value>(&t[2..])
                    && let Some(name) = v.get(0).and_then(Value::as_str)
                {
                    let d = v.get(1).unwrap_or(&Value::Null);
                    lock(&g.store).event(name, d, unix_now());
                }
                None
            }
            _ => None,
        };
        if let Some(r) = reply {
            tokio::time::timeout(IDLE, ws.send(Message::text(r)))
                .await
                .map_err(|_| "went silent".to_string())?
                .map_err(|e| e.to_string())?;
        }
        if pruned.elapsed() > Duration::from_secs(10) {
            pruned = Instant::now();
            lock(&g.store).prune(unix_now());
            if !g.wanted() {
                let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_798_300_800.0; // 2026-12-26 16:00 UTC

    fn station(sid: &str, call: &str, grid: &str, hz: f64, side: &str, tx: bool) -> Value {
        json!([
            ["new_connection", { "sid": sid, "callsign": call, "grid_square": grid, "rx_only": false }],
            ["freq_change", { "sid": sid, "callsign": call, "grid_square": grid, "freq": hz, "sideband": side }],
            ["tx_report", { "sid": sid, "callsign": call, "grid_square": grid, "mode": "RADEV2",
                "transmitting": tx, "last_tx": "2026-12-26T15:50:00.356524+00:00" }],
        ])
    }

    fn heard(call: &str, by: &str, grid: &str, snr: i32) -> Value {
        json!({ "sid": "x", "callsign": call, "receiver_callsign": by,
                "receiver_grid_square": grid, "snr": snr, "mode": "RADEV2" })
    }

    #[test]
    fn times_of_the_server() {
        assert_eq!(iso_time("1970-01-01T00:00:00+00:00"), Some(0.0));
        assert_eq!(iso_time("2026-12-26T16:00:00.5+00:00"), Some(NOW));
        assert_eq!(iso_time("2028-02-29T00:00:00"), Some(1_835_395_200.0));
        assert_eq!(iso_time("soon"), None);
        assert_eq!(iso_time("2026-13-01T00:00:00"), None);
        assert_eq!(iso_time("２026"), None);
    }

    #[test]
    fn stations_come_change_and_go() {
        let g = Reporter::default();
        {
            let mut s = lock(&g.store);
            s.event(
                "bulk_update",
                &station("a", "N0CALL", "FN42aa", 14_236_000.0, "USB", false),
                NOW,
            );
            s.event(
                "bulk_update",
                &station("b", "N1CALL", "fn31pr", 7_177_000.0, "", true),
                NOW,
            );
            // no frequency said, not in range, one that never transmitted
            s.event(
                "bulk_update",
                &station("e", "N4CALL", "FN42", 0.0, "", true),
                NOW,
            );
            s.event(
                "bulk_update",
                &station("c", "N2CALL", "FN42", 10_489_640_000.0, "USB", true),
                NOW,
            );
            s.event(
                "new_connection",
                &json!({ "sid": "d", "callsign": "N3CALL", "grid_square": "" }),
                NOW,
            );
        }
        assert_eq!(g.len(), 5);
        let here = crate::kiwi::locator_pos("FN42aa");
        let ask = |here, now| g.answer(&mut Asker::test(here, now), 0.0, 30e6, now);
        let l = ask(here, NOW);
        // the one transmitting first
        let calls: Vec<&str> = l.iter().map(|s| s["call"].as_str().unwrap()).collect();
        assert_eq!(calls, ["N1CALL", "N0CALL"]);
        assert_eq!(l[0]["sideband"], Value::Null);
        assert_eq!(l[0]["ago"], 0.0);
        assert!((50.0..200.0).contains(&l[0]["km"].as_f64().unwrap()));
        assert_eq!(l[1]["sideband"], "usb");
        assert_eq!(l[1]["ago"], 600.0);
        assert_eq!(l[1]["km"], 0.0);
        // the over ends: that was now
        let mut s = lock(&g.store);
        s.event(
            "tx_report",
            &json!({ "sid": "b", "callsign": "N1CALL", "grid_square": "FN31",
            "mode": "RADEV2", "transmitting": false, "last_tx": null }),
            NOW + 5.0,
        );
        assert_eq!((s.stations["b"].tx, s.stations["b"].last_tx), (false, NOW));
        s.event("remove_connection", &json!({ "sid": "b" }), NOW);
        assert!(!s.stations.contains_key("b"));
        // an hour later none is listed
        assert!(s.listed(0.0, 30e6, NOW + 3600.0).is_empty());
    }

    #[test]
    fn reports_of_receivers_near_here() {
        let g = Reporter::default();
        {
            let mut s = lock(&g.store);
            s.event(
                "bulk_update",
                &station("a", "N0CALL", "DM43", 14_236_000.0, "USB", true),
                NOW,
            );
            s.event("rx_report", &heard("N0CALL", "K1A", "FN31", 3), NOW);
            s.event("rx_report", &heard("N0CALL", "K1B", "FN41aa22", 7), NOW);
            s.event("rx_report", &heard("N0CALL", "K9A", "CN87", 15), NOW);
            s.event("rx_report", &heard("", "K9A", "CN87", 15), NOW);
        }
        let here = crate::kiwi::locator_pos("FN42aa");
        let ask = |here, now| g.answer(&mut Asker::test(here, now), 0.0, 30e6, now);
        let l = ask(here, NOW + 60.0);
        assert_eq!(l[0]["heard_by"], 3);
        assert_eq!(
            (
                &l[0]["chance"]["near"]["by"],
                &l[0]["chance"]["near"]["snr"]
            ),
            (&json!("K1B"), &json!(7.0))
        );
        // out of date
        let l = ask(here, NOW + 700.0);
        assert_eq!(
            (&l[0]["heard_by"], &l[0]["chance"]["near"]),
            (&json!(0), &Value::Null)
        );
        lock(&g.store).prune(NOW + 700.0);
        assert!(lock(&g.store).heard.is_empty());
        // no place known: no distances
        let l = ask(None, NOW);
        assert_eq!(
            (&l[0]["km"], &l[0]["chance"]["near"]),
            (&Value::Null, &Value::Null)
        );
    }

    #[test]
    fn a_server_cant_fill_the_memory() {
        let mut s = Store::default();
        for i in 0..MAX_STATIONS + 10 {
            let e = json!({ "sid": format!("s{i}"), "callsign": "N0CALL".repeat(100) });
            s.event("new_connection", &e, NOW);
        }
        assert_eq!(s.stations.len(), MAX_STATIONS);
        assert_eq!(s.stations["s1"].call.len(), MAX_TEXT);
        for i in 0..MAX_HEARERS + 10 {
            s.event(
                "rx_report",
                &heard("N0CALL", &format!("K{i}"), "FN31", 1),
                NOW,
            );
        }
        assert_eq!(s.heard["N0CALL"].len(), MAX_HEARERS);
        // many stations, each heard by many
        let all = |s: &Store| s.heard.values().map(HashMap::len).sum::<usize>();
        for i in 0..MAX_REPORTS + 1000 {
            let e = heard(
                &format!("N{}", i / 100),
                &format!("K{}", i % 100),
                "FN31",
                1,
            );
            s.event("rx_report", &e, NOW);
        }
        assert_eq!(all(&s), MAX_REPORTS);
        // what is known is still brought up to date, and room is made
        s.event("rx_report", &heard("N0CALL", "K1", "FN31", 9), NOW + 1.0);
        assert_eq!(s.heard["N0CALL"]["K1"].snr, 9.0);
        s.prune(NOW + HEARD);
        assert_eq!(all(&s), 1);
    }

    #[test]
    fn as_silent_as_the_server_says() {
        let s = |t| idle(t).as_secs();
        assert_eq!(s(r#"{"pingInterval":5000,"pingTimeout":5000}"#), 30);
        assert_eq!(s(r#"{"pingInterval":25000,"pingTimeout":20000}"#), 45);
        assert_eq!(
            s(r#"{"pingInterval":18446744073709551615,"pingTimeout":9}"#),
            300
        );
        assert_eq!(s("?"), 30);
    }

    /// A reporter of our own: the handshake, the pings, an event.
    #[tokio::test]
    async fn follows_a_server() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = l.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let mut say = async |t: String, answers: bool| {
                ws.send(Message::text(t)).await.unwrap();
                if answers {
                    ws.next()
                        .await
                        .unwrap()
                        .unwrap()
                        .to_text()
                        .unwrap()
                        .to_string()
                } else {
                    String::new()
                }
            };
            let hello = say(r#"0{"sid":"x","pingInterval":5000}"#.into(), true).await;
            say(r#"40{"sid":"y"}"#.into(), false).await;
            let ev = json!([
                "bulk_update",
                station("a", "N0CALL", "FN42", 14_236_000.0, "USB", true)
            ]);
            say(format!("42{ev}"), false).await;
            let pong = say("2".into(), true).await;
            say("41".into(), false).await;
            (hello, pong)
        });
        let g = Reporter::default();
        let c = FreedvReporter {
            enabled: true,
            server: format!("http://{addr}"),
            ..Default::default()
        };
        assert_eq!(follow(&g, &c).await, Err("closed by the server".into()));
        assert!(g.connected.load(Relaxed));
        assert_eq!(g.len(), 1);
        let (hello, pong) = server.await.unwrap();
        assert_eq!(hello, r#"40{"role":"view","protocol_version":2}"#);
        assert_eq!(pong, "3");
    }
}
