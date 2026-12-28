// SPDX-License-Identifier: GPL-3.0-or-later
//! Live DX spots (`[dxspots]`): web888d follows a Spothole server
//! (<https://spothole.app>, an aggregator of DX clusters and outdoor
//! activity programmes; API: its `/apidocs`) and serves the spots in the
//! receiver's range as the `dx` labels of `/api/markers`.
//!
//! One connection per receiver, whatever the number of listeners, as
//! Spothole asks of its clients: at start (and after each reconnect) the
//! spots of the last `max_age_minutes` (`GET /spots`), then each new one
//! as it comes (`GET /spots/stream`, server-sent events). A failure waits
//! 30 s before the next try, doubling up to 10 min; the User-Agent names
//! web888d. Nothing is sent to Spothole but these requests.
//!
//! HTTP/1.1 is spoken here (a request, a response with a length, chunks
//! or up to the close): enough for this API, without an HTTP client
//! crate. [`fetch`] lends it to other one-off requests (the OS update
//! check).

use crate::chance::{Asker, Chance, Kind, Near};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::watch;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};
use web888_config::{Config, DxSpots};
use web888_markers::{Marker, Tune};

/// The roots used when neither `ca_file` nor the system has any.
const BUILTIN_ROOTS: &[u8] = include_bytes!("../data/isrg-roots.pem");
/// System CA bundles, the first found.
const SYSTEM_ROOTS: [&str; 3] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/cert.pem",
];
const FIRST_RETRY: Duration = Duration::from_secs(30);
const LAST_RETRY: Duration = Duration::from_secs(600);
/// A connection that lasted this long was a good one: the next failure
/// waits the first delay again.
const GOOD_RUN: Duration = Duration::from_secs(300);
/// The stream is given up (and opened again) after this long silent.
const IDLE: Duration = Duration::from_secs(600);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Most spots held, and the biggest backlog read.
const KEEP: usize = 10_000;
const MAX_BODY: usize = 16 << 20;
/// A whole body (the backlog, a fetched file) within this.
const BODY_TIMEOUT: Duration = Duration::from_secs(120);
/// A chunked body's size line at most (a size, maybe extensions).
const MAX_CHUNK_LINE: usize = 256;
/// An event stream's line and event at most (a spot is about 1 KiB).
const MAX_SSE_LINE: usize = 64 << 10;
const MAX_SSE_DATA: usize = 256 << 10;
/// Each text of a spot kept, characters at most; references at most.
const MAX_FIELD: usize = 256;
const MAX_REFS: usize = 16;
/// Countries (DXCC numbers) too wide for their middle to say anything
/// about a path: the USA, Canada, Russia (both parts), Australia, Brazil,
/// China, Argentina, Antarctica, India, Kazakhstan, Greenland.
const WIDE: [u64; 12] = [291, 1, 54, 15, 150, 108, 318, 100, 13, 324, 130, 237];

/// A spot as kept here.
#[derive(Clone, Debug, PartialEq)]
pub struct DxSpot {
    pub id: String,
    /// When spotted, Unix time.
    pub time: f64,
    pub hz: f64,
    pub band: String,
    pub dx: String,
    pub de: String,
    /// "CW", "SSB", "FT8"... (may be inferred by Spothole from the band
    /// plan), and its family ("CW", "PHONE", "DATA").
    pub mode: String,
    pub mode_type: String,
    pub comment: String,
    /// "Cluster", "POTA", ...
    pub source: String,
    /// Activity references ("SOTA W5N/NL-004", ...).
    pub refs: Vec<String>,
    /// Where the station is (latitude, longitude), when Spothole thinks
    /// it good enough for a map (a reference's place, a grid, or the
    /// country's).
    pub dx_pos: Option<(f64, f64)>,
    /// About where it is, for a forecast: also its home, or the middle of
    /// its country unless that is a [`WIDE`] one.
    pub dx_about: Option<(f64, f64)>,
    /// Where the spotter is (often its country's centre).
    pub de_pos: Option<(f64, f64)>,
}

/// A spot's text, at most [`MAX_FIELD`] characters (a server can send
/// anything; the spots are kept and sent to every listener).
fn cut(s: &str) -> String {
    s.chars().take(MAX_FIELD).collect()
}

