// SPDX-License-Identifier: GPL-3.0-or-later
//! One web user: a WebSocket connection, an RX channel lease, its audio
//! job on the DSP pool, and its waterfall: drawn from its own channel when
//! the view lies inside it, else a (shared) hardware view.

use crate::proto::{self, ClientMsg, Limits, Mode, RadioInfo, ServerMsg, State, UserMark, WfReq};
use crate::users::{Name, UserPub, Users};
use crate::wfsvc::{HwView, Waterfalls};
use crate::workers::{AudioCmd, AudioJob, ChanView, Out, WfSink};
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use web888_core::leases::{Channels, Class, Lease, LeaseState};
use web888_core::pool::DspPool;
use web888_core::wf::SessionId;
use web888_dsp::agc::AgcSpec;
use web888_dsp::audio::{AUDIO_RATE, AUDIO_RATES, AudioSpec, audio_rate_for};
use web888_dsp::chan::Droop;
use web888_hw::HwStatus;
use web888_skim::events::{Level, emit};

pub const BINS_MAX: usize = 4096;
pub const FPS_MAX: f64 = 30.0;
/// Views at most this wide, inside the RX channel's flat part around the
/// dial, are drawn from the channel (no WF slot).
const CHAN_VIEW_SPAN: f64 = 40_000.0;
const CHAN_VIEW_EDGE: f64 = 20_000.0;

/// What every session shares: the hw thread's status, the radio
/// description, the RX channel leases, the DSP pool and the waterfalls.
pub struct Shared {
    pub status: Arc<HwStatus>,
    pub radio: RadioInfo,
    pub channels: Arc<Channels>,
    pub pool: Arc<DspPool>,
    pub waterfalls: Waterfalls,
    /// Stage-2 RX decimation the hardware runs at (droop compensation).
    pub rx_r2: u16,
    /// The configuration's live settings (reloaded without a restart).
    pub live: tokio::sync::watch::Receiver<Arc<web888_config::Config>>,
    /// Sessions per client address, and each address's listening time
    /// today.
    pub ips: Mutex<Ips>,
    pub sessions: AtomicUsize,
    pub next_session: AtomicU64,
    pub users: Users,
    /// Logins, the session registry and the admin's hooks.
    pub admin: crate::admin::Admin,
    /// The skimmers' spots and status (none: no skimmer service).
    pub skim: Option<Skim>,
    /// One minute of `limits.session_minutes` / `idle_minutes` (60 s;
    /// tests shorten it).
    pub limit_unit: Duration,
    /// Kiwi protocol streams (`doc/m5-kiwi.md`).
    pub kiwi: crate::kiwi::Registry,
}

/// Sessions per client address, and the listening time each address
/// used today (UTC; sessions that ended), for `[limits] per_ip` and
/// `daily_minutes`; and the wide IQ streams per address. All by
/// [`crate::limit_key`] (IPv6: the /64).
#[derive(Default)]
pub struct Ips {
    pub count: HashMap<IpAddr, usize>,
    wide: HashMap<IpAddr, usize>,
    /// The UTC day (days since the epoch) `used` counts.
    day: u64,
    used: HashMap<IpAddr, Duration>,
}

/// Today's UTC day number.
fn utc_day() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 86_400
}

/// Of a session that listened `d` until now (Unix time): what counts for
/// today, and today's UTC day number. (Over midnight, only the part since:
/// the day before's allowance is gone with it.)
fn today(d: Duration, now: Duration) -> (Duration, u64) {
    let day = now.as_secs() / 86_400;
    (d.min(now - Duration::from_secs(day * 86_400)), day)
}

impl Ips {
    fn roll(&mut self, day: u64) {
        if day != self.day {
            self.day = day;
            self.used.clear();
        }
    }

    /// The time `ip` used on `day`.
    pub fn used(&mut self, ip: IpAddr, day: u64) -> Duration {
        self.roll(day);
        self.used.get(&ip).copied().unwrap_or_default()
    }

    /// `ip` listened `d` more on `day`.
    pub fn add(&mut self, ip: IpAddr, d: Duration, day: u64) {
        self.roll(day);
        *self.used.entry(ip).or_default() += d;
    }
}

/// Why a session isn't let in.
#[derive(Debug, PartialEq)]
pub(crate) enum Refused {
    /// The address has this many sessions already.
    TooMany(usize),
    /// `[limits] blocked`.
    Blocked,
    /// The address used its `daily_minutes`.
    Daily(u32),
    /// `[limits] max_sessions` reached.
    Busy,
}

impl Refused {
    pub(crate) fn msg(&self) -> String {
        match self {
            Refused::TooMany(n) => format!("too many sessions from your address (at most {n})"),
            Refused::Blocked => "this receiver doesn't accept connections from your address".into(),
            Refused::Busy => "the receiver is busy: too many sessions, try again later".into(),
            Refused::Daily(m) => {
                format!(
                    "your address has used today's {m} minutes on this receiver: back at 00:00 UTC"
                )
            }
        }
    }
}

/// What the web side sees of the skimmers (`doc/m4-skimmers.md` §5).
pub struct Skim {
    pub bus: Arc<web888_skim::SpotBus>,
    pub skimmers: Option<Arc<web888_skim::Skimmers>>,
    pub pskreporter: Option<Arc<Mutex<web888_skim::pskreporter::Status>>>,
    pub wsprnet: Option<Arc<Mutex<web888_skim::wsprnet::Status>>>,
    /// The board GPS fix's locator (`[gps] locator`).
    pub fix_locator: Option<Arc<Mutex<web888_skim::fixloc::FixLocator>>>,
    /// The board's GPS receiver (`[gps]`).
    pub gps: Option<Arc<Mutex<web888_gps::Status>>>,
    /// The radio receives live signals (spots can be uploaded).
    pub live: bool,
}

/// Recent spots a session gets when it asks: this far back, at most
/// this many.
const SPOTS_BACK_S: f64 = 30.0 * 60.0;
const SPOTS_FIRST: usize = 1000;

/// Close codes of sessions the server ends by its limits.
pub const CLOSE_TIME_LIMIT: u16 = 4001;
pub const CLOSE_IDLE: u16 = 4002;
pub const CLOSE_DAILY: u16 = 4003;
/// The client speaks a protocol version the server doesn't.
pub const CLOSE_PROTO: u16 = 4004;

/// What the session and idle limits say now.
#[derive(Debug, PartialEq)]
pub(crate) enum Timeout {
    /// A minute left.
    Warn(String),
    /// Over: close with this code and reason.
    End(u16, String),
}

/// The session time limit and the idle limit, with a warning one minute
/// ahead (limits of two minutes or more). Admins aren't limited.
#[derive(Default)]
pub(crate) struct Timeouts {
    warned_age: bool,
    warned_idle: bool,
    warned_daily: bool,
    /// What is left of the address's daily time (`[limits]
    /// daily_minutes`) as the session began, and the limit; none: no limit.
    pub(crate) daily: Option<(Duration, u32)>,
}

