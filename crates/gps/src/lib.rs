// SPDX-License-Identifier: GPL-3.0-or-later
//! The board's GPS receiver (`[gps]`, `doc/api.md` §8.6).
//!
//! Two threads: one reads the receiver's NMEA from its serial port and
//! groups it by second ([`epoch`]); the other waits on the kernel's PPS
//! device for each edge's timestamp. Each second with a fix, the report
//! names the edge before it ([`pair`]), and the system clock's error at
//! that edge goes to chrony's SOCK reference clock, as gpsd would send
//! it. The state (fix, satellites, antenna, PPS, what went to chrony) is
//! kept for the admin page and the metrics ([`Status`]).
//!
//! The ADC clock's correction from the same pulse is the FPGA's PPS
//! counter's (`web888_radio::clock`), on the hw thread; this needs only
//! the kernel's view.

pub mod epoch;
pub mod nmea;
pub mod pair;
pub mod speed;
pub mod sys;
pub mod watch;

use std::io::Read;
use std::os::unix::net::UnixDatagram;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use web888_config::Gps;

/// The 6-character locator ("FN42li") of a position, or None outside
/// the globe.
pub fn locator(lat: f64, lon: f64) -> Option<String> {
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    // the north pole and the date line belong to the last field
    let x = (lon + 180.0).min(359.999_999);
    let y = (lat + 90.0).min(179.999_999);
    let c = |base: u8, v: f64| (base + v.floor() as u8) as char;
    Some(
        [
            c(b'A', x / 20.0),
            c(b'A', y / 10.0),
            c(b'0', (x % 20.0) / 2.0),
            c(b'0', y % 10.0),
            c(b'a', (x % 2.0) * 12.0),
            c(b'a', (y % 1.0) * 24.0),
        ]
        .iter()
        .collect(),
    )
}

/// Reports a new locator must hold for.
pub const HOLD: u32 = 5;

/// Takes a new locator once it has held for [`HOLD`] fixes, so a
/// position on a subsquare's edge doesn't flap.
#[derive(Debug, Default)]
pub struct Holder {
    pub held: Option<String>,
    candidate: Option<(String, u32)>,
}

impl Holder {
    /// A fix's locator; true if the held one changed.
    pub fn fix(&mut self, loc: String) -> bool {
        if self.held.as_ref() == Some(&loc) {
            self.candidate = None;
            return false;
        }
        let n = match &self.candidate {
            Some((c, n)) if *c == loc => n + 1,
            _ => 1,
        };
        // the first locator is taken at once
        if n >= HOLD || self.held.is_none() {
            self.held = Some(loc);
            self.candidate = None;
            true
        } else {
            self.candidate = Some((loc, n));
            false
        }
    }
}

/// The fix, as of the last second.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Fix {
    pub valid: bool,
    /// 1 none, 2 2D, 3 3D.
    pub mode: u8,
    /// GGA's quality: 0 none, 1 GPS, 2 DGPS, ...
    pub quality: u8,
    pub used: u8,
    pub hdop: Option<f64>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// Above mean sea level (m).
    pub alt_m: Option<f64>,
    /// Over ground (m/s).
    pub speed_mps: Option<f64>,
    /// The held locator (6 characters).
    pub locator: Option<String>,
    /// When the last valid fix came (system time, s).
    pub last: Option<f64>,
    /// The UTC second the last report named.
    pub utc: Option<i64>,
    /// That second minus the system time its report began at (s): the
    /// receiver's report delay and the system clock's error together.
    pub report_offset_s: Option<f64>,
}

/// A satellite in view, and whether the fix uses it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SatView {
    #[serde(flatten)]
    pub sat: nmea::Sat,
    pub used: bool,
}

