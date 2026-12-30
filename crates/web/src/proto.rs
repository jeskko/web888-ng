// SPDX-License-Identifier: GPL-3.0-or-later
//! WebSocket protocol, version 3 (the reference for programs is
//! `doc/api.md`; the history in `doc/m2-web-ui.md` §4,
//! `doc/m3-multi-user.md` §8 and `doc/m4-skimmers.md` §5):
//! JSON control in text frames, audio and waterfall data in binary frames
//! (little endian). Version 3 adds `features` to the server's hello and
//! request ids (`id`, [`parse_client`]); version 2 clients are still
//! served.
//! The TypeScript mirror is `ui/src/proto.ts`; `tests/proto/*.json` holds
//! fixtures both sides check against.

use serde::{Deserialize, Serialize};

pub const PROTO: u32 = 3;
/// The oldest protocol a client may speak.
pub const PROTO_MIN: u32 = 2;

/// Longest request id (`id`) a client may send, in characters.
pub const ID_MAX: usize = 64;

/// A client message and its request id: the id (a string of at most
/// [`ID_MAX`] characters, or a number) goes back in the replies to it.
/// The id is taken even when the message is bad, so the error can carry
/// it.
pub fn parse_client(text: &str) -> (Option<serde_json::Value>, Result<ClientMsg, String>) {
    let mut v: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return (None, Err(format!("bad message: {e}"))),
    };
    let id = v.as_object_mut().and_then(|o| o.remove("id"));
    let id = match id {
        None => None,
        Some(serde_json::Value::String(s)) if s.chars().count() <= ID_MAX => {
            Some(serde_json::Value::String(s))
        }
        Some(n @ serde_json::Value::Number(_)) => Some(n),
        Some(_) => {
            return (
                None,
                Err(format!(
                    "bad message: id must be a number or a string of at most {ID_MAX} characters"
                )),
            );
        }
    };
    let m = serde_json::from_value(v).map_err(|e| format!("bad message: {e}"));
    (id, m)
}