impl DxSpot {
    /// From Spothole's JSON spot; none if it lacks a call or a frequency
    /// or is marked QRT.
    pub fn from_json(v: &serde_json::Value) -> Option<DxSpot> {
        let s = |k: &str| cut(v.get(k).and_then(|x| x.as_str()).unwrap_or(""));
        if v.get("qrt").and_then(|q| q.as_bool()) == Some(true) {
            return None;
        }
        let hz = v.get("freq")?.as_f64()?;
        let dx = s("dx_call");
        if dx.is_empty() || hz.is_nan() || hz <= 0.0 {
            return None;
        }
        let time = v
            .get("time")
            .and_then(|t| t.as_f64())
            .or_else(|| v.get("received_time").and_then(|t| t.as_f64()))
            .unwrap_or(0.0);
        let refs = v
            .get("activity_refs")
            .and_then(|r| r.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|r| {
                        let id = r.get("id")?.as_str()?;
                        let act = r.get("activity").and_then(|x| x.as_str()).unwrap_or("");
                        Some(cut(format!("{act} {id}").trim()))
                    })
                    .take(MAX_REFS)
                    .collect()
            })
            .unwrap_or_default();
        let pos = |lat: &str, lon: &str| {
            let la = v.get(lat)?.as_f64()?;
            let lo = v.get(lon)?.as_f64()?;
            ((-90.0..=90.0).contains(&la) && (-180.0..=180.0).contains(&lo)).then_some((la, lo))
        };
        let good = v.get("dx_location_good").and_then(|g| g.as_bool()) != Some(false);
        // a locator of RR73 is FT8's sign-off read as one
        let rr73 = s("dx_grid").to_ascii_uppercase().starts_with("RR73");
        let at = pos("dx_latitude", "dx_longitude");
        let dx_pos = at.filter(|_| good && !rr73);
        let wide = s("dx_location_source") == "DXCC"
            && v.get("dx_dxcc_id")
                .and_then(|d| d.as_u64())
                .is_none_or(|d| WIDE.contains(&d));
        let dx_about = at.filter(|_| !wide && !rr73);
        let de_pos = pos("de_latitude", "de_longitude");
        let mut id = s("id");
        if id.is_empty() {
            id = format!("{dx} {hz} {time}");
        }
        Some(DxSpot {
            id,
            time,
            hz,
            band: s("band"),
            dx,
            de: s("de_call"),
            mode: s("mode"),
            mode_type: s("mode_type"),
            comment: s("comment"),
            source: s("source"),
            refs,
            dx_pos,
            dx_about,
            de_pos,
        })
    }

    /// How the receiver tunes to it.
    pub fn tune(&self) -> Tune {
        let sideband = if self.hz < 10e6 { Tune::Lsb } else { Tune::Usb };
        match self.mode.to_ascii_uppercase().as_str() {
            "CW" => Tune::Cw,
            "AM" => Tune::Am,
            "FM" => Tune::Nbfm,
            "LSB" => Tune::Lsb,
            "USB" => Tune::Usb,
            "SSB" | "PHONE" => sideband,
            "" => match self.mode_type.to_ascii_uppercase().as_str() {
                "CW" => Tune::Cw,
                "DATA" => Tune::Usb,
                _ => sideband,
            },
            // FT8, RTTY, ...: data, upper sideband
            _ => Tune::Usb,
        }
    }

    pub fn marker(&self) -> Marker {
        let mut note = vec![];
        if !self.comment.is_empty() {
            note.push(self.comment.clone());
        }
        if !self.refs.is_empty() {
            note.push(self.refs.join(", "));
        }
        if !self.de.is_empty() {
            note.push(format!("de {}", self.de));
        }
        if !self.source.is_empty() && self.source != "Cluster" {
            note.push(format!("via {}", self.source));
        }
        let secs = self.time as i64;
        Marker {
            hz: self.hz,
            dial: None,
            name: self.dx.clone(),
            mode: self.tune(),
            emission: self.mode.to_ascii_lowercase(),
            category: "dx".into(),
            params: None,
            note: note.join(" · "),
            schedule: format!(
                "spotted {:02}:{:02}",
                secs.rem_euclid(86_400) / 3600,
                secs.rem_euclid(3600) / 60
            ),
            chance: None,
            site: None,
            src: "dx".into(),
        }
    }
}

#[derive(Default)]
struct Store {
    spots: VecDeque<DxSpot>,
    ids: HashSet<String>,
}

/// The spots and how the connection is doing.
#[derive(Default)]
pub struct Dx {
    store: Mutex<Store>,
    /// The stream is open.
    pub connected: AtomicBool,
    /// Following (`enabled`).
    pub enabled: AtomicBool,
    /// Spots taken in (not repeats), and failed connections.
    pub received: AtomicU64,
    pub errors: AtomicU64,
    pub last_error: Mutex<Option<String>>,
}

/// The receiver's spots (what `/api/markers` and the metrics read).
pub fn global() -> &'static Dx {
    static G: OnceLock<Dx> = OnceLock::new();
    G.get_or_init(Dx::default)
}