impl Timeouts {
    pub(crate) fn check(
        &mut self,
        l: &web888_config::Limits,
        unit: Duration,
        age: Duration,
        idle: Duration,
    ) -> Option<Timeout> {
        if l.session_minutes > 0 {
            let t = unit * l.session_minutes;
            if age >= t {
                return Some(Timeout::End(
                    CLOSE_TIME_LIMIT,
                    format!("session time limit ({} min) reached", l.session_minutes),
                ));
            }
            if l.session_minutes >= 2 && age + unit >= t && !self.warned_age {
                self.warned_age = true;
                return Some(Timeout::Warn(
                    "the session time limit ends this session in a minute".into(),
                ));
            }
        }
        if let Some((left, m)) = self.daily {
            if age >= left {
                return Some(Timeout::End(CLOSE_DAILY, Refused::Daily(m).msg()));
            }
            if left >= unit * 2 && age + unit >= left && !self.warned_daily {
                self.warned_daily = true;
                return Some(Timeout::Warn(
                    "your address's daily time on this receiver ends this session in a minute"
                        .into(),
                ));
            }
        }
        if l.idle_minutes > 0 {
            let t = unit * l.idle_minutes;
            if idle >= t {
                return Some(Timeout::End(
                    CLOSE_IDLE,
                    format!("no activity for {} min", l.idle_minutes),
                ));
            }
            if l.idle_minutes >= 2 && idle + unit >= t && !self.warned_idle {
                self.warned_idle = true;
                return Some(Timeout::Warn(
                    "no activity: this session ends in a minute (tune or change anything to stay)"
                        .into(),
                ));
            }
        }
        None
    }

    /// The user did something.
    pub(crate) fn input(&mut self) {
        self.warned_idle = false;
    }
}

/// A new session's dial (if in range; `[web] default_freq` overrides) and
/// waterfall span: the 40 m SSB band in view. The idea is from PR #2
/// (jorksx).
const START_HZ: f64 = 7_066_000.0;
const START_SPAN_HZ: f64 = 960_000.0;

impl Shared {
    /// Initial dial frequency: the configured one, else 7.066 MHz if in
    /// range, else the middle of the range.
    pub fn default_hz(&self) -> f64 {
        let r = &self.radio;
        let want = self.live.borrow().web.default_freq.unwrap_or(
            if (r.rf_lo..=r.rf_hi).contains(&START_HZ) {
                START_HZ
            } else {
                (r.rf_lo + r.rf_hi) / 2.0
            },
        );
        want.clamp(r.rf_lo, r.rf_hi)
    }

    /// FFTs per waterfall line at most.
    pub fn wf_budget(&self) -> usize {
        self.live.borrow().web.wf_budget.max(1)
    }

    /// The audio rates a session can choose: those its RX channel gives,
    /// and with the channelizer's bins all (`wideaudio`).
    pub fn audio_rates(&self) -> Vec<f64> {
        let bins = self.waterfalls.tap().is_some();
        AUDIO_RATES
            .into_iter()
            .filter(|&r| bins || audio_rate_for(r, self.radio.rx_rate) == r)
            .collect()
    }

    pub fn hello(&self, session: SessionId, class: Class) -> ServerMsg {
        ServerMsg::Hello {
            session,
            class: class.name().into(),
            proto: proto::PROTO,
            server: format!("web888d {}", env!("CARGO_PKG_VERSION")),
            codec: "pcm16".into(),
            codecs: crate::codec::Codec::ALL
                .iter()
                .map(|c| c.name().into())
                .collect(),
            audio_rate: AUDIO_RATE,
            audio_rates: self.audio_rates(),
            radio: self.radio.clone(),
            limits: Limits {
                bins_max: BINS_MAX,
                fps_max: FPS_MAX,
            },
            spots: self.spots_on(),
            wide: self.wide_on(),
            features: self.features(),
        }
    }

    /// The server runs skimmers (spots can be asked for).
    fn spots_on(&self) -> bool {
        self.skim.is_some() && self.live.borrow().skimmer.iter().any(|s| s.enabled)
    }

    /// Wide IQ can be asked for.
    fn wide_on(&self) -> bool {
        self.waterfalls.tap().is_some()
    }

    /// The kernel clock's state into the timebases (the session's and
    /// the wide tap's): whatever reads them first.
    pub fn host_clock_to_timebases(&self) {
        if let Some((synced, err)) = crate::sysstat::kernel_clock() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64());
            self.status
                .timebase
                .lock()
                .unwrap()
                .set_system(synced, err, now);
            if let Some(t) = self.waterfalls.tap() {
                t.timebase().set_system(synced, err, now);
            }
        }
    }

    /// The receiver's clock, as `timebase` tells it (`doc/api.md` §8.5),
    /// after taking the kernel clock's state into the timebase.
    pub fn timebase_msg(&self) -> ServerMsg {
        self.host_clock_to_timebases();
        let tb = self.status.timebase.lock().unwrap();
        let i = tb.info();
        ServerMsg::Timebase {
            source: i.source.name().into(),
            uncertainty: i.uncertainty.is_finite().then_some(i.uncertainty),
            adc_ppm: i.adc_ppm.map(|p| (p * 1000.0).round() / 1000.0),
        }
    }

    /// What this server can do, for `hello` and `/api/version`
    /// (`doc/api.md` §8.1).
    pub fn features(&self) -> Vec<String> {
        let mut f: Vec<&str> = vec![
            "ids",
            "listen",
            "share",
            "name",
            "wfpack",
            "agc-custom",
            "notch",
            "squelch",
            "timestamps",
        ];
        f.extend(crate::codec::Codec::ALL.iter().map(|c| c.name()));
        if self.audio_rates().len() > 1 {
            f.push("audio-rates");
        }
        if self.spots_on() {
            f.push("spots");
        }
        if self.wide_on() {
            f.push("wide");
        }
        f.into_iter().map(String::from).collect()
    }

    /// A new session's waterfall: START_SPAN_HZ around the dial (or the
    /// nearest span the hardware has), kept inside the range.
    pub fn start_view(&self, hz: f64) -> WfReq {
        let r = &self.radio;
        let mut decim = r.wf_decim_min;
        while decim < r.wf_decim_max && r.adc_hz / (decim as f64) > START_SPAN_HZ {
            decim *= 2;
        }
        self.clamp_wf(WfReq {
            center_hz: hz,
            decim,
            bins: 1024,
            fps: 20.0,
            pack: false,
        })
    }

    /// The widest waterfall: the whole tunable range, or if the widest
    /// span can't cover it (iq backend), centred on the dial `hz`.
    pub fn full_view(&self, hz: f64) -> WfReq {
        let r = &self.radio;
        let width = (r.rf_hi - r.rf_lo).max(1.0);
        let mut decim = r.wf_decim_max;
        while decim > r.wf_decim_min && r.adc_hz / (decim as f64) < width {
            decim /= 2;
        }
        let covers = r.adc_hz / (decim as f64) >= width;
        WfReq {
            center_hz: if covers {
                (r.rf_lo + r.rf_hi) / 2.0
            } else {
                hz
            },
            decim,
            bins: 1024,
            fps: 20.0,
            pack: false,
        }
    }

    pub(crate) fn clamp_wf(&self, w: WfReq) -> WfReq {
        let mut w = clamp_view(&self.radio, w);
        // the channelizer's bins end below the band's top (2047 of 30 kHz
        // end at 61.395 MHz): a view meets at least one, or it would have
        // nothing to show
        if let Some(tap) = self.waterfalls.tap() {
            let c = tap.caps();
            let half = self.radio.adc_hz / w.decim as f64 / 2.0;
            let (lo, hi) = (w.center_hz - half, w.center_hz + half);
            if crate::binview::view_bins(&c, lo, hi).is_empty()
                && let Some(k) = (0..c.bins).min_by(|&a, &b| {
                    let d = |k: usize| (c.freq(k) - w.center_hz).abs();
                    d(a).total_cmp(&d(b))
                })
            {
                w.center_hz = c.freq(k);
            }
        }
        w
    }

    fn clamp_hz(&self, hz: f64) -> f64 {
        if hz.is_finite() {
            hz.clamp(self.radio.rf_lo, self.radio.rf_hi)
        } else {
            self.default_hz()
        }
    }
}