/// A server message as JSON text, with the request id it answers.
pub fn server_text(m: &ServerMsg, id: Option<&serde_json::Value>) -> String {
    match id {
        None => serde_json::to_string(m).expect("serialisable"),
        Some(id) => {
            let mut v = serde_json::to_value(m).expect("serialisable");
            if let Some(o) = v.as_object_mut() {
                o.insert("id".into(), id.clone());
            }
            v.to_string()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Usb,
    Lsb,
    Cw,
    Am,
    /// Synchronous AM: both sidebands, lower, upper, stereo (lower left).
    Sam,
    Sal,
    Sar,
    Sas,
    /// The channel's I/Q, stereo (Kiwi protocol clients).
    Iq,
    /// Narrow-band FM (VHF voice).
    Nbfm,
}

impl Mode {
    /// AM, envelope or synchronous.
    pub fn is_am(self) -> bool {
        web888_dsp::audio::Mode::from(self).is_am()
    }
}

impl From<Mode> for web888_dsp::audio::Mode {
    fn from(m: Mode) -> Self {
        use web888_dsp::audio::Mode as M;
        match m {
            Mode::Usb => M::Usb,
            Mode::Lsb => M::Lsb,
            Mode::Cw => M::Cw,
            Mode::Am => M::Am,
            Mode::Sam => M::Sam,
            Mode::Sal => M::Sal,
            Mode::Sar => M::Sar,
            Mode::Sas => M::Sas,
            Mode::Iq => M::Iq,
            Mode::Nbfm => M::Nbfm,
        }
    }
}

/// Client to server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClientMsg {
    Hello {
        proto: u32,
        #[serde(default)]
        codecs: Vec<String>,
    },
    /// Dial frequency (the carrier).
    Tune {
        hz: f64,
    },
    /// Mode and passband relative to the dial; missing values take the
    /// mode's defaults.
    Mode {
        mode: Mode,
        lo: Option<f64>,
        hi: Option<f64>,
        pitch: Option<f64>,
    },
    /// AGC on/off; `gain_db` is the fixed gain without AGC, the maximum
    /// gain with it. Noise blanker threshold and noise reduction strength
    /// (0: off), squelch on/off and threshold (channel dBFS).
    Audio {
        agc: Option<bool>,
        gain_db: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agc_speed: Option<AgcSpeed>,
        /// With `agc_speed` "custom": the hang time (ms, 0-5000) and the
        /// gain's recovery after it (dB/s, 1-200).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agc_hang_ms: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agc_decay_db_s: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nb: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nr: Option<f32>,
        /// Automatic notch (steady carriers out) on/off.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notch: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        squelch: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        squelch_db: Option<f32>,
        /// Audio sample rate: 12000 (default) or 24000 (wider passbands;
        /// where the RX rate allows, see `Hello::audio_rates`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audio_rate: Option<f64>,
        /// How the audio is sent: "pcm16" (default), "mulaw" or "opus"
        /// (`Hello::codecs`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codec: Option<String>,
        /// Audio frames carry the UTC of their first sample at the
        /// antenna (`FLAG_TIME`), and `timebase` messages come
        /// (`doc/api.md` §8.5).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamps: Option<bool>,
    },
    Wf(WfReq),
    Ping {
        t: f64,
    },
    /// Show my frequency to others and let them listen along (default
    /// on), or not.
    Share {
        on: bool,
    },
    /// Listen along to another user's receiver (while waiting for one's
    /// own), or stop (`user: null`).
    Listen {
        user: Option<u64>,
    },
    /// Send the skimmers' spots: the recent ones, then new ones as they
    /// come (or stop).
    Spots {
        on: bool,
    },
    /// The user's callsign or nickname, shown to others (at most 8
    /// characters; "" for none).
    Name {
        name: String,
    },
    /// Wide IQ (`wideiq`): the channelizer bin nearest `hz` (default: the
    /// dial) as binary `KIND_IQ` frames, or stop. `bits`: 8 (default) or 16
    /// (recording). `timestamps`: each frame carries its first sample's
    /// UTC (`FLAG_TIME`, protocol 3).
    Wide {
        on: bool,
        #[serde(default)]
        hz: Option<f64>,
        #[serde(default)]
        bits: Option<u8>,
        #[serde(default)]
        timestamps: Option<bool>,
    },
}

/// AGC recovery speed: a preset, or `Custom` (the state's
/// `agc_hang_ms` and `agc_decay_db_s`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgcSpeed {
    Fast,
    #[default]
    Medium,
    Slow,
    Custom,
}

impl AgcSpeed {
    /// The preset's speed; `None` for `Custom`.
    pub fn preset(self) -> Option<web888_dsp::agc::AgcSpeed> {
        use web888_dsp::agc::AgcSpeed as S;
        match self {
            AgcSpeed::Fast => Some(S::Fast),
            AgcSpeed::Medium => Some(S::Medium),
            AgcSpeed::Slow => Some(S::Slow),
            AgcSpeed::Custom => None,
        }
    }
}

/// Custom AGC hang time's range (ms) and default (medium's).
pub const AGC_HANG_MS: (f32, f32) = (0.0, 5000.0);
pub const AGC_HANG_MS_DEFAULT: f32 = 300.0;
/// Custom AGC decay's range (dB/s) and default (medium's).
pub const AGC_DECAY_DB_S: (f32, f32) = (1.0, 200.0);
pub const AGC_DECAY_DB_S_DEFAULT: f32 = 20.0;

fn default_agc_hang_ms() -> f32 {
    AGC_HANG_MS_DEFAULT
}