impl Dx {
    /// Take a spot in (once per id), keeping at most [`KEEP`].
    pub fn add(&self, s: DxSpot) -> bool {
        let mut st = self.store.lock().unwrap();
        if !st.ids.insert(s.id.clone()) {
            return false;
        }
        st.spots.push_back(s);
        while st.spots.len() > KEEP {
            if let Some(old) = st.spots.pop_front() {
                st.ids.remove(&old.id);
            }
        }
        self.received.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Drop spots spotted before `oldest` (Unix time).
    pub fn prune(&self, oldest: f64) {
        let mut st = self.store.lock().unwrap();
        let Store { spots, ids } = &mut *st;
        spots.retain(|s| {
            let keep = s.time >= oldest;
            if !keep {
                ids.remove(&s.id);
            }
            keep
        });
    }

    pub fn clear(&self) {
        *self.store.lock().unwrap() = Store::default();
    }

    pub fn len(&self) -> usize {
        self.store.lock().unwrap().spots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The latest spot of each station on each band spotted at or after
    /// `oldest` (Unix time), newest first, at most `max`.
    pub fn latest(&self, oldest: f64, max: usize) -> Vec<DxSpot> {
        let st = self.store.lock().unwrap();
        let mut all: Vec<&DxSpot> = st.spots.iter().filter(|s| s.time >= oldest).collect();
        all.sort_by(|a, b| b.time.total_cmp(&a.time));
        let mut seen: HashSet<(&str, &str)> = HashSet::new();
        all.into_iter()
            .filter(|s| seen.insert((s.dx.as_str(), s.band.as_str())))
            .take(max)
            .cloned()
            .collect()
    }

    /// The nearest spotter near this receiver of each station on each
    /// band since `oldest` (Unix time).
    fn spotted_near(&self, a: &Asker, oldest: f64, now: f64) -> HashMap<(String, String), Near> {
        let st = self.store.lock().unwrap();
        let mut out: HashMap<(String, String), Near> = HashMap::new();
        for s in st.spots.iter().filter(|s| s.time >= oldest) {
            let Some(km) = s.de_pos.and_then(|p| a.near(p)) else {
                continue;
            };
            let key = (s.dx.clone(), s.band.clone());
            if out.get(&key).is_none_or(|n| km < n.km) {
                let near = Near {
                    by: s.de.clone(),
                    km,
                    snr: None,
                    ago: (now - s.time).max(0.0).round(),
                };
                out.insert(key, near);
            }
        }
        out
    }

    /// `spots` with the chance of hearing each here.
    pub fn with_chance(
        &self,
        spots: Vec<DxSpot>,
        a: &mut Asker,
        oldest: f64,
        now: f64,
    ) -> Vec<(DxSpot, Option<Chance>)> {
        let mut near = self.spotted_near(a, oldest, now);
        spots
            .into_iter()
            .map(|s| {
                let kind = Kind::of_spot(&s.mode, &s.mode_type);
                let forecast = s.dx_about.and_then(|p| a.forecast(p, s.hz, kind));
                let c = Chance::new(forecast, near.remove(&(s.dx.clone(), s.band.clone())));
                (s, c)
            })
            .collect()
    }

    /// The spots in `lo..=hi` Hz for the labels: the latest of each
    /// station on each band, spotted at or after `oldest` (Unix time), by
    /// frequency.
    pub fn in_range(&self, lo: f64, hi: f64, oldest: f64) -> Vec<DxSpot> {
        let mut v = self.latest(oldest, usize::MAX);
        v.retain(|s| s.hz >= lo && s.hz <= hi);
        v.sort_by(|a, b| a.hz.total_cmp(&b.hz));
        v
    }

    fn failed(&self, e: &str) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        *self.last_error.lock().unwrap() = Some(e.to_string());
    }
}

fn unix_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Until `[dxspots]` isn't `c` any more; false when the configuration's
/// sender is gone. Any other change leaves the connection and its spots.
async fn reconfigured(live: &mut watch::Receiver<Arc<Config>>, c: &DxSpots) -> bool {
    live.wait_for(|n| n.dxspots != *c).await.is_ok()
}

/// Follow `[dxspots]` as it is configured (live), for a receiver covering
/// `rf_lo..rf_hi` Hz. Runs until the configuration's sender is gone.
pub async fn run(mut live: watch::Receiver<Arc<Config>>, rf_lo: f64, rf_hi: f64) {
    let dx = global();
    let mut retry = FIRST_RETRY;
    let mut warned = String::new();
    loop {
        let c = live.borrow_and_update().dxspots.clone();
        dx.enabled.store(c.enabled, Ordering::Relaxed);
        dx.connected.store(false, Ordering::Relaxed);
        if !c.enabled {
            dx.clear();
            if !reconfigured(&mut live, &c).await {
                return;
            }
            continue;
        }
        let started = Instant::now();
        let r = tokio::select! {
            r = follow(dx, &c, rf_lo, rf_hi) => r,
            more = reconfigured(&mut live, &c) => {
                if !more {
                    return;
                }
                // a new configuration: start over with it
                dx.clear();
                retry = FIRST_RETRY;
                continue;
            }
        };
        dx.connected.store(false, Ordering::Relaxed);
        if started.elapsed() >= GOOD_RUN {
            retry = FIRST_RETRY;
        }
        let wait = match r {
            // the stream ended or went quiet: open it again soon
            Ok(()) => Duration::from_secs(5),
            Err(e) => {
                dx.failed(&e);
                let w = format!("dxspots: {}: {e}", c.server);
                if w != warned {
                    eprintln!("{w}; trying again in {} s", retry.as_secs());
                    warned = w;
                }
                let w = retry;
                retry = (retry * 2).min(LAST_RETRY);
                w
            }
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            more = reconfigured(&mut live, &c) => {
                if !more {
                    return;
                }
                dx.clear();
                retry = FIRST_RETRY;
            }
        }
    }
}

/// The query string of the configured filters.
fn filters(c: &DxSpots) -> String {
    let mut q = vec![];
    let list = |v: &[String]| {
        v.iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(enc)
            .collect::<Vec<_>>()
            .join(",")
    };
    let src = list(&c.sources);
    if !src.is_empty() {
        q.push(format!("source={src}"));
    }
    let de = list(&c.de_continents);
    if !de.is_empty() {
        q.push(format!("de_continent={de}"));
    }
    q.join("&")
}

/// Percent-encoding for a query value.
fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// One connection's life: the backlog, then the stream until it ends
/// (Ok) or fails.
async fn follow(dx: &Dx, c: &DxSpots, rf_lo: f64, rf_hi: f64) -> Result<(), String> {
    let base = Base::parse(&c.server)?;
    let tls = if base.tls {
        Some(connector(&c.ca_file)?)
    } else {
        None
    };
    let max_age = c.max_age_minutes.clamp(1, 60) as f64 * 60.0;
    let f = filters(c);
    let amp = if f.is_empty() { "" } else { "&" };
    let take = |v: &serde_json::Value| {
        if let Some(s) = DxSpot::from_json(v)
            && s.hz >= rf_lo
            && s.hz <= rf_hi
        {
            dx.add(s);
        }
    };
    // what was spotted lately
    let path = format!("/spots?max_age={}{amp}{f}", max_age as u64);
    let r = base.get(tls.as_ref(), &path, "application/json").await?;
    let body = r.body.all(MAX_BODY).await?;
    let list: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("spots: {e}"))?;
    for v in list.as_array().into_iter().flatten() {
        take(v);
    }
    dx.prune(unix_now() - max_age);
    // then each new one
    let path = format!("/spots/stream{}{f}", if f.is_empty() { "" } else { "?" });
    let mut r = base.get(tls.as_ref(), &path, "text/event-stream").await?;
    dx.connected.store(true, Ordering::Relaxed);
    let mut sse = Sse::default();
    let mut pruned = Instant::now();
    loop {
        let chunk = match tokio::time::timeout(IDLE, r.body.chunk()).await {
            Err(_) => return Ok(()), // quiet too long: open it again
            Ok(r) => r?,
        };
        let Some(chunk) = chunk else {
            return Ok(());
        };
        for data in sse.feed(&chunk) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
                take(&v);
            }
        }
        if pruned.elapsed() > Duration::from_secs(60) {
            dx.prune(unix_now() - max_age);
            pruned = Instant::now();
        }
    }
}