fn audio_spec(s: &State) -> AudioSpec {
    let mut a = AudioSpec::new(s.mode.into());
    a.lo_hz = s.lo;
    a.hi_hz = s.hi;
    a.pitch_hz = s.pitch;
    a.gain_db = s.gain_db;
    a.nb = (s.nb > 0.0).then_some(s.nb);
    a.nr = s.nr;
    a.notch = s.notch;
    a.squelch_db = s.squelch.then_some(s.squelch_db);
    a.rate = s.audio_rate;
    a.agc = if s.agc {
        let base = match s.agc_speed.preset() {
            Some(p) if s.mode.is_am() => AgcSpec::am_at(p),
            Some(p) => AgcSpec::ssb_at(p),
            None => AgcSpec {
                hang_s: f64::from(s.agc_hang_ms) / 1000.0,
                decay_db_s: f64::from(s.agc_decay_db_s),
                ..AgcSpec::ssb()
            },
        };
        Some(AgcSpec {
            max_gain_db: s.gain_db,
            ..base
        })
    } else {
        None
    };
    a.clamped()
}

/// Write the clamped spec back into the state the client sees.
fn sync_state(s: &mut State, a: &AudioSpec) {
    s.lo = a.lo_hz;
    s.hi = a.hi_hz;
    s.pitch = a.pitch_hz;
    s.gain_db = a.gain_db;
    s.nb = a.nb.unwrap_or(0.0);
    s.nr = a.nr;
    if let Some(d) = a.squelch_db {
        s.squelch_db = d;
    }
}

/// A session's place: counted per client address; its waterfall, user
/// and registry entries are removed when dropped.
pub(crate) struct Admission<'a> {
    sh: &'a Shared,
    ip: IpAddr,
    pub(crate) id: SessionId,
    /// A Kiwi session (the metrics count them apart).
    kiwi: bool,
    /// Counted against the address's daily time: from when.
    since: Option<std::time::Instant>,
    /// When it started, and whether its lines go to the log sinks
    /// (`session` in their events).
    started: std::time::Instant,
    log: bool,
    /// The session's timeouts, with what is left of the daily time.
    pub(crate) timeouts: Timeouts,
}

impl<'a> Admission<'a> {
    /// Err if the address is blocked, has its limit of sessions already,
    /// or used its daily time (`admin`: admins aren't limited, and trusted
    /// addresses only by `blocked`).
    pub(crate) fn new(sh: &'a Shared, ip: IpAddr, admin: bool) -> Result<Self, Refused> {
        let (limit, trusted, blocked, daily, max, log) = {
            let c = sh.live.borrow();
            let l = &c.limits;
            (
                l.per_ip,
                l.trusted.iter().any(|n| n.contains(ip)),
                l.blocked.iter().any(|n| n.contains(ip)),
                l.daily_minutes,
                l.max_sessions,
                c.logs_sessions(),
            )
        };
        let refused = |r: Refused| {
            if log {
                emit(
                    Level::Notice,
                    "session",
                    format!("{ip} refused: {}", r.msg()),
                );
            }
            Err(r)
        };
        if blocked && !admin {
            return refused(Refused::Blocked);
        }
        let exempt = admin || trusted;
        let key = crate::limit_key(ip);
        let mut ips = sh.ips.lock().unwrap();
        // (counted under the lock: admissions don't race past the cap)
        if max > 0 && !admin && sh.sessions.load(Ordering::Relaxed) >= max {
            return refused(Refused::Busy);
        }
        let mut timeouts = Timeouts::default();
        if daily > 0 && !exempt {
            let full = sh.limit_unit * daily;
            let used = ips.used(key, utc_day());
            if used >= full {
                return refused(Refused::Daily(daily));
            }
            timeouts.daily = Some((full - used, daily));
        }
        let n = ips.count.entry(key).or_insert(0);
        if limit > 0 && *n >= limit && !exempt {
            return refused(Refused::TooMany(limit));
        }
        *n += 1;
        sh.sessions.fetch_add(1, Ordering::Relaxed);
        let id = sh.next_session.fetch_add(1, Ordering::Relaxed) + 1;
        if log {
            emit(Level::Info, "session", format!("{id}: {ip} connected"));
        }
        Ok(Admission {
            sh,
            ip,
            id,
            kiwi: false,
            since: (!exempt).then(std::time::Instant::now),
            started: std::time::Instant::now(),
            log,
            timeouts,
        })
    }