fn default_agc_decay_db_s() -> f32 {
    AGC_DECAY_DB_S_DEFAULT
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WfReq {
    pub center_hz: f64,
    pub decim: u16,
    pub bins: usize,
    pub fps: f64,
    /// Lines packed (`wfpack`: Rice-coded differences, `FLAG_PACKED`)
    /// where that makes them smaller.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pack: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RadioInfo {
    pub backend: String,
    pub variant: String,
    pub adc_hz: f64,
    pub rx_rate: f64,
    pub rf_lo: f64,
    pub rf_hi: f64,
    pub wf_decim_min: u16,
    pub wf_decim_max: u16,
    /// A converter's offset (Hz): the frequencies to show are these plus
    /// it (`[radio] freq_offset_hz`); absent: 0.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub freq_offset_hz: f64,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub bins_max: usize,
    pub fps_max: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub hz: f64,
    pub mode: Mode,
    pub lo: f64,
    pub hi: f64,
    pub pitch: f64,
    pub agc: bool,
    pub gain_db: f32,
    pub agc_speed: AgcSpeed,
    /// The custom AGC speed's hang time (ms) and decay (dB/s).
    #[serde(default = "default_agc_hang_ms")]
    pub agc_hang_ms: f32,
    #[serde(default = "default_agc_decay_db_s")]
    pub agc_decay_db_s: f32,
    /// Noise blanker threshold (impulse / mean level); 0: off.
    pub nb: f32,
    /// Noise reduction strength 0..1; 0: off.
    pub nr: f32,
    /// Automatic notch.
    #[serde(default)]
    pub notch: bool,
    pub squelch: bool,
    /// Squelch threshold, channel power (dBFS).
    pub squelch_db: f32,
    /// Audio sample rate (the passband's edges within 5/12 of it).
    #[serde(default = "default_audio_rate")]
    pub audio_rate: f64,
    /// How the audio is sent.
    #[serde(default = "default_codec")]
    pub codec: String,
    pub wf: WfReq,
    /// Others see this user's frequency and may listen along.
    pub share: bool,
    /// The user listened along to (the dial follows theirs).
    pub listen: Option<u64>,
    /// Callsign or nickname, as others see it.
    #[serde(default)]
    pub name: String,
    /// Audio frames carry their time (`FLAG_TIME`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timestamps: bool,
}

fn default_codec() -> String {
    "pcm16".into()
}

fn default_audio_rate() -> f64 {
    web888_dsp::audio::AUDIO_RATE
}

/// Another user: in the user list, and (sharing, with a receiver) a
/// marker on the scale.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UserMark {
    pub id: u64,
    /// Callsign or nickname ("": none given).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Dial and mode, when they share them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// They have a receiver (else they wait for one).
    #[serde(default = "yes")]
    pub rx: bool,
}

fn yes() -> bool {
    true
}

/// A skimmer (background decoder) on the scale: the audio range it
/// decodes, absolute Hz.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkimMark {
    /// "FT8", "FT4", "FT2", "WSPR", "JS8", "LQ8", "VARA", "PACKET",
    /// "PACTOR".
    pub mode: String,
    pub dial: f64,
    pub lo: f64,
    pub hi: f64,
    /// It has a channel (else it waits for one).
    pub on: bool,
}

impl From<&web888_skim::Band> for SkimMark {
    fn from(b: &web888_skim::Band) -> Self {
        use web888_config::SkimMode;
        // the decoders' search ranges above the dial
        let (mode, lo, hi) = match b.cfg.mode {
            SkimMode::Ft8 => ("FT8", 200.0, 3000.0),
            SkimMode::Ft4 => ("FT4", 200.0, 3000.0),
            SkimMode::Ft2 => ("FT2", 200.0, 3000.0),
            SkimMode::Wspr => ("WSPR", 1390.0, 1610.0),
            SkimMode::Js8 => ("JS8", 100.0, 3000.0),
            SkimMode::Lq8 => ("LQ8", 200.0, 3000.0),
            SkimMode::Vara => ("VARA", 1200.0, 1800.0),
            SkimMode::Packet => ("PACKET", 1000.0, 2400.0),
            SkimMode::Pactor => ("PACTOR", 300.0, 2700.0),
        };
        SkimMark {
            mode: mode.into(),
            dial: b.cfg.dial,
            lo: b.cfg.dial + lo,
            hi: b.cfg.dial + hi,
            on: b.status.granted.load(std::sync::atomic::Ordering::Relaxed),
        }
    }
}