/// GET `url` (http or https, a query allowed): the whole body, at most
/// `max` bytes; any status but 200 is an error. TLS checks the server
/// as [`roots`] says.
pub(crate) async fn fetch(
    url: &str,
    ca_file: &Path,
    accept: &str,
    max: usize,
) -> Result<Vec<u8>, String> {
    let base = Base::parse(url)?;
    let tls = if base.tls {
        Some(connector(ca_file)?)
    } else {
        None
    };
    base.get(tls.as_ref(), "", accept)
        .await?
        .body
        .all(max)
        .await
}

/// An answer's body as it came.
pub(crate) enum Packed {
    Plain(Vec<u8>),
    Gzip(Vec<u8>),
}

/// [`fetch`], compressed when the server can; for [`gunzip`].
pub(crate) async fn fetch_gzip(
    url: &str,
    ca_file: &Path,
    accept: &str,
    max: usize,
) -> Result<Packed, String> {
    let base = Base::parse(url)?;
    let tls = if base.tls {
        Some(connector(ca_file)?)
    } else {
        None
    };
    let r = base.get_as(tls.as_ref(), "", accept, "gzip").await?;
    let gzip = r.gzip;
    let b = r.body.all(max).await?;
    Ok(if gzip {
        Packed::Gzip(b)
    } else {
        Packed::Plain(b)
    })
}

/// The answer itself, at most `max` bytes of it.
pub(crate) fn gunzip(p: Packed, max: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let b = match p {
        Packed::Plain(b) => return Ok(b),
        Packed::Gzip(b) => b,
    };
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(&b[..])
        .take(max as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| format!("gzip: {e}"))?;
    if out.len() > max {
        return Err("answer too big".into());
    }
    Ok(out)
}

/// The CA roots: `ca_file`, else the system's bundle, else the built-in.
fn roots(ca_file: &Path) -> Result<RootCertStore, String> {
    let pem: Vec<u8> = if !ca_file.as_os_str().is_empty() {
        std::fs::read(ca_file).map_err(|e| format!("{}: {e}", ca_file.display()))?
    } else {
        SYSTEM_ROOTS
            .iter()
            .find_map(|p| std::fs::read(p).ok())
            .unwrap_or_else(|| BUILTIN_ROOTS.to_vec())
    };
    let mut store = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(&pem).flatten() {
        let _ = store.add(cert);
    }
    if store.is_empty() {
        return Err("no CA certificates".into());
    }
    Ok(store)
}

pub(crate) fn connector(ca_file: &Path) -> Result<tokio_rustls::TlsConnector, String> {
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots(ca_file)?)
        .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(Arc::new(cfg)))
}

// ------------------------------------------------------------------ HTTP

pub(crate) trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

/// `http(s)://host[:port]/prefix`.
#[derive(Debug, PartialEq)]
pub(crate) struct Base {
    pub(crate) tls: bool,
    host: String,
    port: u16,
    pub(crate) prefix: String,
}