    /// Counted as a Kiwi session.
    pub(crate) fn kiwi(mut self) -> Self {
        self.kiwi = true;
        crate::metrics::KIWI_SESSIONS.fetch_add(1, Ordering::Relaxed);
        self
    }
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        if self.kiwi {
            crate::metrics::KIWI_SESSIONS.fetch_sub(1, Ordering::Relaxed);
        }
        self.sh.waterfalls.remove(self.id);
        let user = self.sh.users.get(self.id);
        self.sh.users.leave(self.id);
        let entry = self.sh.admin.sessions.lock().unwrap().remove(&self.id);
        if self.log {
            let l = left_line(
                self.id,
                self.ip,
                self.kiwi,
                self.started.elapsed(),
                user,
                entry,
            );
            emit(Level::Info, "session", l);
        }
        let mut ips = self.sh.ips.lock().unwrap();
        let key = crate::limit_key(self.ip);
        if let Some(t) = self.since {
            // (the limit is in `limit_unit`s of real time: tests shorten them)
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let (d, day) = today(t.elapsed(), now);
            ips.add(key, d, day);
        }
        if let Some(n) = ips.count.get_mut(&key) {
            *n -= 1;
            if *n == 0 {
                ips.count.remove(&key);
            }
        }
        self.sh.sessions.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A session's last line in the log: who, how long, where it listened
/// last, and the frames it was too slow to take.
fn left_line(
    id: SessionId,
    ip: IpAddr,
    kiwi: bool,
    d: Duration,
    user: Option<UserPub>,
    entry: Option<crate::admin::Entry>,
) -> String {
    let s = d.as_secs();
    let mut l = format!(
        "{id}: {ip} left after {}:{:02}:{:02}",
        s / 3600,
        s / 60 % 60,
        s % 60
    );
    let mut what = Vec::new();
    if kiwi {
        what.push("kiwi".to_string());
    }
    if let Some(e) = &entry {
        what.push(format!("{:?}", e.class).to_lowercase());
        if let Some(t) = &e.token {
            what.push(format!("token {t}"));
        }
    }
    if !what.is_empty() {
        l += &format!(" ({})", what.join(", "));
    }
    if let Some(u) = user {
        let mode = format!("{:?}", u.mode).to_lowercase();
        l += &format!(", {:.3} kHz {mode}", u.hz / 1e3);
    }
    if let Some(e) = entry {
        let (a, w) = (
            e.audio_drops.load(Ordering::Relaxed),
            e.wf_drops.load(Ordering::Relaxed),
        );
        if a + w > 0 {
            l += &format!(", dropped {a} audio and {w} waterfall frames");
        }
    }
    l
}

/// The session's view drawn from its channel, if it fits there.
fn chan_view(sh: &Shared, st: &State, granted: bool) -> Option<ChanView> {
    let span = sh.radio.adc_hz / st.wf.decim as f64;
    let off = (st.wf.center_hz - st.hz).abs() + span / 2.0;
    let fits = span <= CHAN_VIEW_SPAN && off <= CHAN_VIEW_EDGE;
    (granted && fits && !sh.waterfalls.bins_mode()).then_some(ChanView {
        dial_hz: st.hz,
        center_hz: st.wf.center_hz,
        span_hz: span,
        bins: st.wf.bins,
        fps: st.wf.fps,
        budget: sh.wf_budget(),
    })
}

/// Point the session's waterfall at its view: from its channel or from
/// the hardware.
fn apply_wf(
    sh: &Shared,
    id: SessionId,
    st: &State,
    granted: bool,
    sink: &WfSink,
    audio: &crossbeam_channel::Sender<AudioCmd>,
) {
    let cv = chan_view(sh, st, granted);
    let _ = audio.send(AudioCmd::Wf(cv));
    let hw = cv.is_none().then_some(HwView {
        center_hz: st.wf.center_hz,
        decim: st.wf.decim,
        bins: st.wf.bins,
        fps: st.wf.fps,
    });
    sh.waterfalls.set(id, hw, sink, sh.wf_budget());
}

async fn send_json(ws: &mut WebSocket, m: &ServerMsg) -> bool {
    send_reply(ws, m, None).await
}

/// A message answering a request with this id (none: not an answer).
async fn send_reply(ws: &mut WebSocket, m: &ServerMsg, id: Option<&serde_json::Value>) -> bool {
    let s = proto::server_text(m, id);
    crate::ws_send(ws, Message::Text(s.into())).await
}

/// A close frame (within the send timeout; the session ends either way).
async fn close(ws: &mut WebSocket, code: u16, reason: Utf8Bytes) {
    let _ = crate::ws_send(ws, Message::Close(Some(CloseFrame { code, reason }))).await;
}

fn lease_msg(s: LeaseState) -> ServerMsg {
    match s {
        LeaseState::Granted { .. } => ServerMsg::Lease {
            granted: true,
            position: 0,
        },
        LeaseState::Waiting { position } => ServerMsg::Lease {
            granted: false,
            position,
        },
        LeaseState::Closed => ServerMsg::Lease {
            granted: false,
            position: 0,
        },
    }
}

/// The next publication of the user followed (none: they left); never
/// ready when not following.
async fn followed(f: &mut Option<(SessionId, watch::Receiver<UserPub>)>) -> Option<UserPub> {
    match f {
        Some((_, rx)) => match rx.changed().await {
            Ok(()) => Some(*rx.borrow_and_update()),
            Err(_) => None,
        },
        None => std::future::pending().await,
    }
}

/// Whether a session's wide IQ streams go uncounted for its address:
/// admins and unlimited tokens, and addresses in `[limits] trusted` (the
/// owner's own network: several programs and pages at once). The
/// receiver's own cap (`wideiq::MAX_STREAMS`) still holds.
pub(crate) fn wide_exempt(limits: &web888_config::Limits, ip: IpAddr, unlimited: bool) -> bool {
    unlimited || limits.trusted.iter().any(|n| n.contains(ip))
}

/// A wide IQ stream's place in its address's count (one an address;
/// [`wide_exempt`] sessions aren't limited).
struct WideSlot<'a> {
    sh: &'a Shared,
    key: IpAddr,
}

impl<'a> WideSlot<'a> {
    fn take(sh: &'a Shared, ip: IpAddr, unlimited: bool) -> Option<Self> {
        let key = crate::limit_key(ip);
        let mut ips = sh.ips.lock().unwrap();
        let n = ips.wide.entry(key).or_insert(0);
        if *n >= 1 && !unlimited {
            return None;
        }
        *n += 1;
        Some(WideSlot { sh, key })
    }
}

impl Drop for WideSlot<'_> {
    fn drop(&mut self) {
        let mut ips = self.sh.ips.lock().unwrap();
        if let Some(n) = ips.wide.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                ips.wide.remove(&self.key);
            }
        }
    }
}

/// A session's state between messages.
struct Session<'a> {
    sh: &'a Shared,
    id: SessionId,
    st: State,
    /// The user's own dial (`st.hz` follows the user listened along to).
    own_hz: f64,
    lease: Lease,
    follow: Option<(SessionId, watch::Receiver<UserPub>)>,
    me: watch::Sender<UserPub>,
    audio: crossbeam_channel::Sender<AudioCmd>,
    sink: WfSink,
    /// The wide IQ stream (none: off), its place in the address's
    /// count, and where its frames go.
    wide: Option<(crate::wideiq::Stream, WideSlot<'a>)>,
    wide_out: Out,
    /// The client's address, and whether limits spare it (admins).
    ip: IpAddr,
    unlimited: bool,
    /// `st.listen` for the admin (0: none).
    listen_pub: Arc<AtomicU64>,
    /// New spots, when the client asked for them.
    spots: Option<tokio::sync::broadcast::Receiver<Arc<web888_skim::Spot>>>,
}