/// A decoded transmission from a skimmer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpotMsg {
    /// Slot start, UTC seconds.
    pub t: f64,
    pub mode: String,
    /// "40m", or "" outside the amateur bands.
    pub band: String,
    /// The skimmer's dial (USB).
    pub dial: f64,
    /// RF frequency of the signal (its lowest tone).
    pub hz: f64,
    pub snr: f32,
    pub dt: f32,
    pub msg: String,
    /// The sender and its locator, when the message says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid: Option<String>,
    /// WSPR: drift (Hz) and transmitter power (dBm).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dbm: Option<i32>,
    /// Possibly a false decode: shown once its call is heard again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncertain: bool,
}

impl From<&web888_skim::Spot> for SpotMsg {
    fn from(s: &web888_skim::Spot) -> Self {
        SpotMsg {
            t: s.time,
            mode: s.mode.into(),
            band: web888_skim::spot::band_name(s.dial_hz).into(),
            dial: s.dial_hz,
            hz: s.freq_hz.round(),
            snr: s.snr_db.round(),
            dt: (s.dt_s * 10.0).round() / 10.0,
            msg: s.message.clone(),
            call: s.sender.clone(),
            grid: s.grid.clone(),
            drift: s.drift,
            dbm: s.dbm,
            uncertain: s.uncertain,
        }
    }
}

/// Server to client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ServerMsg {
    Hello {
        proto: u32,
        server: String,
        codec: String,
        /// The default audio rate.
        audio_rate: f64,
        /// The audio rates a session can choose (`Audio::audio_rate`).
        #[serde(default)]
        audio_rates: Vec<f64>,
        /// The codecs a session can choose (`Audio::codec`).
        #[serde(default)]
        codecs: Vec<String>,
        radio: RadioInfo,
        limits: Limits,
        /// This session's id (as others see it in `users`).
        session: u64,
        class: String,
        /// The server runs skimmers (spots can be asked for).
        #[serde(default)]
        spots: bool,
        /// Wide IQ can be asked for (a channelizer's bins).
        #[serde(default)]
        wide: bool,
        /// What this server can do (`doc/api.md` §8.1): a client checks
        /// a feature before using it. Absent from version 2 servers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
    },
    State(State),
    /// The session's receiver: granted, or waiting at `position` (1 =
    /// next) in the queue.
    Lease {
        granted: bool,
        position: usize,
    },
    /// Other users who share their frequency (changes only).
    Users {
        users: Vec<UserMark>,
    },
    /// The skimmers running (changes only).
    Skimmers {
        skimmers: Vec<SkimMark>,
    },
    /// Spots, oldest first: the recent ones after a `spots` request, then
    /// each new batch.
    Spots {
        spots: Vec<SpotMsg>,
    },
    Status {
        adc_overloads: u64,
        clock_ppm: f64,
        audio_drops: u64,
        wf_drops: u64,
        hw_rate_ok: bool,
        /// The device's CPU load (percent of all cores) and temperature.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cpu: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        temp_c: Option<f64>,
        /// The RF attenuator (dB), when it is in: every listener's
        /// signals are this much weaker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rf_atten_db: Option<f32>,
    },
    Pong {
        t: f64,
    },
    /// What the receiver's clock is worth (`doc/api.md` §8.5): with
    /// `timestamps` on, at first and every 10 s.
    Timebase {
        /// "ntp", "holdover", "none" (later "timecode", "gps").
        source: String,
        /// One standard uncertainty of the timestamps (s); absent: none
        /// to speak of (`source` "none").
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uncertainty: Option<f64>,
        /// The RX stream's rate against the host clock, ppm (the ADC
        /// clock's error when the host clock is good).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        adc_ppm: Option<f64>,
    },
    Busy {
        msg: String,
    },
    Error {
        msg: String,
    },
}