impl Base {
    pub(crate) fn parse(url: &str) -> Result<Base, String> {
        let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = url.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(format!("{url}: not an http(s) address"));
        };
        let (authority, prefix) = match rest.find('/') {
            Some(k) => (&rest[..k], rest[k..].trim_end_matches('/')),
            None => (rest, ""),
        };
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) if !h.ends_with(']') || authority.starts_with('[') => {
                match p.parse::<u16>() {
                    Ok(p) => (h, p),
                    Err(_) => (authority, if tls { 443 } else { 80 }),
                }
            }
            _ => (authority, if tls { 443 } else { 80 }),
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if host.is_empty() {
            return Err(format!("{url}: no host"));
        }
        Ok(Base {
            tls,
            host: host.to_string(),
            port,
            prefix: prefix.to_string(),
        })
    }

    /// The connection (with TLS where the address says so).
    pub(crate) async fn open(
        &self,
        tls: Option<&tokio_rustls::TlsConnector>,
    ) -> Result<Box<dyn Io>, String> {
        let tcp = tokio::time::timeout(
            CONNECT_TIMEOUT,
            tokio::net::TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| "connect: timed out".to_string())?
        .map_err(|e| format!("connect: {e}"))?;
        Ok(match tls {
            Some(t) => {
                let name = ServerName::try_from(self.host.clone()).map_err(|e| e.to_string())?;
                Box::new(
                    tokio::time::timeout(CONNECT_TIMEOUT, t.connect(name, tcp))
                        .await
                        .map_err(|_| "TLS: timed out".to_string())?
                        .map_err(|e| format!("TLS: {e}"))?,
                )
            }
            None => Box::new(tcp),
        })
    }

    /// The `Host` header.
    pub(crate) fn authority(&self) -> String {
        if (self.tls && self.port == 443) || (!self.tls && self.port == 80) {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    async fn get(
        &self,
        tls: Option<&tokio_rustls::TlsConnector>,
        path: &str,
        accept: &str,
    ) -> Result<Response, String> {
        self.get_as(tls, path, accept, "identity").await
    }

    /// [`Base::get`] with an `Accept-Encoding`.
    async fn get_as(
        &self,
        tls: Option<&tokio_rustls::TlsConnector>,
        path: &str,
        accept: &str,
        encoding: &str,
    ) -> Result<Response, String> {
        let mut io = self.open(tls).await?;
        let host = self.authority();
        let req = format!(
            "GET {}{path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: web888d/{} (+https://github.com/jeskko/web888-ng)\r\n\
             Accept: {accept}\r\nAccept-Encoding: {encoding}\r\nConnection: close\r\n\r\n",
            self.prefix,
            env!("CARGO_PKG_VERSION"),
        );
        io.write_all(req.as_bytes())
            .await
            .map_err(|e| format!("send: {e}"))?;
        let r = tokio::time::timeout(CONNECT_TIMEOUT, Response::read(io))
            .await
            .map_err(|_| "no answer".to_string())??;
        if r.status != 200 {
            return Err(format!("{}{path}: HTTP {}", self.prefix, r.status));
        }
        Ok(r)
    }
}

struct Response {
    status: u16,
    gzip: bool,
    body: Body,
}

impl Response {
    async fn read(mut io: Box<dyn Io>) -> Result<Response, String> {
        let mut buf = Vec::new();
        let end = loop {
            if let Some(k) = find(&buf, b"\r\n\r\n") {
                break k;
            }
            if buf.len() > 64 << 10 {
                return Err("headers too long".into());
            }
            let mut b = [0u8; 4096];
            let n = io.read(&mut b).await.map_err(|e| format!("read: {e}"))?;
            if n == 0 {
                return Err("closed before an answer".into());
            }
            buf.extend_from_slice(&b[..n]);
        };
        let head = String::from_utf8_lossy(&buf[..end]).to_string();
        let rest = buf[end + 4..].to_vec();
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or("not an HTTP answer")?;
        let mut framing = Framing::Close;
        let mut gzip = false;
        for l in lines {
            let Some((k, v)) = l.split_once(':') else {
                continue;
            };
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                framing = Framing::Chunked;
            } else if k == "content-encoding" {
                gzip = v.eq_ignore_ascii_case("gzip");
            } else if k == "content-length"
                && !matches!(framing, Framing::Chunked)
                && let Ok(n) = v.parse()
            {
                framing = Framing::Length(n);
            }
        }
        Ok(Response {
            status,
            gzip,
            body: Body {
                io,
                buf: rest,
                framing,
                left: 0,
                done: false,
            },
        })
    }
}

#[derive(Clone, Copy)]
enum Framing {
    Length(usize),
    Chunked,
    Close,
}

/// A response body, read as it comes.
struct Body {
    io: Box<dyn Io>,
    /// Read, not yet given out.
    buf: Vec<u8>,
    framing: Framing,
    /// Chunked: bytes left of the current chunk.
    left: usize,
    done: bool,
}

impl Body {
    /// More bytes from the socket into `buf`; false at its end.
    async fn fill(&mut self) -> Result<bool, String> {
        let mut b = [0u8; 8192];
        let n = self
            .io
            .read(&mut b)
            .await
            .map_err(|e| format!("read: {e}"))?;
        self.buf.extend_from_slice(&b[..n]);
        Ok(n > 0)
    }

    /// The next piece of the body; none at its end.
    async fn chunk(&mut self) -> Result<Option<Vec<u8>>, String> {
        if self.done {
            return Ok(None);
        }
        match self.framing {
            Framing::Length(n) => {
                if n == 0 {
                    self.done = true;
                    return Ok(None);
                }
                if self.buf.is_empty() && !self.fill().await? {
                    return Err("body cut short".into());
                }
                let k = self.buf.len().min(n);
                self.framing = Framing::Length(n - k);
                Ok(Some(self.buf.drain(..k).collect()))
            }
            Framing::Close => {
                if self.buf.is_empty() && !self.fill().await? {
                    self.done = true;
                    return Ok(None);
                }
                Ok(Some(std::mem::take(&mut self.buf)))
            }
            Framing::Chunked => {
                if self.left == 0 {
                    // the size line (after the previous chunk's CRLF)
                    let line = loop {
                        if let Some(k) = find(&self.buf, b"\r\n") {
                            let l = String::from_utf8_lossy(&self.buf[..k]).to_string();
                            self.buf.drain(..k + 2);
                            if l.is_empty() {
                                continue; // the CRLF ending a chunk
                            }
                            break l;
                        }
                        if self.buf.len() > MAX_CHUNK_LINE {
                            return Err("chunk size line too long".into());
                        }
                        if !self.fill().await? {
                            return Err("chunked body cut short".into());
                        }
                    };
                    let size = line.split(';').next().unwrap_or("").trim();
                    let n = usize::from_str_radix(size, 16)
                        .map_err(|_| format!("bad chunk size {size:?}"))?;
                    if n == 0 {
                        self.done = true;
                        return Ok(None);
                    }
                    self.left = n;
                }
                if self.buf.is_empty() && !self.fill().await? {
                    return Err("chunked body cut short".into());
                }
                let k = self.buf.len().min(self.left);
                self.left -= k;
                Ok(Some(self.buf.drain(..k).collect()))
            }
        }
    }