impl Session<'_> {
    fn set_listen(&mut self, user: Option<SessionId>) {
        self.st.listen = user;
        self.listen_pub.store(user.unwrap_or(0), Ordering::Relaxed);
    }

    /// The channel the audio comes from: the followed user's or our own.
    fn channel(&self) -> Option<usize> {
        match &self.follow {
            Some((_, rx)) => rx.borrow().channel,
            None => self.lease.channel(),
        }
    }

    fn publish(&self) {
        let p = UserPub {
            name: Name::new(&self.st.name),
            hz: self.own_hz,
            mode: self.st.mode,
            channel: self.lease.channel(),
            share: self.st.share,
        };
        self.me.send_if_modified(|v| {
            let changed = *v != p;
            *v = p;
            changed
        });
    }

    /// Point the audio and the waterfall at the current channel and dial.
    fn route(&self) {
        let ch = self.channel();
        let _ = self.audio.send(AudioCmd::Dial(self.st.hz));
        let _ = self.audio.send(AudioCmd::Channel(ch));
        apply_wf(
            self.sh,
            self.id,
            &self.st,
            ch.is_some(),
            &self.sink,
            &self.audio,
        );
    }

    fn listen(&mut self, user: SessionId) -> Result<(), String> {
        if self.lease.channel().is_some() {
            return Err("you have a receiver: tune to their frequency instead".into());
        }
        let rx = (user != self.id)
            .then(|| self.sh.users.follow(user))
            .flatten()
            .filter(|rx| rx.borrow().followable())
            .ok_or(format!("user {user} can't be listened to"))?;
        self.st.hz = rx.borrow().hz;
        self.follow = Some((user, rx));
        self.set_listen(Some(user));
        self.route();
        Ok(())
    }

    fn stop_listening(&mut self) {
        if self.follow.take().is_some() {
            self.set_listen(None);
            self.st.hz = self.own_hz;
            self.route();
        }
    }

    /// The followed user changed (`None`: left). Returns a notice when
    /// listening along ended.
    fn on_followed(&mut self, p: Option<UserPub>) -> Option<String> {
        let user = self.follow.as_ref()?.0;
        match p {
            Some(p) if p.followable() => {
                // their dial, and maybe their channel, moved
                self.st.hz = p.hz;
                self.route();
                None
            }
            Some(p) if !p.share => {
                self.stop_listening();
                Some(format!("user {user} stopped sharing"))
            }
            Some(_) => {
                self.stop_listening();
                Some(format!("user {user} lost their receiver"))
            }
            None => {
                self.stop_listening();
                Some(format!("user {user} left"))
            }
        }
    }

    fn handle(&mut self, msg: ClientMsg) -> Vec<ServerMsg> {
        let st = |s: &Self| ServerMsg::State(s.st.clone());
        match msg {
            // (an unsupported version is turned away in `run`)
            ClientMsg::Hello { codecs, .. } => {
                let known = codecs.iter().filter_map(|c| crate::codec::Codec::parse(c));
                let _ = self.audio.send(AudioCmd::Known(known.collect()));
                vec![]
            }
            ClientMsg::Ping { t } => vec![ServerMsg::Pong { t }],
            ClientMsg::Tune { hz } => {
                // tuning ends listening along
                self.follow = None;
                self.set_listen(None);
                self.own_hz = self.sh.clamp_hz(hz);
                self.st.hz = self.own_hz;
                self.lease.tune(self.own_hz);
                self.publish();
                self.route();
                vec![st(self)]
            }
            ClientMsg::Mode {
                mode,
                lo,
                hi,
                pitch,
            } => {
                let d = AudioSpec::new(mode.into());
                self.st.mode = mode;
                self.st.lo = lo.unwrap_or(d.lo_hz);
                self.st.hi = hi.unwrap_or(d.hi_hz);
                self.st.pitch = pitch.unwrap_or(self.st.pitch);
                let a = audio_spec(&self.st);
                sync_state(&mut self.st, &a);
                let _ = self.audio.send(AudioCmd::Spec(a));
                self.publish();
                vec![st(self)]
            }
            ClientMsg::Audio {
                agc,
                gain_db,
                agc_speed,
                agc_hang_ms,
                agc_decay_db_s,
                nb,
                nr,
                notch,
                squelch,
                squelch_db,
                audio_rate,
                codec,
                timestamps,
            } => {
                let mut extra = vec![];
                if let Some(on) = timestamps
                    && on != self.st.timestamps
                {
                    self.st.timestamps = on;
                    let _ = self.audio.send(AudioCmd::Timestamps(on));
                    if on {
                        extra.push(self.sh.timebase_msg());
                    }
                }
                if let Some(c) = codec.as_deref().and_then(crate::codec::Codec::parse) {
                    self.st.codec = c.name().into();
                    let _ = self.audio.send(AudioCmd::Codec(c));
                }
                let rates = self.sh.audio_rates();
                let s = &mut self.st;
                if let Some(r) = audio_rate {
                    s.audio_rate = if rates.contains(&r) { r } else { AUDIO_RATE };
                }
                s.agc = agc.unwrap_or(s.agc);
                s.gain_db = gain_db.unwrap_or(s.gain_db);
                s.agc_speed = agc_speed.unwrap_or(s.agc_speed);
                let (h0, h1) = crate::proto::AGC_HANG_MS;
                s.agc_hang_ms = agc_hang_ms
                    .filter(|v| v.is_finite())
                    .unwrap_or(s.agc_hang_ms)
                    .clamp(h0, h1);
                let (d0, d1) = crate::proto::AGC_DECAY_DB_S;
                s.agc_decay_db_s = agc_decay_db_s
                    .filter(|v| v.is_finite())
                    .unwrap_or(s.agc_decay_db_s)
                    .clamp(d0, d1);
                s.nb = nb.filter(|v| v.is_finite()).unwrap_or(s.nb);
                s.nr = nr.filter(|v| v.is_finite()).unwrap_or(s.nr);
                s.notch = notch.unwrap_or(s.notch);
                s.squelch = squelch.unwrap_or(s.squelch);
                s.squelch_db = squelch_db
                    .filter(|v| v.is_finite())
                    .unwrap_or(s.squelch_db)
                    .clamp(-160.0, 0.0);
                let a = audio_spec(&self.st);
                sync_state(&mut self.st, &a);
                let _ = self.audio.send(AudioCmd::Spec(a));
                let mut r = vec![st(self)];
                r.append(&mut extra);
                r
            }
            ClientMsg::Wf(w) => {
                self.st.wf = self.sh.clamp_wf(w);
                self.sink.set_pack(w.pack);
                self.route();
                vec![st(self)]
            }
            ClientMsg::Share { on } => {
                self.st.share = on;
                self.publish();
                vec![st(self)]
            }
            ClientMsg::Listen { user: Some(u) } => match self.listen(u) {
                Ok(()) => vec![st(self)],
                Err(msg) => vec![ServerMsg::Error { msg }],
            },
            ClientMsg::Listen { user: None } => {
                self.stop_listening();
                vec![st(self)]
            }
            ClientMsg::Wide { on: false, .. } => {
                self.wide = None;
                vec![]
            }
            // a receiver of one's own first: not while waiting for one,
            // nor as a guest beyond the open channels
            ClientMsg::Wide { on: true, .. } if self.lease.channel().is_none() => {
                self.wide = None;
                vec![ServerMsg::Error {
                    msg: "wide IQ needs a receiver of your own".into(),
                }]
            }
            ClientMsg::Wide {
                on: true,
                hz,
                bits,
                timestamps,
            } => {
                self.wide = None; // one at a time
                let Some(tap) = self.sh.waterfalls.tap() else {
                    return vec![ServerMsg::Error {
                        msg: "wide IQ needs the channelizer's bins".into(),
                    }];
                };
                // from the live settings: a change to `trusted` counts at once
                let exempt = wide_exempt(&self.sh.live.borrow().limits, self.ip, self.unlimited);
                let Some(slot) = WideSlot::take(self.sh, self.ip, exempt) else {
                    return vec![ServerMsg::Error {
                        msg: "your address has a wide IQ stream already".into(),
                    }];
                };
                match crate::wideiq::start(
                    tap,
                    hz.unwrap_or(self.st.hz),
                    self.wide_out.clone(),
                    bits == Some(16),
                    timestamps == Some(true),
                ) {
                    Ok(w) => {
                        self.wide = Some((w, slot));
                        vec![]
                    }
                    Err(msg) => vec![ServerMsg::Error { msg }],
                }
            }
            ClientMsg::Name { name } => {
                self.st.name = Name::new(&name).as_str().into();
                self.publish();
                vec![st(self)]
            }
            ClientMsg::Spots { on: false } => {
                self.spots = None;
                vec![]
            }
            ClientMsg::Spots { on: true } => {
                let Some(sk) = &self.sh.skim else {
                    return vec![ServerMsg::Spots { spots: vec![] }];
                };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64();
                let (old, rx) = sk.bus.follow(now - SPOTS_BACK_S);
                self.spots = Some(rx);
                let skip = old.len().saturating_sub(SPOTS_FIRST);
                vec![ServerMsg::Spots {
                    spots: old[skip..].iter().map(|s| (&**s).into()).collect(),
                }]
            }
        }
    }

    /// Spots that came since the last call.
    fn new_spots(&mut self) -> Vec<proto::SpotMsg> {
        use tokio::sync::broadcast::error::TryRecvError;
        let mut v = vec![];
        let Some(rx) = &mut self.spots else { return v };
        loop {
            match rx.try_recv() {
                Ok(s) => v.push((&*s).into()),
                Err(TryRecvError::Lagged(_)) => {}
                Err(_) => return v,
            }
        }
    }
}