pub const KIND_AUDIO: u8 = 1;
pub const KIND_WF: u8 = 2;
pub const FLAG_OVERLOAD: u8 = 1;
/// Audio: samples were lost before this frame.
pub const FLAG_GAP: u8 = 2;
/// Audio: two channels, interleaved (left first; the count is of samples,
/// both channels').
pub const FLAG_STEREO: u8 = 4;
/// Audio: the payload is G.711 mu-law, a byte a sample (`codec`).
pub const FLAG_MULAW: u8 = 8;
/// Audio: the payload is one Opus packet (20 ms) decoding to the count's
/// samples (`codec`).
pub const FLAG_OPUS: u8 = 16;
/// Audio: an f64 follows the header (offset 16): the UTC (s) of the
/// frame's first sample at the antenna; the payload starts at 24.
pub const FLAG_TIME: u8 = 32;
/// Waterfall: first line of a new tuning/zoom.
pub const FLAG_NEW_GEN: u8 = 2;
/// Waterfall: no new samples since the previous line (it repeats the
/// newest ones: a time-shared view, or a narrow span).
pub const FLAG_STALE: u8 = 4;
/// Waterfall: the levels are packed (`wfpack`); the count is the bins'.
pub const FLAG_PACKED: u8 = 8;

pub const AUDIO_HEADER: usize = 16;
pub const WF_HEADER: usize = 40;

/// Audio frame: header + PCM16, mono or (`FLAG_STEREO`) interleaved.
pub fn audio_frame(flags: u8, seq: u32, rate: u32, rssi_db: f32, pcm: &[f32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(AUDIO_HEADER + 2 * pcm.len());
    b.push(KIND_AUDIO);
    b.push(flags);
    b.extend_from_slice(&(pcm.len() as u16).to_le_bytes());
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&rssi_db.to_le_bytes());
    for &s in pcm {
        let v = web888_dsp::pcm16(s);
        b.extend_from_slice(&v.to_le_bytes());
    }
    b
}

/// An audio frame with its first sample's UTC (`FLAG_TIME`: an f64 at
/// offset 16, the payload after it).
pub fn timed(mut f: Vec<u8>, utc: f64) -> Vec<u8> {
    f[1] |= FLAG_TIME;
    f.splice(AUDIO_HEADER..AUDIO_HEADER, utc.to_le_bytes());
    f
}

/// Waterfall line frame: header + u8 levels (`db0 + v * db_step`).
#[allow(clippy::too_many_arguments)]
pub fn wf_frame(
    flags: u8,
    seq: u32,
    first_hz: f64,
    bin_hz: f64,
    db0: f32,
    db_step: f32,
    time_ms: f64,
    levels: &[u8],
) -> Vec<u8> {
    wf_frame_payload(
        flags,
        seq,
        first_hz,
        bin_hz,
        db0,
        db_step,
        time_ms,
        levels.len(),
        levels,
    )
}