    /// The whole body, at most `max` bytes, within [`BODY_TIMEOUT`].
    async fn all(mut self, max: usize) -> Result<Vec<u8>, String> {
        let read = async {
            let mut out = Vec::new();
            while let Some(c) = self.chunk().await? {
                out.extend_from_slice(&c);
                if out.len() > max {
                    return Err("answer too big".into());
                }
            }
            Ok(out)
        };
        tokio::time::timeout(BODY_TIMEOUT, read)
            .await
            .map_err(|_| "answer too slow".to_string())?
    }
}

fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

/// Server-sent events: the `data` of each event, from the bytes as they
/// come. A line or an event past [`MAX_SSE_LINE`] / [`MAX_SSE_DATA`] is
/// dropped (not held without end).
#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: String,
    /// The line or event is too long: skipped to its end.
    skip_line: bool,
    skip_data: bool,
}

impl Sse {
    fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut out = vec![];
        for &b in bytes {
            if b != b'\n' {
                if self.line.len() < MAX_SSE_LINE {
                    self.line.push(b);
                } else {
                    self.skip_line = true;
                    self.line.clear();
                }
                continue;
            }
            let mut l = std::mem::take(&mut self.line);
            if std::mem::take(&mut self.skip_line) {
                self.skip_data = true;
                continue;
            }
            if l.last() == Some(&b'\r') {
                l.pop();
            }
            let l = String::from_utf8_lossy(&l);
            if l.is_empty() {
                let skip = std::mem::take(&mut self.skip_data);
                if !self.data.is_empty() && !skip {
                    out.push(std::mem::take(&mut self.data));
                }
                self.data.clear();
            } else if !self.skip_data
                && let Some(d) = l.strip_prefix("data:")
            {
                if self.data.len() + d.len() > MAX_SSE_DATA {
                    self.skip_data = true;
                    self.data.clear();
                    continue;
                }
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(d.strip_prefix(' ').unwrap_or(d));
            }
            // event:, id:, retry: and comments aren't needed
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn only_its_own_section_restarts_it() {
        let (tx, mut rx) = watch::channel(Arc::new(Config::default()));
        let c = rx.borrow().dxspots.clone();
        let soon = Duration::from_millis(50);
        // another setting saved: nothing to do
        tx.send_modify(|n| Arc::make_mut(n).web.enabled ^= true);
        let r = tokio::time::timeout(soon, reconfigured(&mut rx, &c)).await;
        assert!(r.is_err());
        tx.send_modify(|n| Arc::make_mut(n).dxspots.max_age_minutes += 1);
        assert!(reconfigured(&mut rx, &c).await);
        let c = rx.borrow().dxspots.clone();
        drop(tx);
        assert!(!reconfigured(&mut rx, &c).await);
    }

    fn spot(id: &str, dx: &str, hz: f64, time: f64) -> DxSpot {
        DxSpot::from_json(&json!({
            "id": id, "dx_call": dx, "de_call": "N0CALL", "freq": hz,
            "band": if hz < 10e6 { "40m" } else { "20m" },
            "mode": "CW", "mode_type": "CW", "time": time,
            "comment": "tnx", "source": "Cluster",
        }))
        .unwrap()
    }

    #[test]
    fn compressed_answers() {
        use std::io::Write;
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&[7; 5000]).unwrap();
        let z = z.finish().unwrap();
        assert_eq!(gunzip(Packed::Gzip(z.clone()), 5000), Ok(vec![7; 5000]));
        // a small answer that unpacks to more than is taken
        assert!(gunzip(Packed::Gzip(z), 4999).is_err());
        assert_eq!(gunzip(Packed::Plain(vec![1]), 9), Ok(vec![1]));
        assert!(gunzip(Packed::Gzip(vec![1]), 9).is_err());
    }

    #[test]
    fn spots_from_spothole_json() {
        let s = DxSpot::from_json(&json!({
            "id": "a1", "dx_call": "KE5AKL", "de_call": "KE5AKL", "freq": 7063000.0,
            "mode": "CW", "band": "40m", "time": 1794507605.5, "comment": "12 X Goat",
            "source": "SOTA", "activities": ["SOTA"],
            "activity_refs": [{"activity": "SOTA", "id": "W5N/NL-004"}],
            "dx_latitude": 36.6, "dx_longitude": -107.8, "dx_location_good": true,
            "de_latitude": 91.0, "de_longitude": 0.0,
        }))
        .unwrap();
        assert_eq!((s.dx_pos, s.de_pos), (Some((36.6, -107.8)), None));
        let rough = DxSpot::from_json(&json!({"dx_call": "X", "freq": 7e6,
            "dx_latitude": 1.0, "dx_longitude": 2.0, "dx_location_good": false}))
        .unwrap();
        assert_eq!(rough.dx_pos, None);
        let rr73 = DxSpot::from_json(&json!({"dx_call": "X", "freq": 14.074e6, "dx_grid": "RR73",
            "dx_latitude": 83.5, "dx_longitude": 175.0, "dx_location_good": true}))
        .unwrap();
        assert_eq!(rr73.dx_pos, None);
        assert_eq!(
            (s.dx.as_str(), s.hz, s.tune()),
            ("KE5AKL", 7.063e6, Tune::Cw)
        );
        let m = s.marker();
        assert_eq!(m.src, "dx");
        assert_eq!(m.note, "12 X Goat · SOTA W5N/NL-004 · de KE5AKL · via SOTA");
        assert_eq!(m.schedule, "spotted 18:20");
        // QRT, or no call or frequency: none
        assert!(DxSpot::from_json(&json!({"dx_call": "X", "freq": 7e6, "qrt": true})).is_none());
        assert!(DxSpot::from_json(&json!({"dx_call": "", "freq": 7e6})).is_none());
        assert!(DxSpot::from_json(&json!({"dx_call": "X"})).is_none());
    }