/// Serve one WebSocket session; `role` is the client's login.
pub async fn run(
    mut ws: WebSocket,
    sh: Arc<Shared>,
    peer: std::net::SocketAddr,
    role: Option<crate::auth::Role>,
    // the API token's name, and whether the limits spare it
    token: Option<(String, bool)>,
) {
    use crate::auth::Role;
    let class = match role {
        Some(Role::Admin) => Class::Admin,
        Some(Role::Listener) => Class::Web,
        // no login: an open receiver, or a guest on one with a password
        _ if sh.live.borrow().auth.listener_hash.is_none() => Class::Web,
        _ => Class::Guest,
    };
    let unlimited = class == Class::Admin || token.as_ref().is_some_and(|t| t.1);
    let mut adm = match Admission::new(&sh, peer.ip(), unlimited) {
        Ok(a) => a,
        Err(why) => {
            let _ = send_json(&mut ws, &ServerMsg::Busy { msg: why.msg() }).await;
            close(&mut ws, 1013, Utf8Bytes::from_static("busy")).await;
            return;
        }
    };
    let id = adm.id;

    let hz = sh.default_hz();
    // the amateur convention: LSB below 10 MHz
    let mode = if hz < 10e6 { Mode::Lsb } else { Mode::Usb };
    let defaults = AudioSpec::new(mode.into());
    let mut st = State {
        hz,
        mode,
        lo: defaults.lo_hz,
        hi: defaults.hi_hz,
        pitch: defaults.pitch_hz,
        agc: true,
        gain_db: 100.0,
        agc_speed: Default::default(),
        agc_hang_ms: crate::proto::AGC_HANG_MS_DEFAULT,
        agc_decay_db_s: crate::proto::AGC_DECAY_DB_S_DEFAULT,
        nb: 0.0,
        nr: 0.0,
        notch: false,
        squelch: false,
        squelch_db: -100.0,
        audio_rate: AUDIO_RATE,
        codec: "pcm16".into(),
        wf: sh.start_view(hz),
        share: sh.live.borrow().limits.share_default,
        listen: None,
        name: String::new(),
        timestamps: false,
    };
    let spec = audio_spec(&st);
    sync_state(&mut st, &spec);
    let lease = sh
        .channels
        .acquire(class, &format!("{} {}", class.name(), peer.ip()), st.hz);

    // DSP: the channel (audio, narrow waterfalls) on the pool; wider
    // waterfalls from the shared hardware views
    let (audio_tx, mut audio_rx) = tokio::sync::mpsc::channel(32);
    let (wf_tx, mut wf_rx) = tokio::sync::mpsc::channel(16);
    let (wide_tx, mut wide_rx) = tokio::sync::mpsc::channel(64);
    let wide_drops = Arc::new(AtomicU64::new(0));
    let audio_drops = Arc::new(AtomicU64::new(0));
    let wf_drops = Arc::new(AtomicU64::new(0));
    let sink = WfSink::new(Out {
        tx: wf_tx,
        drops: wf_drops.clone(),
        total: Some(&crate::metrics::WEB.wf),
    });
    let (audio_cmd, audio_cmd_rx) = crossbeam_channel::unbounded();
    let job = AudioJob::new(
        lease.channel(),
        sh.radio.rx_rate,
        if sh.waterfalls.bins_mode() {
            Droop::None // no CIC before the chain
        } else {
            Droop::Rx {
                adc_hz: sh.radio.adc_hz,
                r2: sh.rx_r2,
            }
        },
        spec,
        audio_cmd_rx,
        Out {
            tx: audio_tx,
            drops: audio_drops.clone(),
            total: Some(&crate::metrics::WEB.audio),
        },
        sink.clone(),
    )
    .with_tap(sh.waterfalls.tap().cloned())
    .with_clock(sh.status.clone());
    let placed = sh.pool.add(Box::new(job));
    // the worker's losses count from here
    let rx_lost0 = placed.rx_dropped.load(Ordering::Relaxed);
    let me = sh.users.join(
        id,
        UserPub {
            name: Name::default(),
            hz: st.hz,
            mode: st.mode,
            channel: lease.channel(),
            share: st.share,
        },
    );
    let kick = Arc::new(tokio::sync::Notify::new());
    let listen_pub = Arc::new(AtomicU64::new(0));
    sh.admin.sessions.lock().unwrap().insert(
        id,
        crate::admin::Entry {
            ip: peer.ip(),
            class,
            since: std::time::SystemTime::now(),
            lease: lease.id(),
            kick: kick.clone(),
            listen: listen_pub.clone(),
            audio_drops: audio_drops.clone(),
            wf_drops: wf_drops.clone(),
            token: token.map(|t| t.0),
        },
    );
    let mut s = Session {
        sh: &sh,
        id,
        own_hz: st.hz,
        st,
        lease,
        follow: None,
        me,
        audio: audio_cmd,
        sink,
        wide: None,
        wide_out: Out {
            tx: wide_tx,
            drops: wide_drops.clone(),
            total: None,
        },
        listen_pub,
        spots: None,
        ip: peer.ip(),
        unlimited,
    };
    s.route();

    if !send_json(&mut ws, &sh.hello(id, class)).await
        || !send_json(&mut ws, &ServerMsg::State(s.st.clone())).await
        || !send_json(&mut ws, &lease_msg(s.lease.state())).await
    {
        return;
    }

    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut ticks = 0u64;
    let mut users_sent: Option<Vec<UserMark>> = None;
    let mut skims_sent: Option<Vec<proto::SkimMark>> = None;
    let started = std::time::Instant::now();
    let mut last_input = started;
    let mut timeouts = std::mem::take(&mut adm.timeouts);
    let mut limit_tick = tokio::time::interval((sh.limit_unit / 4).min(Duration::from_secs(1)));
    'session: loop {
        // the request the replies answer (its `id`)
        let mut reply_to = None;
        let replies = tokio::select! {
            m = ws.recv() => {
                let Some(Ok(m)) = m else { break };
                let text = match m {
                    Message::Text(t) => t,
                    Message::Close(_) => break,
                    _ => continue,
                };
                let (id, m) = proto::parse_client(&text);
                reply_to = id;
                match m {
                    Ok(ClientMsg::Hello { proto: p, .. })
                        if !(proto::PROTO_MIN..=proto::PROTO).contains(&p) =>
                    {
                        let msg = format!(
                            "protocol {p} not supported (server: {}-{})",
                            proto::PROTO_MIN,
                            proto::PROTO
                        );
                        let _ = send_reply(&mut ws, &ServerMsg::Error { msg }, reply_to.as_ref()).await;
                        close(&mut ws, CLOSE_PROTO, Utf8Bytes::from_static("protocol not supported")).await;
                        break;
                    }
                    Ok(m) => {
                        // the client's own pings aren't activity
                        if !matches!(m, ClientMsg::Ping { .. } | ClientMsg::Hello { .. }) {
                            last_input = std::time::Instant::now();
                            timeouts.input();
                        }
                        s.handle(m)
                    }
                    Err(msg) => vec![ServerMsg::Error { msg }],
                }
            }
            l = s.lease.changed() => {
                s.publish();
                if s.follow.is_none() {
                    s.route();
                }
                let mut r = vec![lease_msg(l)];
                // wide IQ goes with the receiver
                if s.lease.channel().is_none() && s.wide.take().is_some() {
                    r.push(ServerMsg::Error {
                        msg: "wide IQ stopped: the receiver was taken".into(),
                    });
                }
                r
            }
            p = followed(&mut s.follow) => {
                let mut r = vec![];
                if let Some(msg) = s.on_followed(p) {
                    r.push(ServerMsg::Error { msg });
                }
                r.push(ServerMsg::State(s.st.clone()));
                r
            }
            _ = limit_tick.tick(), if !unlimited => {
                let l = sh.live.borrow().limits.clone();
                match timeouts.check(&l, sh.limit_unit, started.elapsed(), last_input.elapsed()) {
                    Some(Timeout::Warn(msg)) => vec![ServerMsg::Error { msg }],
                    Some(Timeout::End(code, msg)) => {
                        let _ = send_json(&mut ws, &ServerMsg::Error { msg: msg.clone() }).await;
                        close(&mut ws, code, msg.into()).await;
                        break;
                    }
                    None => continue,
                }
            }
            _ = kick.notified() => {
                kick.notify_one();
                break;
            }
            // frames: a client that stops reading ends within the send
            // timeout, a kick at once
            Some(f) = audio_rx.recv() => {
                if !crate::ws_send_frames(&mut ws, f, &mut audio_rx, &kick).await {
                    break;
                }
                continue;
            }
            Some(f) = wf_rx.recv() => {
                if !crate::ws_send_or_kick(&mut ws, Message::Binary(f.into()), &kick).await {
                    break;
                }
                continue;
            }
            Some(f) = wide_rx.recv() => {
                if !crate::ws_send_or_kick(&mut ws, Message::Binary(f.into()), &kick).await {
                    break;
                }
                continue;
            }
            _ = tick.tick() => {
                let hw = &sh.status;
                let sys = crate::sysstat::current();
                let mut r = vec![ServerMsg::Status {
                    adc_overloads: hw.overload_blocks.load(Ordering::Relaxed),
                    clock_ppm: hw.clock_ppb.load(Ordering::Relaxed) as f64 / 1e3,
                    audio_drops: audio_drops.load(Ordering::Relaxed)
                        + placed.rx_dropped.load(Ordering::Relaxed).saturating_sub(rx_lost0),
                    wf_drops: wf_drops.load(Ordering::Relaxed),
                    hw_rate_ok: hw.rx_rate_ok.load(Ordering::Relaxed),
                    cpu: sys.cpu.map(|c| f64::from(c).round()),
                    temp_c: sys.temp_c.map(|t| (f64::from(t) * 10.0).round() / 10.0),
                    rf_atten_db: Some(hw.atten_db()).filter(|&d| d > 0.0),
                }];
                let users = sh.users.marks(id);
                if users_sent.as_ref() != Some(&users) {
                    users_sent = Some(users.clone());
                    r.push(ServerMsg::Users { users });
                }
                let skimmers: Vec<proto::SkimMark> = sh
                    .skim
                    .as_ref()
                    .and_then(|k| k.skimmers.as_ref())
                    .map(|k| k.bands().iter().map(|b| b.as_ref().into()).collect())
                    .unwrap_or_default();
                if skims_sent.as_ref() != Some(&skimmers) {
                    skims_sent = Some(skimmers.clone());
                    r.push(ServerMsg::Skimmers { skimmers });
                }
                let spots = s.new_spots();
                if !spots.is_empty() {
                    r.push(ServerMsg::Spots { spots });
                }
                ticks += 1;
                if s.st.timestamps && ticks.is_multiple_of(10) {
                    r.push(sh.timebase_msg());
                }
                r
            }
        };
        for r in &replies {
            let text = proto::server_text(r, reply_to.as_ref());
            if !crate::ws_send_or_kick(&mut ws, Message::Text(text.into()), &kick).await {
                break 'session;
            }
        }
    }
    // kicked, maybe amid a send: told why, if the client reads at all
    let kicked = tokio::time::timeout(Duration::ZERO, kick.notified()).await;
    if kicked.is_ok() {
        let bye = async {
            let msg = "disconnected by the admin".into();
            let _ = send_json(&mut ws, &ServerMsg::Error { msg }).await;
            close(&mut ws, 1008, Utf8Bytes::from_static("kicked")).await;
        };
        let _ = tokio::time::timeout(Duration::from_secs(1), bye).await;
    }
    // dropping the command sender ends the audio job; the admission
    // takes the session off its waterfall view and the users list
}