/// The kernel's PPS and what went to chrony.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct PpsState {
    pub device: String,
    pub open: bool,
    pub last_error: Option<String>,
    /// The kernel's count of edges, and the last one's system time.
    pub sequence: Option<u32>,
    pub last_edge: Option<f64>,
    /// Edges seen by this reader.
    pub edges: u64,
    /// The last paired edge's offset (UTC - system, `pps_delay_ms`
    /// added; s), and the seconds in a row paired steadily.
    pub offset_s: Option<f64>,
    pub steady: u32,
    /// Reports with no edge before them; pairings out of step.
    pub unpaired: u64,
    pub breaks: u64,
    /// Samples sent to chrony, and failed sends (no chrony, or no
    /// `refclock SOCK` for the socket).
    pub sent: u64,
    pub send_errors: u64,
    /// web888d has taken the refclock out of chrony's choice (the
    /// samples stopped: `[gps] chrony_refid`) and not yet let it back.
    pub chrony_noselect: bool,
    /// The last steady pair: the edge's system time and the UTC second
    /// the receiver named for it (`label_shift_s` applied).
    #[serde(skip)]
    pub last_pair: Option<(f64, i64)>,
}

/// How long after an edge another path (the FPGA's stamp) may see it and
/// still be told its second: under a second, with room for doubt.
pub const EDGE_SEEN_MAX_S: f64 = 0.8;
/// A pair this old (s) no longer names edges.
const PAIR_MAX_AGE_S: f64 = 5.0;

impl PpsState {
    /// The UTC second of the PPS edge another path saw (the FPGA latched
    /// a stamp at it) at system time `seen`, at most [`EDGE_SEEN_MAX_S`]
    /// after the edge: counted on from the last steady pair. None
    /// without a steady pair in the last seconds, or when `seen` could
    /// belong to either of two edges.
    pub fn edge_utc(&self, seen: f64) -> Option<i64> {
        if self.steady < pair::STEADY {
            return None;
        }
        let (edge, utc) = self.last_pair?;
        // a little early allowed: the two paths' times of one edge differ
        let x = seen - edge + 0.05;
        if !(0.0..PAIR_MAX_AGE_S).contains(&x) {
            return None;
        }
        let k = x.floor();
        (x - k < EDGE_SEEN_MAX_S + 0.05).then_some(utc + k as i64)
    }
}

/// What the receiver said last.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Status {
    pub device: String,
    pub open: bool,
    pub last_error: Option<String>,
    /// Sentences read, and lines that weren't (bad checksums, noise).
    pub sentences: u64,
    pub bad: u64,
    /// System time of the last sentence.
    pub last_sentence: Option<f64>,
    /// "OPEN", "OK", "SHORT", as the receiver reports its antenna.
    pub antenna: Option<String>,
    /// Its other texts (firmware, configuration), the latest few.
    pub texts: Vec<String>,
    /// The speed the port is read at, and whether this start set the
    /// receiver to it (it was at 9600: `speed`).
    pub baud: Option<u32>,
    pub baud_set: bool,
    pub fix: Fix,
    pub satellites: Vec<SatView>,
    pub pps: PpsState,
    /// Whether it is believable ([`watch`]; web888-web fills it in).
    pub watch: watch::Report,
}

/// No sentence understood for this long: the port is opened again.
const NO_NMEA: Duration = Duration::from_secs(15);