    #[test]
    fn modes_to_tuning() {
        let t = |mode: &str, ty: &str, hz: f64| {
            DxSpot::from_json(&json!({"dx_call": "X", "freq": hz, "mode": mode, "mode_type": ty}))
                .unwrap()
                .tune()
        };
        assert_eq!(t("SSB", "PHONE", 7.1e6), Tune::Lsb);
        assert_eq!(t("SSB", "PHONE", 14.2e6), Tune::Usb);
        assert_eq!(t("FT8", "DATA", 7.074e6), Tune::Usb);
        assert_eq!(t("FM", "PHONE", 29.6e6), Tune::Nbfm);
        assert_eq!(t("", "CW", 7.0e6), Tune::Cw);
        assert_eq!(t("", "", 3.7e6), Tune::Lsb);
    }

    #[test]
    fn the_latest_spot_per_station_and_band() {
        let dx = Dx::default();
        assert!(dx.add(spot("1", "A1A", 14.020e6, 100.0)));
        assert!(!dx.add(spot("1", "A1A", 14.020e6, 100.0)), "a repeat");
        dx.add(spot("2", "A1A", 14.025e6, 200.0));
        dx.add(spot("3", "A1A", 7.010e6, 150.0));
        dx.add(spot("4", "B2B", 14.010e6, 50.0));
        let m: Vec<Marker> = dx
            .in_range(13e6, 15e6, 0.0)
            .iter()
            .map(DxSpot::marker)
            .collect();
        let got: Vec<(&str, f64)> = m.iter().map(|m| (m.name.as_str(), m.hz)).collect();
        assert_eq!(got, [("B2B", 14.010e6), ("A1A", 14.025e6)]);
        // too old
        assert_eq!(dx.in_range(13e6, 15e6, 60.0).len(), 1);
        assert_eq!(dx.in_range(0.0, 30e6, 0.0).len(), 3);
        dx.prune(120.0);
        assert_eq!(dx.len(), 2);
        // a pruned id can come again
        assert!(dx.add(spot("1", "A1A", 14.020e6, 300.0)));
    }

    #[test]
    fn server_sent_events() {
        let mut s = Sse::default();
        assert_eq!(s.feed(b": hello\n\ndata: {\"a\""), Vec::<String>::new());
        assert_eq!(
            s.feed(b":1}\r\n\r\ndata: x\n"),
            vec!["{\"a\":1}".to_string()]
        );
        assert_eq!(s.feed(b"data: y\n\n"), vec!["x\ny".to_string()]);
        // a line or an event past the limits is dropped, the next one kept
        let long = format!("data: {}\n\n", "x".repeat(MAX_SSE_LINE + 10));
        assert!(s.feed(long.as_bytes()).is_empty());
        assert!(s.line.capacity() <= 2 * MAX_SSE_LINE);
        let line = format!("data: {}\n", "y".repeat(MAX_SSE_LINE / 2));
        for _ in 0..MAX_SSE_DATA / (MAX_SSE_LINE / 2) + 1 {
            assert!(s.feed(line.as_bytes()).is_empty());
        }
        assert!(s.data.len() <= MAX_SSE_DATA);
        assert!(s.feed(b"\n").is_empty());
        assert_eq!(s.feed(b"data: z\n\n"), vec!["z".to_string()]);
    }

    #[tokio::test]
    async fn a_chunk_size_line_without_end_is_refused() {
        let (mut srv, cli) = tokio::io::duplex(1 << 16);
        srv.write_all(&[b'1'; 4096]).await.unwrap();
        let mut b = Body {
            io: Box::new(cli),
            buf: Vec::new(),
            framing: Framing::Chunked,
            left: 0,
            done: false,
        };
        assert_eq!(b.chunk().await, Err("chunk size line too long".into()));
    }

    #[test]
    fn spot_texts_are_cut() {
        let long = "x".repeat(10_000);
        let refs: Vec<_> = (0..100)
            .map(|k| json!({"id": format!("{k}{long}"), "activity": "POTA"}))
            .collect();
        let s = DxSpot::from_json(&json!({
            "dx_call": "N0CALL", "freq": 14.074e6, "comment": long, "activity_refs": refs,
        }))
        .unwrap();
        assert_eq!(s.comment.chars().count(), MAX_FIELD);
        assert_eq!(s.refs.len(), MAX_REFS);
        assert!(s.refs.iter().all(|r| r.chars().count() <= MAX_FIELD));
    }

    #[test]
    fn base_addresses() {
        let b = Base::parse("https://spothole.app/api/v3/").unwrap();
        assert_eq!(
            b,
            Base {
                tls: true,
                host: "spothole.app".into(),
                port: 443,
                prefix: "/api/v3".into()
            }
        );
        let b = Base::parse("http://127.0.0.1:8080").unwrap();
        assert_eq!((b.tls, b.port, b.prefix.as_str()), (false, 8080, ""));
        let b = Base::parse("http://[::1]:81/x").unwrap();
        assert_eq!((b.host.as_str(), b.port), ("::1", 81));
        assert!(Base::parse("ftp://x").is_err());
    }