/// A waterfall frame of `bins` levels carried as `payload` (the levels,
/// or with `FLAG_PACKED` packed).
#[allow(clippy::too_many_arguments)]
pub fn wf_frame_payload(
    flags: u8,
    seq: u32,
    first_hz: f64,
    bin_hz: f64,
    db0: f32,
    db_step: f32,
    time_ms: f64,
    bins: usize,
    payload: &[u8],
) -> Vec<u8> {
    let levels = payload;
    let mut b = Vec::with_capacity(WF_HEADER + levels.len());
    b.push(KIND_WF);
    b.push(flags);
    b.extend_from_slice(&(bins as u16).to_le_bytes());
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(&first_hz.to_le_bytes());
    b.extend_from_slice(&bin_hz.to_le_bytes());
    b.extend_from_slice(&db0.to_le_bytes());
    b.extend_from_slice(&db_step.to_le_bytes());
    b.extend_from_slice(&time_ms.to_le_bytes());
    b.extend_from_slice(levels);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skimmer_marks() {
        let band = |mode, dial| web888_skim::Band {
            cfg: web888_config::Skimmer {
                mode,
                dial,
                ..Default::default()
            },
            label: String::new(),
            status: Default::default(),
            calls: Default::default(),
            offset_hz: 0.0,
        };
        let ft8 = band(web888_config::SkimMode::Ft8, 7_074_000.0);
        ft8.status
            .granted
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let m = ServerMsg::Skimmers {
            skimmers: vec![
                (&ft8).into(),
                (&band(web888_config::SkimMode::Wspr, 10_138_700.0)).into(),
            ],
        };
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"type":"skimmers","skimmers":[{"mode":"FT8","dial":7074000.0,"lo":7074200.0,"hi":7077000.0,"on":true},{"mode":"WSPR","dial":10138700.0,"lo":10140090.0,"hi":10140310.0,"on":false}]}"#
        );
    }

    #[test]
    fn request_ids_come_back() {
        let (id, m) = parse_client(r#"{"type":"tune","hz":7074000,"id":"a1"}"#);
        assert_eq!(id, Some(serde_json::json!("a1")));
        assert_eq!(m, Ok(ClientMsg::Tune { hz: 7_074_000.0 }));
        let (id, m) = parse_client(r#"{"type":"nope","id":7}"#);
        assert_eq!(id, Some(serde_json::json!(7)));
        assert!(m.is_err());
        // no id, a too long one, one of another type
        assert_eq!(parse_client(r#"{"type":"ping","t":1}"#).0, None);
        let long = format!(
            r#"{{"type":"ping","t":1,"id":"{}"}}"#,
            "x".repeat(ID_MAX + 1)
        );
        assert!(parse_client(&long).1.is_err());
        assert!(parse_client(r#"{"type":"ping","t":1,"id":{}}"#).1.is_err());
        assert!(parse_client("not json").1.is_err());

        let pong = ServerMsg::Pong { t: 1.0 };
        assert_eq!(server_text(&pong, None), r#"{"type":"pong","t":1.0}"#);
        let v: serde_json::Value =
            serde_json::from_str(&server_text(&pong, Some(&serde_json::json!("a1")))).unwrap();
        assert_eq!(v, serde_json::json!({"type": "pong", "t": 1.0, "id": "a1"}));
    }

    #[test]
    fn client_messages_parse() {
        let m: ClientMsg = serde_json::from_str(r#"{"type":"tune","hz":7074000}"#).unwrap();
        assert_eq!(m, ClientMsg::Tune { hz: 7_074_000.0 });
        let m: ClientMsg = serde_json::from_str(r#"{"type":"mode","mode":"cw"}"#).unwrap();
        assert_eq!(
            m,
            ClientMsg::Mode {
                mode: Mode::Cw,
                lo: None,
                hi: None,
                pitch: None
            }
        );
        let m: ClientMsg = serde_json::from_str(
            r#"{"type":"wf","center_hz":8.6e6,"decim":16,"bins":1024,"fps":20}"#,
        )
        .unwrap();
        assert!(matches!(m, ClientMsg::Wf(WfReq { decim: 16, .. })));
        assert!(serde_json::from_str::<ClientMsg>(r#"{"type":"nope"}"#).is_err());
    }

    #[test]
    fn frames_have_documented_layout() {
        let a = audio_frame(FLAG_GAP, 7, 12_000, -42.5, &[0.5, -1.0]);
        assert_eq!(a.len(), AUDIO_HEADER + 4);
        assert_eq!(&a[..4], &[1, 2, 2, 0]);
        assert_eq!(u32::from_le_bytes(a[4..8].try_into().unwrap()), 7);
        assert_eq!(u32::from_le_bytes(a[8..12].try_into().unwrap()), 12_000);
        assert_eq!(f32::from_le_bytes(a[12..16].try_into().unwrap()), -42.5);
        assert_eq!(i16::from_le_bytes([a[16], a[17]]), 16384);
        assert_eq!(i16::from_le_bytes([a[18], a[19]]), -32767);

        let w = wf_frame(FLAG_NEW_GEN, 3, 1e6, 7500.0, -160.0, 0.5, 1.5e12, &[0, 255]);
        assert_eq!(w.len(), WF_HEADER + 2);
        assert_eq!(&w[..4], &[2, 2, 2, 0]);
        assert_eq!(f64::from_le_bytes(w[8..16].try_into().unwrap()), 1e6);
        assert_eq!(f64::from_le_bytes(w[16..24].try_into().unwrap()), 7500.0);
        assert_eq!(f32::from_le_bytes(w[24..28].try_into().unwrap()), -160.0);
        assert_eq!(f64::from_le_bytes(w[32..40].try_into().unwrap()), 1.5e12);
        assert_eq!(&w[40..], &[0, 255]);
    }
}