fn now_s() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Called on each fix with the held locator (and once without when the
/// fix is lost), for the station's locator.
pub type OnFix = Box<dyn Fn(u8, Option<String>) + Send>;

impl Status {
    /// The receiver has gone silent (or its port is gone): what it said
    /// last no longer holds. Its last place and its texts stay, and the
    /// counts. Whether there was a fix until now.
    fn gone_quiet(&mut self) -> bool {
        self.satellites.clear();
        self.antenna = None;
        self.fix.used = 0;
        self.fix.mode = 0;
        self.fix.hdop = None;
        self.fix.speed_mps = None;
        self.pps.steady = 0;
        self.pps.offset_s = None;
        self.pps.last_pair = None;
        std::mem::take(&mut self.fix.valid)
    }
}

struct Shared {
    status: Arc<Mutex<Status>>,
    pairer: Mutex<pair::Pairer>,
}

impl Shared {
    fn gone_quiet(&self, on_fix: &OnFix) {
        self.pairer.lock().unwrap().reset();
        if self.status.lock().unwrap().gone_quiet() {
            on_fix(0, None);
        }
    }
}

/// The reader: follows `config()` (re-read every few seconds; an empty
/// device stops it) and keeps the status.
pub fn spawn(
    config: impl Fn() -> Gps + Send + Sync + 'static,
    on_fix: OnFix,
) -> std::io::Result<Arc<Mutex<Status>>> {
    let config = Arc::new(config);
    let sh = Arc::new(Shared {
        status: Arc::new(Mutex::new(Status::default())),
        pairer: Mutex::new(pair::Pairer::default()),
    });
    {
        let (sh, config) = (sh.clone(), config.clone());
        std::thread::Builder::new()
            .name("gps".into())
            .spawn(move || serial_loop(&*config, &sh, on_fix))?;
    }
    {
        let (sh, config) = (sh.clone(), config.clone());
        std::thread::Builder::new()
            .name("gps-pps".into())
            .spawn(move || pps_loop(&*config, &sh))?;
    }
    Ok(sh.status.clone())
}

/// Log a problem once (until it changes).
fn warn_once(last: &mut String, what: &str, msg: String) {
    if *last != msg {
        eprintln!("{what}: {msg}");
        *last = msg;
    }
}

fn serial_loop(config: &(dyn Fn() -> Gps + Sync), sh: &Shared, on_fix: OnFix) {
    let mut warned = String::new();
    let mut last_note = String::new();
    let mut holder = Holder::default();
    loop {
        let cfg = config();
        if cfg.device.is_empty() {
            let mut s = sh.status.lock().unwrap();
            s.device.clear();
            s.open = false;
            drop(s);
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        sh.status.lock().unwrap().device = cfg.device.clone();
        match speed::settle(&cfg.device, cfg.baud, speed::PROBE) {
            Ok((f, baud, _seven, found)) => {
                {
                    let mut s = sh.status.lock().unwrap();
                    s.open = true;
                    s.last_error = None;
                    s.baud = Some(baud);
                    s.baud_set = found == speed::Found::Set;
                }
                let note = match found {
                    speed::Found::Configured => format!("reading {} at {baud} baud", cfg.device),
                    speed::Found::Set => format!(
                        "the receiver was at 9600 baud, set to {baud} ($PCAS01, not saved); reading {} at {baud} baud",
                        cfg.device
                    ),
                    speed::Found::Stayed => format!(
                        "the receiver is at 9600 baud and didn't take {}; reading {} at 9600 baud, 7-bit (its output may not fit)",
                        cfg.baud, cfg.device
                    ),
                    speed::Found::Unknown => format!(
                        "no NMEA at {} or 9600 baud yet; reading {} at {}",
                        cfg.baud, cfg.device, cfg.baud
                    ),
                };
                // once per change, not at every retry of a silent port
                if note != last_note {
                    eprintln!("gps: {note}");
                    last_note = note;
                }
                warned.clear();
                let r = read_port(f, baud, &cfg, config, sh, &mut holder, &on_fix);
                sh.gone_quiet(&on_fix);
                let mut s = sh.status.lock().unwrap();
                s.open = false;
                if let Err(e) = r {
                    s.last_error = Some(e.clone());
                    drop(s);
                    warn_once(&mut warned, "gps", format!("{}: {e}", cfg.device));
                    std::thread::sleep(Duration::from_secs(10));
                }
            }
            Err(e) => {
                sh.status.lock().unwrap().last_error = Some(e.to_string());
                warn_once(&mut warned, "gps", format!("{}: {e}", cfg.device));
                std::thread::sleep(Duration::from_secs(10));
            }
        }
    }
}

/// Read one open port until it fails or the configuration changes.
fn read_port(
    mut f: std::fs::File,
    baud: u32,
    cfg: &Gps,
    config: &(dyn Fn() -> Gps + Sync),
    sh: &Shared,
    holder: &mut Holder,
    on_fix: &OnFix,
) -> Result<(), String> {
    let sock = UnixDatagram::unbound().ok();
    let mut tracker = epoch::Tracker::default();
    let mut line: Vec<u8> = Vec::with_capacity(128);
    // when the current line's first byte came
    let mut line_start = 0.0;
    let mut buf = [0u8; 512];
    let mut checked = Instant::now();
    let mut quiet_since = Instant::now();
    // the last time a sentence was understood: none for a while, and the
    // port is opened again (the receiver's speed probed again)
    let mut understood = (sh.status.lock().unwrap().sentences, Instant::now());
    loop {
        if checked.elapsed() > Duration::from_secs(3) {
            checked = Instant::now();
            if config() != *cfg {
                return Ok(());
            }
            let n = sh.status.lock().unwrap().sentences;
            if n != understood.0 {
                understood = (n, Instant::now());
            } else if understood.1.elapsed() > NO_NMEA {
                return Err(format!(
                    "no NMEA for {} s at {baud} baud",
                    NO_NMEA.as_secs()
                ));
            }
        }
        if !sys::readable(&f, 250).map_err(|e| e.to_string())? {
            let now = now_s();
            if tracker.quiet(now)
                && let Some(e) = tracker.flush()
            {
                epoch_done(&e, &tracker, cfg, sh, holder, on_fix, sock.as_ref());
            }
            if quiet_since.elapsed() > Duration::from_secs(5) {
                // a port that says nothing: no receiver, or the wrong speed
                sh.gone_quiet(on_fix);
                let mut s = sh.status.lock().unwrap();
                if s.last_error.is_none() {
                    s.last_error = Some("no data".into());
                }
            }
            continue;
        }
        let n = match f.read(&mut buf) {
            Ok(0) => return Err("the port closed".into()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e.to_string()),
        };
        quiet_since = Instant::now();
        let at = now_s();
        for &b in &buf[..n] {
            if line.is_empty() {
                line_start = at;
            }
            if b == b'\n' {
                let text = String::from_utf8_lossy(&line).into_owned();
                line.clear();
                sentence(
                    &text,
                    line_start,
                    at,
                    &mut tracker,
                    cfg,
                    sh,
                    holder,
                    on_fix,
                    sock.as_ref(),
                );
            } else if line.len() < 256 {
                line.push(b);
            } else {
                // noise without line ends (the wrong speed)
                line.clear();
                sh.status.lock().unwrap().bad += 1;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn sentence(
    text: &str,
    start: f64,
    at: f64,
    tracker: &mut epoch::Tracker,
    cfg: &Gps,
    sh: &Shared,
    holder: &mut Holder,
    on_fix: &OnFix,
    sock: Option<&UnixDatagram>,
) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let Some(s) = nmea::parse(text) else {
        let mut st = sh.status.lock().unwrap();
        st.bad += 1;
        if st.bad > 50 && st.sentences == 0 {
            st.last_error = Some(format!("no NMEA at {} baud", st.baud.unwrap_or(cfg.baud)));
        }
        return;
    };
    {
        let mut st = sh.status.lock().unwrap();
        st.sentences += 1;
        st.last_sentence = Some(at);
        if st.last_error.as_deref() == Some("no data") {
            st.last_error = None;
        }
        if let nmea::Sentence::Txt { text } = &s {
            match nmea::antenna(text) {
                Some(a) => st.antenna = Some(a),
                None => {
                    if !st.texts.contains(text) {
                        st.texts.push(text.clone());
                        if st.texts.len() > 8 {
                            st.texts.remove(0);
                        }
                    }
                }
            }
        }
    }
    if let Some(e) = tracker.line(start, at, &s) {
        epoch_done(&e, tracker, cfg, sh, holder, on_fix, sock);
    }
}

/// A second's report is complete: the fix, the satellites, and its PPS
/// edge to chrony.
fn epoch_done(
    e: &epoch::Epoch,
    tracker: &epoch::Tracker,
    cfg: &Gps,
    sh: &Shared,
    holder: &mut Holder,
    on_fix: &OnFix,
    sock: Option<&UnixDatagram>,
) {
    let mut st = sh.status.lock().unwrap();
    let was_valid = st.fix.valid;
    let f = &mut st.fix;
    f.valid = e.valid;
    f.mode = e.mode;
    f.quality = e.quality;
    f.used = e.used;
    f.hdop = e.hdop;
    f.alt_m = e.alt;
    f.speed_mps = e.speed;
    f.utc = e.utc;
    f.report_offset_s = e.utc.map(|u| u as f64 - e.start);
    let mut fix_cb = None;
    if e.valid
        && let Some((lat, lon)) = e.pos
    {
        f.lat = Some(lat);
        f.lon = Some(lon);
        f.last = Some(e.start);
        if let Some(l) = locator(lat, lon) {
            holder.fix(l);
        }
        f.locator = holder.held.clone();
        fix_cb = Some((e.mode.max(2), holder.held.clone()));
    } else if was_valid && !e.valid {
        fix_cb = Some((e.mode.min(1), None));
    }
    let used: Vec<(&str, u16)> = tracker
        .used
        .iter()
        .flat_map(|(sys, v)| v.iter().map(move |p| (*sys, *p)))
        .collect();
    st.satellites = tracker
        .sats
        .values()
        .flat_map(|(_, v)| v.iter())
        .map(|s| SatView {
            sat: s.clone(),
            // GSA without a system id (NMEA before 4.1): by PRN alone
            used: used
                .iter()
                .any(|(sys, p)| *p == s.prn && (*sys == s.system || *sys == "any")),
        })
        .collect();
    drop(st);
    if let Some((mode, loc)) = fix_cb {
        on_fix(mode, loc);
    }

    // the second's PPS edge
    let mut pr = sh.pairer.lock().unwrap();
    let pair = match e.utc {
        Some(u) if e.valid => pr.label(e.start, u + cfg.label_shift_s as i64),
        _ => {
            pr.reset();
            None
        }
    };
    let (unpaired, breaks, run) = (pr.unpaired, pr.breaks, pr.run);
    drop(pr);
    let mut st = sh.status.lock().unwrap();
    let p = &mut st.pps;
    p.unpaired = unpaired;
    p.breaks = breaks;
    p.steady = run;
    let Some(pair) = pair else {
        p.last_pair = None;
        return;
    };
    p.last_pair = Some((pair.edge, pair.utc));
    let offset = pair.offset + cfg.pps_delay_ms / 1e3;
    p.offset_s = Some(offset);
    if cfg.chrony_socket.is_empty() {
        return;
    }
    let ok = sock.is_some_and(|s| {
        s.send_to(
            &sys::sock_sample(pair.edge, offset, false),
            &cfg.chrony_socket,
        )
        .is_ok()
    });
    if ok {
        p.sent += 1;
    } else {
        p.send_errors += 1;
    }
}

fn pps_loop(config: &(dyn Fn() -> Gps + Sync), sh: &Shared) {
    let mut warned = String::new();
    loop {
        let cfg = config();
        // only with the receiver's port open: a PPS without its reports
        // names no second (and a desktop's /dev/pps0 is someone else's)
        let port_open = sh.status.lock().unwrap().open;
        if cfg.pps.is_empty() || cfg.device.is_empty() || !port_open {
            let mut s = sh.status.lock().unwrap();
            s.pps.device.clear();
            s.pps.open = false;
            drop(s);
            std::thread::sleep(Duration::from_secs(2));
            continue;
        }
        sh.status.lock().unwrap().pps.device = cfg.pps.clone();
        let pps = match sys::Pps::open(&cfg.pps) {
            Ok(p) => p,
            Err(e) => {
                let mut s = sh.status.lock().unwrap();
                s.pps.open = false;
                s.pps.last_error = Some(e.to_string());
                drop(s);
                warn_once(&mut warned, "gps", format!("{}: {e}", cfg.pps));
                std::thread::sleep(Duration::from_secs(10));
                continue;
            }
        };
        {
            let mut s = sh.status.lock().unwrap();
            s.pps.open = true;
            s.pps.last_error = None;
        }
        warned.clear();
        let mut last_seq = None;
        let mut checked = Instant::now();
        loop {
            if checked.elapsed() > Duration::from_secs(3) {
                checked = Instant::now();
                if config() != cfg || !sh.status.lock().unwrap().open {
                    break;
                }
            }
            match pps.fetch(2) {
                Ok(Some(edge)) if Some(edge.sequence) != last_seq => {
                    last_seq = Some(edge.sequence);
                    sh.pairer.lock().unwrap().edge(edge.time);
                    let mut s = sh.status.lock().unwrap();
                    s.pps.sequence = Some(edge.sequence);
                    s.pps.last_edge = Some(edge.time);
                    s.pps.edges += 1;
                }
                Ok(_) => {}
                Err(e) => {
                    let mut s = sh.status.lock().unwrap();
                    s.pps.open = false;
                    s.pps.last_error = Some(e.to_string());
                    drop(s);
                    warn_once(&mut warned, "gps", format!("{}: {e}", cfg.pps));
                    std::thread::sleep(Duration::from_secs(10));
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locators() {
        // Oulu, and the corners
        assert_eq!(locator(65.0125, 25.4715).as_deref(), Some("KP25ra"));
        assert_eq!(locator(42.3583, -71.0603).as_deref(), Some("FN42li"));
        assert_eq!(locator(-33.8688, 151.2093).as_deref(), Some("QF56od"));
        assert_eq!(locator(90.0, 180.0).as_deref(), Some("RR99xx"));
        assert_eq!(locator(-90.0, -180.0).as_deref(), Some("AA00aa"));
        assert_eq!(locator(91.0, 0.0), None);
    }

    #[test]
    fn an_edge_seen_elsewhere_gets_its_second() {
        let mut p = PpsState {
            steady: pair::STEADY,
            last_pair: Some((1000.2, 1_796_210_000)),
            ..Default::default()
        };
        // the stamp of that edge, or of the next one before its report
        assert_eq!(p.edge_utc(1000.25), Some(1_796_210_000));
        assert_eq!(p.edge_utc(1001.26), Some(1_796_210_001));
        assert_eq!(p.edge_utc(1001.19), Some(1_796_210_001), "a little early");
        // too late after an edge to say which
        assert_eq!(p.edge_utc(1001.1), None);
        // an old pair, or no steady one
        assert_eq!(p.edge_utc(1010.25), None);
        p.steady = 1;
        assert_eq!(p.edge_utc(1000.25), None);
    }

    #[test]
    fn a_new_locator_must_hold() {
        let mut h = Holder::default();
        assert!(h.fix("KP25ga".into()), "the first is taken at once");
        for _ in 0..HOLD - 1 {
            assert!(!h.fix("KP25gb".into()));
        }
        // a flap back resets the count
        assert!(!h.fix("KP25ga".into()));
        for _ in 0..HOLD - 1 {
            assert!(!h.fix("KP25gb".into()));
        }
        assert!(h.fix("KP25gb".into()));
        assert_eq!(h.held.as_deref(), Some("KP25gb"));
    }
}

#[cfg(test)]
mod e2e {
    //! The serial path on a pty, edges injected as the PPS thread would,
    //! and chrony's socket: the samples that reach it.
    use super::*;
    use std::io::Write;
    use std::os::fd::FromRawFd;

    fn civil(days: i64) -> (i64, u32, u32) {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        (yoe + era * 400 + (m <= 2) as i64, m, d)
    }

    fn burst(utc: i64) -> String {
        let (y, m, d) = civil(utc.div_euclid(86_400));
        let t = utc.rem_euclid(86_400);
        let hms = format!("{:02}{:02}{:02}", t / 3600, t / 60 % 60, t % 60);
        let dmy = format!("{d:02}{m:02}{:02}", y % 100);
        [
            nmea::with_checksum(&format!(
                "GNGGA,{hms}.000,4221.4980,N,07103.6180,W,1,08,1.0,12.3,M,-33.0,M,,"
            )),
            nmea::with_checksum("GNGSA,A,3,05,13,15,,,,,,,,,,1.6,0.9,1.3,1"),
            nmea::with_checksum("GPGSV,1,1,03,05,40,083,46,13,60,200,44,15,20,300,38,0"),
            nmea::with_checksum(&format!(
                "GNRMC,{hms}.000,A,4221.4980,N,07103.6180,W,0.00,0.00,{dmy},,,A,V"
            )),
            nmea::with_checksum("GPTXT,01,01,01,ANTENNA OK"),
        ]
        .map(|l| l + "\r\n")
        .concat()
    }

    #[test]
    fn date_helper() {
        assert_eq!(civil(20_789), (2026, 12, 2));
        assert_eq!(civil(0), (1970, 1, 1));
    }

    #[test]
    fn a_receiver_on_a_pty_to_chrony() {
        let (mut m, mut s) = (0, 0);
        let mut name = [0 as libc::c_char; 128];
        // SAFETY: out pointers to locals; a buffer for the name
        let r = unsafe {
            libc::openpty(
                &mut m,
                &mut s,
                name.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(r, 0);
        // SAFETY: openpty gave us both fds
        let mut master = unsafe { std::fs::File::from_raw_fd(m) };
        let _slave = unsafe { std::fs::File::from_raw_fd(s) };
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
            .to_string_lossy()
            .into_owned();

        let dir = std::env::temp_dir().join(format!("web888-gps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock_path = dir.join("chrony.gps.sock");
        let _ = std::fs::remove_file(&sock_path);
        let chrony = UnixDatagram::bind(&sock_path).unwrap();
        chrony
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();

        let cfg = Gps {
            device: path,
            pps: String::new(),
            chrony_socket: sock_path.to_string_lossy().into_owned(),
            pps_delay_ms: 0.5,
            ..Gps::default()
        };
        let sh = Arc::new(Shared {
            status: Arc::new(Mutex::new(Status::default())),
            pairer: Mutex::new(pair::Pairer::default()),
        });
        let fixes = Arc::new(Mutex::new(Vec::new()));
        {
            let (sh, cfg, fixes) = (sh.clone(), cfg.clone(), fixes.clone());
            std::thread::spawn(move || {
                let c2 = cfg.clone();
                let f = sys::open_serial(&cfg.device, cfg.baud).unwrap();
                let baud = cfg.baud;
                let mut holder = Holder::default();
                let on_fix: OnFix =
                    Box::new(move |mode, loc| fixes.lock().unwrap().push((mode, loc)));
                let _ = read_port(
                    f,
                    baud,
                    &cfg,
                    &move || c2.clone(),
                    &sh,
                    &mut holder,
                    &on_fix,
                );
            });
        }
        // five seconds: an edge at each whole second, its report 40 ms on
        let mut edges = Vec::new();
        for _ in 0..5 {
            let now = now_s();
            std::thread::sleep(Duration::from_secs_f64(now.ceil() - now));
            let edge = now_s();
            sh.pairer.lock().unwrap().edge(edge);
            edges.push(edge);
            std::thread::sleep(Duration::from_millis(40));
            master
                .write_all(burst(edge.round() as i64).as_bytes())
                .unwrap();
        }
        // seconds 3, 4 (the 3rd onwards; the 5th's report ends when the
        // port goes quiet)
        let mut got = Vec::new();
        let mut b = [0u8; 64];
        while got.len() < 3 {
            let n = chrony.recv(&mut b).expect("a sample");
            assert_eq!(n, 40);
            let at = i64::from_ne_bytes(b[0..8].try_into().unwrap()) as f64
                + i64::from_ne_bytes(b[8..16].try_into().unwrap()) as f64 * 1e-6;
            let off = f64::from_ne_bytes(b[16..24].try_into().unwrap());
            got.push((at, off));
        }
        for (i, (at, off)) in got.iter().enumerate() {
            let e = edges[i + 2];
            assert!((at - e).abs() < 2e-6, "stamped at the edge: {at} {e}");
            let want = e.round() - e + 0.5e-3;
            assert!((off - want).abs() < 2e-6, "{off} {want}");
        }
        let st = sh.status.lock().unwrap().clone();
        assert!(st.fix.valid);
        assert_eq!(st.fix.mode, 3);
        assert_eq!(st.fix.locator.as_deref(), Some("FN42li"));
        assert_eq!(st.antenna.as_deref(), Some("OK"));
        assert_eq!(st.pps.sent, 3);
        assert_eq!(st.satellites.len(), 3);
        assert!(st.satellites.iter().all(|s| s.used));
        assert!(
            fixes
                .lock()
                .unwrap()
                .iter()
                .any(|(m, l)| *m == 3 && l.as_deref() == Some("FN42li"))
        );
        // the receiver falls silent: what it said last no longer holds
        let t0 = Instant::now();
        while sh.status.lock().unwrap().fix.valid {
            assert!(t0.elapsed() < Duration::from_secs(15));
            std::thread::sleep(Duration::from_millis(50));
        }
        let st = sh.status.lock().unwrap().clone();
        assert_eq!((st.fix.mode, st.fix.used, st.satellites.len()), (0, 0, 0));
        assert_eq!((st.pps.steady, st.pps.offset_s), (0, None));
        assert_eq!(st.antenna, None);
        assert_eq!(st.pps.sent, 3, "the counts stay");
        assert_eq!(st.fix.locator.as_deref(), Some("FN42li"), "and the place");
        let t0 = Instant::now();
        while fixes.lock().unwrap().last() != Some(&(0, None)) {
            assert!(t0.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