    #[test]
    fn filters_as_a_query() {
        let mut c = DxSpots::default();
        assert_eq!(filters(&c), "source=Cluster");
        c.sources = vec!["Cluster".into(), "POTA".into()];
        c.de_continents = vec!["EU".into()];
        assert_eq!(filters(&c), "source=Cluster,POTA&de_continent=EU");
        c.sources = vec!["A B".into()];
        c.de_continents.clear();
        assert_eq!(filters(&c), "source=A%20B");
    }

    #[test]
    fn where_a_station_is_about() {
        let spot = |good: bool, source: &str, dxcc: u64| {
            DxSpot::from_json(&serde_json::json!({
                "id": "x", "dx_call": "N0CALL", "freq": 14e6, "time": 1.0,
                "dx_latitude": 40.0, "dx_longitude": -90.0, "dx_dxcc_id": dxcc,
                "dx_location_good": good, "dx_location_source": source,
            }))
            .map(|s| (s.dx_pos.is_some(), s.dx_about.is_some()))
            .unwrap()
        };
        assert_eq!(spot(true, "SPOT", 291), (true, true));
        assert_eq!(spot(false, "HOME QTH", 291), (false, true));
        // the middle of a country: not of a wide one
        assert_eq!(spot(false, "DXCC", 263), (false, true));
        assert_eq!(spot(false, "DXCC", 291), (false, false));
    }

    #[test]
    fn spotted_near_here_is_likely_heard_here() {
        let dx = Dx::default();
        let spot = |id: &str, call: &str, de: &str, de_pos, time| DxSpot {
            id: id.into(),
            time,
            hz: 14_020_000.0,
            band: "20m".into(),
            dx: call.into(),
            de: de.into(),
            mode: "CW".into(),
            mode_type: "CW".into(),
            comment: String::new(),
            source: "Cluster".into(),
            refs: vec![],
            dx_pos: None,
            dx_about: None,
            de_pos: Some(de_pos),
        };
        let (boston, dublin) = ((42.4, -71.1), (53.3, -6.3));
        dx.add(spot("1", "A1A", "N0CALL", boston, 100.0));
        // spotted again, from far away
        dx.add(spot("2", "A1A", "EI0X", dublin, 160.0));
        dx.add(spot("3", "B2B", "EI0X", dublin, 160.0));
        let mut a = Asker::test(Some((42.02, -71.96)), 200.0);
        let got = dx.with_chance(dx.latest(0.0, 10), &mut a, 0.0, 200.0);
        let by = |call: &str| {
            let (_, c) = got.iter().find(|(s, _)| s.dx == call).unwrap();
            c.as_ref()?.near.as_ref().map(|n| (n.by.clone(), n.ago))
        };
        assert_eq!(by("A1A"), Some(("N0CALL".into(), 100.0)));
        assert_eq!(by("B2B"), None);
    }

    #[test]
    fn the_builtin_roots_load() {
        assert!(roots(Path::new("/no/such/file")).is_err());
        let mut s = RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(BUILTIN_ROOTS) {
            s.add(cert.unwrap()).unwrap();
        }
        assert_eq!(s.len(), 2);
    }

    /// A fake Spothole on a loopback port: the backlog with a length, the
    /// stream in chunks, then the close.
    #[tokio::test]
    async fn follows_a_server() {
        use tokio::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let now = unix_now();
        let server = tokio::spawn(async move {
            let mut reqs = vec![];
            for k in 0..2 {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap();
                reqs.push(String::from_utf8_lossy(&buf[..n]).to_string());
                if k == 0 {
                    let body = json!([
                        {"id": "1", "dx_call": "A1A", "freq": 14.02e6, "band": "20m", "time": now},
                        {"id": "2", "dx_call": "B2B", "freq": 99e6, "band": "3m", "time": now},
                    ])
                    .to_string();
                    let r = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    s.write_all(r.as_bytes()).await.unwrap();
                } else {
                    s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n")
                        .await
                        .unwrap();
                    let ev = format!(
                        "data: {}\n\n",
                        json!({"id": "3", "dx_call": "C3C", "freq": 7.01e6, "band": "40m", "time": now})
                    );
                    let (a, b) = ev.split_at(10);
                    for part in [a, b] {
                        s.write_all(format!("{:x}\r\n{part}\r\n", part.len()).as_bytes())
                            .await
                            .unwrap();
                        s.flush().await.unwrap();
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    s.write_all(b"0\r\n\r\n").await.unwrap();
                }
            }
            reqs
        });
        let dx = Dx::default();
        let c = DxSpots {
            server: format!("http://{addr}/api/v3"),
            max_age_minutes: 10,
            ..Default::default()
        };
        follow(&dx, &c, 0.0, 30e6).await.unwrap();
        let reqs = server.await.unwrap();
        assert!(
            reqs[0].starts_with("GET /api/v3/spots?max_age=600&source=Cluster HTTP/1.1\r\n"),
            "{}",
            reqs[0]
        );
        assert!(
            reqs[1].starts_with("GET /api/v3/spots/stream?source=Cluster HTTP/1.1\r\n"),
            "{}",
            reqs[1]
        );
        assert!(reqs[1].contains("User-Agent: web888d/"));
        // out of range (99 MHz) left out
        let got: Vec<String> = dx
            .in_range(0.0, 30e6, 0.0)
            .into_iter()
            .map(|s| s.dx)
            .collect();
        assert_eq!(got, ["C3C", "A1A"]);
        assert_eq!(dx.received.load(Ordering::Relaxed), 2);
    }
}