/// A waterfall request the receiver can do, its view inside the range.
fn clamp_view(r: &RadioInfo, w: WfReq) -> WfReq {
    let mut decim = r.wf_decim_min;
    while decim < r.wf_decim_max && decim < w.decim {
        decim *= 2;
    }
    // the view's edges stay inside the range, not just its centre
    let half = r.adc_hz / (decim as f64) / 2.0;
    let center_hz = if 2.0 * half >= r.rf_hi - r.rf_lo || !w.center_hz.is_finite() {
        (r.rf_lo + r.rf_hi) / 2.0
    } else {
        w.center_hz.clamp(r.rf_lo + half, r.rf_hi - half)
    };
    WfReq {
        center_hz,
        decim,
        bins: w.bins.clamp(256, BINS_MAX).next_power_of_two(),
        fps: if w.fps.is_finite() {
            w.fps.clamp(1.0, FPS_MAX)
        } else {
            20.0
        },
        pack: w.pack,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_limit_exemptions() {
        let l = web888_config::Limits {
            trusted: vec![
                "192.168.1.0/24".parse().unwrap(),
                "2001:db8::/32".parse().unwrap(),
            ],
            ..Default::default()
        };
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(wide_exempt(&l, ip("192.168.1.20"), false));
        assert!(wide_exempt(&l, ip("2001:db8::5"), false));
        assert!(!wide_exempt(&l, ip("198.51.100.1"), false));
        assert!(wide_exempt(&l, ip("198.51.100.1"), true));
    }

    #[test]
    fn the_left_line() {
        let ip: IpAddr = "192.0.2.7".parse().unwrap();
        let user = UserPub {
            name: Name::default(),
            hz: 7_074_000.0,
            mode: Mode::Usb,
            channel: Some(0),
            share: false,
        };
        let entry = crate::admin::Entry {
            ip,
            class: Class::Web,
            since: std::time::SystemTime::now(),
            lease: Default::default(),
            kick: Arc::default(),
            listen: Arc::default(),
            audio_drops: Arc::new(AtomicU64::new(12)),
            wf_drops: Arc::new(AtomicU64::new(3)),
            token: Some("monitor".into()),
        };
        let d = Duration::from_secs(3723);
        assert_eq!(
            left_line(5, ip, false, d, Some(user), Some(entry)),
            "5: 192.0.2.7 left after 1:02:03 (web, token monitor), \
             7074.000 kHz usb, dropped 12 audio and 3 waterfall frames"
        );
        assert_eq!(
            left_line(6, ip, true, Duration::from_secs(9), None, None),
            "6: 192.0.2.7 left after 0:00:09 (kiwi)"
        );
    }

    #[test]
    fn views_stay_inside_the_range() {
        let r = RadioInfo {
            backend: "zynqsdr".into(),
            variant: "hf".into(),
            adc_hz: 122_880_000.0,
            rx_rate: 12_000.0,
            rf_lo: 0.0,
            rf_hi: 61_440_000.0,
            wf_decim_min: 2,
            wf_decim_max: 8192,
            freq_offset_hz: 0.0,
        };
        let w = |center_hz, decim| WfReq {
            center_hz,
            decim,
            bins: 1024,
            fps: 20.0,
            pack: false,
        };
        // 480 kHz span: its edges, not its centre, stop at 0 and 61.44 MHz
        assert_eq!(clamp_view(&r, w(100_000.0, 256)).center_hz, 240_000.0);
        assert_eq!(clamp_view(&r, w(-5e6, 256)).center_hz, 240_000.0);
        assert_eq!(clamp_view(&r, w(61.4e6, 256)).center_hz, 61_200_000.0);
        assert_eq!(clamp_view(&r, w(7.1e6, 256)).center_hz, 7_100_000.0);
        // the full span sits in the middle
        assert_eq!(clamp_view(&r, w(1e6, 2)).center_hz, 30_720_000.0);
    }

    #[test]
    fn limits_warn_a_minute_ahead_then_end() {
        let m = Duration::from_secs(60);
        let mut l = web888_config::Limits::default();
        let mut t = Timeouts::default();
        assert_eq!(t.check(&l, m, m * 1000, m * 1000), None, "no limits");
        l.session_minutes = 10;
        l.idle_minutes = 3;
        assert_eq!(t.check(&l, m, m * 5, m), None);
        assert!(matches!(t.check(&l, m, m * 9, m), Some(Timeout::Warn(_))));
        assert_eq!(t.check(&l, m, m * 9, m), None, "warned once");
        assert!(matches!(
            t.check(&l, m, m * 10, m),
            Some(Timeout::End(CLOSE_TIME_LIMIT, _))
        ));
        // idle: warned, input resets the warning, then the end
        let mut t = Timeouts::default();
        l.session_minutes = 0;
        assert!(matches!(t.check(&l, m, m, m * 2), Some(Timeout::Warn(_))));
        t.input();
        assert_eq!(t.check(&l, m, m, m), None);
        assert!(matches!(t.check(&l, m, m, m * 2), Some(Timeout::Warn(_))));
        assert!(matches!(
            t.check(&l, m, m, m * 3),
            Some(Timeout::End(CLOSE_IDLE, _))
        ));
        // a one-minute limit: no warning, just the end
        let mut t = Timeouts::default();
        l.idle_minutes = 1;
        assert_eq!(t.check(&l, m, m, m / 2), None);
    }

    #[test]
    fn a_session_over_midnight_counts_from_midnight() {
        let (day, s) = (20_000u64, Duration::from_secs);
        let at = |secs| s(day * 86_400 + secs);
        // two hours until 01:00: one of them today
        assert_eq!(today(s(7200), at(3600)), (s(3600), day));
        assert_eq!(today(s(7200), at(43_200)), (s(7200), day));
    }
}
