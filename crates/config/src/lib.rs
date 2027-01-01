// SPDX-License-Identifier: GPL-3.0-or-later
//! web888d configuration (`doc/m3-multi-user.md` §6).
//!
//! One TOML file; every `serve` option has a key here, and options given on
//! the command line override the file. A missing file means all defaults.
//! Saving is atomic (temp file, fsync, rename), so a power cut leaves the
//! old or the new file, never a torn one. [`Config::changes`] tells which
//! changed settings apply at once and which need a restart.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod lenient;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub const DEFAULT_PATH: &str = "/etc/web888d/web888d.toml";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// Simulated radio (real time).
    Sim,
    /// Kernel driver `/dev/zynqsdr` (stock or open).
    #[default]
    Zynqsdr,
    /// Wideband IQ from an SDR or a recording, channelized like the FPGA.
    Iq,
}

impl FromStr for Backend {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "sim" => Ok(Backend::Sim),
            "zynqsdr" => Ok(Backend::Zynqsdr),
            "iq" => Ok(Backend::Iq),
            _ => Err(format!("unknown backend {s:?} (sim, zynqsdr, iq)")),
        }
    }
}

/// The band the antenna input is used for (zynqsdr backend).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Band {
    /// 0..61.44 MHz at the 122.88 MHz ADC clock (the HF path).
    #[default]
    Hf,
    /// 98.304..147.456 MHz (airband, 2 m) by undersampling at a 98.304
    /// MHz ADC clock (the VHF path; the stock airband profile 0).
    Vhf,
}

impl FromStr for Band {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "hf" => Ok(Band::Hf),
            "vhf" => Ok(Band::Vhf),
            _ => Err(format!("unknown band {s:?} (hf, vhf)")),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The radio hardware (changes need a restart).
    pub radio: Radio,
    /// HPSDR Protocol 1 server (changes need a restart).
    pub hpsdr: Hpsdr,
    /// Web UI server.
    pub web: Web,
    /// Sessions and channel sharing (apply at once).
    pub limits: Limits,
    /// Password hashes (`web888d passwd`).
    pub auth: Auth,
    /// The station, as reported with spots (apply at once).
    pub station: Station,
    /// Background decoders (`doc/m4-skimmers.md`; apply at once).
    pub skimmer: Vec<Skimmer>,
    /// Where spots go (apply at once).
    pub report: Report,
    /// The skimmers' log (spots, band and upload events) to a syslog
    /// receiver (apply at once).
    pub syslog: Syslog,
    /// The same to an MQTT broker (apply at once).
    pub mqtt: Mqtt,
    /// Frequency labels and the band ribbon (apply at once).
    pub markers: Markers,
    /// Live DX spots from a Spothole server, as labels on the spectrum
    /// (apply at once).
    pub dxspots: DxSpots,
    /// The stations on the FreeDV Reporter, listed in the FreeDV panel
    /// (apply at once).
    pub freedv: FreedvReporter,
    /// Updates of the OS (web888-ng-os) from the admin page: the check for
    /// a new release and its install (apply at once).
    pub update: Update,
    /// KiwiSDR protocol clients: kiwirecorder, SuperSDR, ... (apply at
    /// once; `doc/m5-kiwi.md`).
    pub kiwi: Kiwi,
    /// The receiver's info page for listeners (apply at once).
    pub info: Info,
    /// HF propagation forecasts for listeners (apply at once).
    pub propagation: Propagation,
    /// LF time-code stations watched on the receiver (changes need a
    /// restart).
    pub timecode: Timecode,
    /// The system clock fed from the receiver's own time sources (the
    /// time-code stations) through chrony (changes need a restart, but
    /// for `serve_lan`).
    pub timesync: Timesync,
    /// The GPS receiver on the board: its reports, PPS to chrony, the
    /// locator from its fix (apply at once).
    pub gps: Gps,
    /// The board's EXT CLK connector: a clock out, or a 10 MHz reference
    /// in (zynqsdr; `out` applies at once, `in` needs a restart).
    pub ext_clk: ExtClk,
    /// What is kept of the ADC's overloads (apply at once).
    pub overload: Overload,
}

/// The ADC's overloads: each is in the log and on the Status page; this
/// is about its samples.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Overload {
    /// Keep the ADC's own samples around an overload (8.5 ms before and
    /// after it, all of 0-61 MHz) for the Status page to download: a WAV
    /// file of 4 MB, in memory (gone at a restart). One in 30 seconds at
    /// most. Needs the channelizer bitstream of 2026-12-24 or
    /// later.
    pub samples: bool,
    /// How many to keep (4 MB of memory each); the oldest goes first.
    #[schemars(range(min = 1, max = 20))]
    pub keep: u32,
}

impl Default for Overload {
    fn default() -> Self {
        Overload {
            samples: false,
            keep: 5,
        }
    }
}

/// What the EXT CLK connector does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExtClkMode {
    /// Nothing: the clock chip's output to it stays off.
    #[default]
    Off,
    /// A clock out (the Si5351's CLK2, a 3.3 V square wave) at `hz`.
    Out,
    /// A 10 MHz reference in: the ADC clock is made from it instead of
    /// the board's 24.576 MHz oscillator. Checked at start: if the clock
    /// chip can't lock to it (nothing connected), the board's oscillator
    /// is used and the log says so.
    In,
}

/// The EXT CLK connector (web888-ng-hw `docs/server-fpga-interface.md`
/// §9).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ExtClk {
    /// `off`, `out` (a clock out) or `in` (a 10 MHz reference in).
    pub mode: ExtClkMode,
    /// The clock out's frequency (Hz), 2.7 kHz to 150 MHz.
    pub hz: f64,
    /// The clock out's drive (mA): 2, 4, 6 or 8.
    pub drive_ma: u8,
    /// Keep the clock out on frequency against GPS: the board's
    /// oscillator's error, measured at each PPS, is taken out of it (to a
    /// few parts in 10^9 with the GPS steady; the last correction is held
    /// without GPS). The ADC clock itself is left alone.
    pub gps_correct: bool,
}

impl Default for ExtClk {
    fn default() -> Self {
        ExtClk {
            mode: ExtClkMode::Off,
            hz: 10_000_000.0,
            drive_ma: 8,
            gps_correct: true,
        }
    }
}

/// The board's GPS receiver (`doc/api.md` §8.6): web888d reads its NMEA
/// from the serial port and the PPS edges the kernel stamps
/// (`/dev/pps0`, pps-gpio), names each edge's second from the report
/// after it, and gives chrony the system clock's error at each edge
/// (`refclock SOCK` in chrony.conf; the OS image has it). Without an
/// antenna, or before the first fix, nothing goes to chrony. The ADC
/// clock's correction from the same PPS (the FPGA's counter) runs
/// regardless.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Gps {
    /// The receiver's serial port (empty: no GPS). The Web-888's is
    /// `/dev/ttyPS1`.
    pub device: String,
    /// Its speed (8N1). A receiver heard at 9600 baud at start is set to
    /// this one (CASIC `$PCAS01`, not saved in its flash: redone after a
    /// power cycle); 9600 reads at 9600 and sends the receiver nothing.
    /// The Web-888's sends more than 9600 baud carries.
    pub baud: u32,
    /// The kernel's PPS device (empty: no PPS to chrony).
    pub pps: String,
    /// chrony's socket for the PPS samples (empty: none sent; chrony.conf
    /// `refclock SOCK /run/chrony.gps.sock refid GPS`).
    pub chrony_socket: String,
    /// The refid of that refclock in chrony.conf. When the samples stop
    /// (antenna lost, no fix) web888d takes it out of chrony's choice
    /// (`chronyc selectopts REFID +noselect`, then `reselect` and an NTP
    /// `burst`), and lets it back after 30 steady seconds: chrony by
    /// itself keeps a silent refclock selected and the clock coasting.
    /// Empty: chrony is left to itself.
    pub chrony_refid: String,
    /// How late the pulse reaches the kernel (ms: the receiver's own
    /// delay, the antenna cable's, the interrupt's), added to every
    /// offset sent.
    pub pps_delay_ms: f64,
    /// Seconds added to the second each report names, for a receiver
    /// that names the next pulse rather than the last (+1 or -1; 0 for
    /// almost all).
    pub label_shift_s: i32,
    /// Report spots under the locator of the fix (6 characters) rather
    /// than `[station] locator` (that one until there is a fix).
    pub locator: bool,
    /// Lock the ADC clock itself to the PPS (zynqsdr): the board
    /// oscillator's error, measured over the last minutes, is taken out
    /// of the clock chip's PLL, so tuning, the channelizer's bins and
    /// sample rates are all right to a part in 10^10 (within 16 ppb for
    /// an oscillator within ~30 ppb of exact: the PLL's finest step
    /// there). The last correction is held without GPS; off puts the PLL
    /// back as the board started it. Not with an external reference
    /// (`[ext_clk] mode = "in"`).
    pub discipline_adc: bool,
    /// The antenna doesn't move: a fix away from the station's place, at
    /// another height or moving is warned about (a false or jammed
    /// signal, a fault). The place is learned from a day's fixes, or
    /// `static_position`. It only warns: the Clock tab, the log, syslog,
    /// MQTT, the metrics.
    pub static_location: bool,
    /// The antenna's place, instead of learning it: `latitude, longitude`
    /// in degrees (north and east positive), and the height above sea
    /// level in metres if known (`42.3583, -71.0603, 12`). Empty: learned.
    pub static_position: String,
}

impl Gps {
    /// `static_position` as numbers; none when empty.
    pub fn place(&self) -> Result<Option<(f64, f64, Option<f64>)>, String> {
        let s = self.static_position.trim();
        if s.is_empty() {
            return Ok(None);
        }
        let bad = || "gps.static_position: latitude, longitude and maybe a height, as 42.3583, -71.0603, 12";
        let v = s
            .split(',')
            .map(|x| x.trim().parse::<f64>().ok().filter(|x| x.is_finite()))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(bad)?;
        match v[..] {
            [lat, lon] | [lat, lon, _] if lat.abs() <= 90.0 && lon.abs() <= 180.0 => {
                Ok(Some((lat, lon, v.get(2).copied())))
            }
            _ => Err(bad().into()),
        }
    }

    /// What the receiver's reader needs: without the settings that only
    /// judge what it says, so changing them doesn't reopen the port.
    pub fn reader(&self) -> Gps {
        Gps {
            static_location: false,
            static_position: String::new(),
            ..self.clone()
        }
    }
}

impl Default for Gps {
    fn default() -> Self {
        Gps {
            device: "/dev/ttyPS1".into(),
            baud: 38400,
            pps: "/dev/pps0".into(),
            chrony_socket: "/run/chrony.gps.sock".into(),
            chrony_refid: "GPS".into(),
            pps_delay_ms: 0.0,
            label_shift_s: 0,
            locator: false,
            discipline_adc: true,
            static_location: false,
            static_position: String::new(),
        }
    }
}

/// The receiver's time sources (today the `[timecode]` stations) as a
/// reference clock for chrony (`doc/api.md` §8.5): each minute one
/// sample, the sources' offsets of the system clock combined by their
/// scatter, to chrony's SOCK socket (`refclock SOCK PATH` in
/// chrony.conf; the OS image has it). chrony weighs it against its NTP
/// servers and keeps the clock with it when they are gone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Timesync {
    /// chrony's socket (empty: no samples to chrony; the sources are
    /// still measured and shown).
    pub chrony_socket: String,
    /// Per source (station name, e.g. `RBU`), milliseconds added to its
    /// offsets: a calibration beyond the built-in one (the path from the
    /// transmitter by `[station] locator`, the decoder's own delay).
    pub trim_ms: BTreeMap<String, f64>,
    /// Serve the system clock over NTP (UDP port 123) to the local
    /// network: chrony answers clients from private and link-local
    /// addresses (10/8, 172.16/12, 192.168/16, 169.254/16, fc00::/7,
    /// fe80::/10). Applies at once. Off by default: anyone on the
    /// network can then ask the receiver the time, and clients set their
    /// clocks by it, so it is only as right as the receiver's sources
    /// (NTP, or the time-code stations alone without the Internet:
    /// milliseconds at best, and nothing served as synchronised while
    /// chrony has no usable source). Don't forward port 123 to it from
    /// the Internet.
    pub serve_lan: bool,
    /// The largest error of a sample sent to chrony (ms, one standard
    /// deviation): a minute whose sources together are less sure is
    /// pooled with the next ones until they are, at most
    /// `pool_minutes`; chrony holds the clock on its frequency meanwhile.
    /// Noisy stations alone (at dusk and dawn often) then move the clock
    /// by their average, not each minute's error.
    pub max_sigma_ms: f64,
    /// Minutes pooled at most; then a pool still above `max_sigma_ms` is
    /// sent only if its offset is beyond three of its errors (the clock
    /// is surely off), else dropped.
    pub pool_minutes: u32,
}

impl Default for Timesync {
    fn default() -> Self {
        Timesync {
            chrony_socket: "/run/chrony.web888.sock".into(),
            trim_ms: Default::default(),
            serve_lan: false,
            max_sigma_ms: 0.5,
            pool_minutes: 10,
        }
    }
}

/// LF time-code stations decoded on the receiver, from one channelizer
/// bin (`doc/api.md` §8.5): each minute's carrier level, keying, decode,
/// lateness against the receiver's clock and the ADC clock's error
/// measured on the carrier, as metrics and a log. Needs the channelizer's
/// bins.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Timecode {
    /// Watch the stations.
    pub enabled: bool,
    /// The bin nearest this frequency (Hz) is watched for the stations
    /// whose carrier is within 21 kHz of its centre; any other station in
    /// the bin nearest its carrier (a bin more each: its own floor).
    #[schemars(range(min = 0.0, max = 1000000.0))]
    pub centre_hz: f64,
    /// Which stations, when `stations` is empty: "auto" those within
    /// reach of the receiver (`[station] locator`), or a region's:
    /// "europe" (DCF77, MSF, RBU, TDF, DCF39, HGA22, DCF49),
    /// "north-america" (WWVB), "east-asia" (JJY, BPC), or "all". Each station
    /// costs CPU (~0.5-1 % of a core): only what can be received.
    pub region: String,
    /// The stations, by name (overrides `region`): DCF77, MSF, RBU,
    /// TDF (162 kHz), WWVB, JJY (40 and 60 kHz: whichever is in a bin
    /// watched), BPC (68.5 kHz), and EFR's teleswitch stations DCF39 (139 kHz), HGA22
    /// (135.6 kHz), DCF49 (129.1 kHz): a time telegram every 10 s; and
    /// WWV/WWVH, BPM and RWM (HF: watched in the bin nearest
    /// `centre_hz`, so set that to the carrier wanted, e.g. 10000000;
    /// BPM and RWM send ticks only, their minutes named by the clock).
    pub stations: Vec<String>,
    /// A line per station and minute (JSON) to `timecode.log` in the
    /// state directory (kept under 10 MB, the older half in
    /// `timecode.log.1`).
    pub log: bool,
    /// Correct the ADC clock by the stations' carriers when there is no
    /// GPS PPS (a PPS takes over again when it's back): the median of
    /// the atomic stations' `adc_ppm` over the last 10 minutes, once 5
    /// minutes have one. Off: a correction made so is taken back. Applies
    /// at once.
    pub correct_clock: bool,
}

impl Default for Timecode {
    fn default() -> Self {
        Timecode {
            enabled: false,
            centre_hz: 60_000.0,
            region: "auto".into(),
            stations: Vec::new(),
            log: true,
            correct_clock: false,
        }
    }
}

/// What the receiver's info page tells listeners, beside the name and
/// location (`[kiwi] name`, `location`), the station's callsign, locator
/// and antenna (`[station]`), and a photo uploaded from the admin page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Info {
    /// A few words about the receiver: the antenna's setup, the noise,
    /// what it is meant for (plain text; blank lines start paragraphs).
    pub description: String,
    /// How to reach the owner (shown as written; an address here is public).
    /// Also given as the contact for privacy questions.
    pub contact: String,
    /// More for the info page's Privacy section, after what web888d says
    /// itself (e.g. who runs the receiver, a proxy in front of it and its
    /// logs).
    pub privacy: String,
    /// Tell listeners that what isn't meant for the public may be heard
    /// but not passed on or used.
    pub reception_notice: bool,
}

impl Default for Info {
    fn default() -> Self {
        Info {
            description: String::new(),
            contact: String::new(),
            privacy: String::new(),
            reception_notice: true,
        }
    }
}

/// HF propagation forecasts (`doc/m2-web-ui.md` §13): VOACAP from a few
/// regions to the receiver (at `[station] locator`), per UTC hour and
/// band, for the month. Works with no network: the sunspot number is
/// `ssn`, else NOAA's prediction when it can be fetched (kept on disk),
/// else a table built into the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Propagation {
    /// Forecast (needs `[station] locator`).
    pub enabled: bool,
    /// "voacap": the month's median; "truecast": the same model at the
    /// day's index (the month's sunspot number with a fitted correction
    /// for the day of the year).
    pub engine: PropEngine,
    /// A fixed smoothed sunspot number, instead of NOAA's or the built-in.
    #[schemars(range(min = 0.0, max = 300.0))]
    pub ssn: Option<f64>,
    /// Fetch NOAA's predicted sunspot numbers (daily) and the planetary
    /// K index (every 30 minutes). Off: no connections are made.
    pub fetch: bool,
    /// Where they come from (NOAA SWPC's JSON, or a copy of it).
    pub ssn_url: String,
    pub kp_url: String,
    /// NOAA SWPC's site (or a copy of it), for the space weather in the
    /// propagation panel and the status bar: fetched while somebody looks
    /// at it, with `fetch` on.
    pub space_url: String,
    /// CA certificates (PEM) to check the server with; empty: the
    /// system's.
    pub ca_file: PathBuf,
    /// The transmitter's power (W), with isotropic antennas at both ends;
    /// the forecast takes 20 dB off, as real signals are weaker.
    #[schemars(range(min = 0.1, max = 1000000.0))]
    pub power_w: f64,
    /// Man-made noise at the receiver, at 3 MHz (dBW in 1 Hz): -136
    /// industrial, -145 residential, -150 rural, -153 remote.
    #[schemars(range(min = -170.0, max = -120.0))]
    pub noise_dbw: f64,
    /// The bands (MHz, 2 to 30, at most 11).
    pub bands_mhz: Vec<f64>,
    /// The regions, as signals from there to the receiver.
    pub targets: Vec<PropTarget>,
}

/// A region for the forecast.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PropTarget {
    pub name: String,
    #[schemars(range(min = -90.0, max = 90.0))]
    pub lat: f64,
    #[schemars(range(min = -180.0, max = 180.0))]
    pub lon: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PropEngine {
    #[default]
    Voacap,
    Truecast,
}

impl Default for Propagation {
    fn default() -> Self {
        let t = |name: &str, lat, lon| PropTarget {
            name: name.into(),
            lat,
            lon,
        };
        Propagation {
            enabled: true,
            engine: PropEngine::Voacap,
            ssn: None,
            fetch: true,
            ssn_url: "https://services.swpc.noaa.gov/json/solar-cycle/predicted-solar-cycle.json"
                .into(),
            kp_url: "https://services.swpc.noaa.gov/products/noaa-planetary-k-index.json".into(),
            space_url: "https://services.swpc.noaa.gov".into(),
            ca_file: PathBuf::new(),
            power_w: 100.0,
            noise_dbw: -150.0,
            bands_mhz: vec![3.6, 5.36, 7.1, 10.12, 14.1, 18.1, 21.1, 24.9, 28.2],
            targets: vec![
                t("Europe", 50.0, 10.0),
                t("N. America east", 40.7, -74.0),
                t("N. America west", 37.8, -122.4),
                t("S. America", -23.5, -46.6),
                t("Africa", -26.2, 28.0),
                t("Asia", 35.7, 139.7),
                t("Oceania", -33.9, 151.2),
            ],
        }
    }
}

/// What the skimmers log, for choosing what goes to syslog and MQTT.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LogEvent {
    /// Each decoded spot.
    Spot,
    /// Bands starting and stopping, their problems, and the station's
    /// locator from the GPS.
    Band,
    /// What the uploaders (PSKReporter, WSPRnet) did, and their errors.
    Upload,
    /// ADC overloads: when, how long, and the signal that caused them.
    Adc,
    /// Web and Kiwi sessions: the client's address when it connects or
    /// is refused, and when it leaves (how long, its last frequency and
    /// mode, the frames it dropped). Not in the default list: listing it
    /// adds a sentence about it to the info page's Privacy section.
    Session,
}

fn all_events() -> Vec<LogEvent> {
    vec![
        LogEvent::Spot,
        LogEvent::Band,
        LogEvent::Upload,
        LogEvent::Adc,
    ]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Mqtt {
    /// The broker, `host` or `host:port` (port 1883; IPv6 in brackets);
    /// empty: off.
    pub server: String,
    pub username: String,
    pub password: String,
    /// Client id; empty: `web888-<host name>`.
    pub client_id: String,
    /// Topics start with this; empty: `web888/<host name>`. Spots go to
    /// `<topic>/spot/<MODE>`, events to `<topic>/band`, `<topic>/adc`,
    /// `<topic>/upload` and `<topic>/session`, and `<topic>/status` is `online` (retained;
    /// `offline` as the broker's last will).
    pub topic: String,
    /// What to publish (by default all but `session`).
    pub events: Vec<LogEvent>,
    /// Spots of these modes only; empty: all.
    pub modes: Vec<SkimMode>,
}

impl Default for Mqtt {
    fn default() -> Self {
        Mqtt {
            server: String::new(),
            username: String::new(),
            password: String::new(),
            client_id: String::new(),
            topic: String::new(),
            events: all_events(),
            modes: vec![],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SyslogTransport {
    #[default]
    Udp,
    Tcp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SyslogFormat {
    /// RFC 5424 (`<134>1 2026-10-24T21:11:45.000Z host web888d - spot - ...`).
    #[default]
    Rfc5424,
    /// The older BSD format, RFC 3164 (`<134>Oct 24 21:11:45 host web888d: ...`).
    Rfc3164,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Syslog {
    /// The receiver, `host` or `host:port` (port 514; IPv6 in brackets,
    /// `[2001:db8::1]:514`); empty: off.
    pub server: String,
    pub transport: SyslogTransport,
    pub format: SyslogFormat,
    /// kern, user, daemon, local0 ... local7.
    pub facility: String,
    /// What to send (by default all but `session`).
    pub events: Vec<LogEvent>,
    /// Spots of these modes only; empty: all.
    pub modes: Vec<SkimMode>,
    /// The host name in messages; empty: the system's.
    pub hostname: String,
    /// The system log too: the journal (kernel, systemd, chrony, RAUC,
    /// sshd and the rest; not web888d's own output, which `events`
    /// covers) to the same server, with the same transport and format,
    /// by systemd-netlogd (on the web888-ng OS image, v0.20.0 and
    /// later). It catches up after the server or network was away,
    /// within the current boot.
    pub system: bool,
}

impl Syslog {
    /// Whether `server` is one host (and port): no whitespace or control
    /// characters inside (it goes into netlogd's configuration file).
    pub fn server_ok(&self) -> bool {
        !self
            .server
            .trim()
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    }
}

impl Default for Syslog {
    fn default() -> Self {
        Syslog {
            server: String::new(),
            transport: SyslogTransport::Udp,
            format: SyslogFormat::Rfc5424,
            facility: "local0".into(),
            events: all_events(),
            modes: vec![],
            hostname: String::new(),
            system: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Radio {
    /// Where the samples come from.
    pub backend: Backend,
    /// zynqsdr: `auto` (the image's channelizer for the band if it has
    /// one, else as `standard`), `channelizer`, `standard` (the image's or
    /// the stock bitstream with the hardware's DDCs, 12 RX on HF), a path,
    /// or `none` (already loaded).
    pub bitstream: String,
    /// zynqsdr: `hf`, or `vhf`: the VHF RF path, the Si5351 ADC clock at
    /// 98.304 MHz, 98.304..147.456 MHz tunable (undersampled).
    pub band: Band,
    /// EXPERIMENTAL (test unit only): reprogram the Si5351 ADC clock (Hz).
    pub si5351_adc: Option<f64>,
    /// RX channels from a channelizer's bins (`doc/m6-channelizer.md`):
    /// how many. Backend iq: runs its software bank; zynqsdr: needs the
    /// channelizer bitstream (`bitstream = "/usr/share/web888/websdr_pfb.bit"`)
    /// and uses 32 when not set. The waterfall stays the backend's.
    pub bins: Option<usize>,
    /// Bins mode: zoomed waterfalls from the source's zoom engine when it
    /// has one (`hw/docs/channelizer.md` §3.9), instead of FFTs here.
    pub zoom_engine: bool,
    /// zynqsdr: the RF attenuator before the ADC, 0 (off) to 31.5 dB in
    /// 0.5 dB steps, for every listener at once: against ADC overloads
    /// from strong signals. Applies at once (no restart); an HPSDR client
    /// may change it while it runs.
    pub atten_db: f32,
    /// A converter in front of the receiver (Hz): every frequency shown to
    /// web listeners and every skimmer spot (PSKReporter, WSPRnet, MQTT,
    /// syslog, the map) is the receiver's own plus this, e.g. 116000000
    /// for a 2 m converter with its 144 MHz at 28 MHz. 0: none. Skimmer
    /// dials and the label lists stay the receiver's own; the frequency
    /// labels and the band ribbon are hidden while it is set. Kiwi and
    /// HPSDR clients see the receiver's own frequencies.
    pub freq_offset_hz: f64,
    /// zynqsdr: the ADC's dither (LTC2208 DITH): spreads the ADC's
    /// spurs into the noise, at a little noise. Applies at once.
    pub adc_dither: bool,
    /// zynqsdr: the ADC's PGA (LTC2208 PGA): 1.5 V full scale instead of
    /// 2.25 V, signals ~3.5 dB higher (and overloads that much sooner);
    /// levels in dBFS move with it. Applies at once.
    pub adc_pga: bool,
    /// Backend sim: the simulated scene.
    pub sim: Sim,
    /// Backend iq: the wideband IQ input.
    pub iq: Iq,
}

impl Default for Radio {
    fn default() -> Self {
        Radio {
            backend: Backend::default(),
            bitstream: "auto".into(),
            band: Band::Hf,
            si5351_adc: None,
            bins: None,
            zoom_engine: true,
            atten_db: 0.0,
            freq_offset_hz: 0.0,
            adc_dither: false,
            adc_pga: false,
            sim: Sim::default(),
            iq: Iq::default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Sim {
    /// Tones at the antenna: [frequency Hz, level dBFS].
    pub tones: Vec<[f64; 2]>,
    /// Add the typical ADC noise floor.
    pub noise: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Iq {
    /// `file:PATH` (.cs8/.cs16/.cf32) or `soapy:ARGS`.
    pub source: Option<String>,
    /// Input centre frequency (Hz).
    pub freq: Option<f64>,
    /// Input sample rate: 122.88 MHz / 8, 16, ..., 256.
    pub rate: f64,
    /// Device gain elements (soapy), dB.
    pub gains: BTreeMap<String, f64>,
    /// Device analog bandwidth (Hz, 0 = the driver's choice).
    pub bandwidth: f64,
    /// Device antenna port (soapy).
    pub antenna: Option<String>,
    /// Start a file again at its end.
    #[serde(rename = "loop")]
    pub loop_file: bool,
}

impl Default for Iq {
    fn default() -> Self {
        Iq {
            source: None,
            freq: None,
            rate: 7.68e6,
            gains: BTreeMap::new(),
            bandwidth: 0.0,
            antenna: None,
            loop_file: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Hpsdr {
    pub enabled: bool,
    /// UDP listen address.
    pub listen: String,
    /// Board id reported to clients (1 = Hermes, 5 = Orion, 6 = Hermes-Lite).
    pub board: u8,
    /// Receivers offered (max 7).
    pub receivers: usize,
    /// Addresses or networks whose packets are answered (discovery
    /// included); others are dropped unanswered. HPSDR has no login and
    /// its UDP source addresses can be forged: by default the LAN only
    /// (private and link-local ranges, loopback).
    #[schemars(with = "Vec<String>")]
    pub allow: Vec<IpNet>,
    /// Clients may set the attenuator. It is the whole receiver's front
    /// end: web listeners and skimmers hear the change too.
    pub atten: bool,
}

/// The networks `[hpsdr] allow` and the like default to: loopback,
/// IPv4's private ranges and link-local, IPv6's unique-local and
/// link-local.
pub const LAN: [&str; 8] = [
    "127.0.0.0/8",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "169.254.0.0/16",
    "::1",
    "fc00::/7",
    "fe80::/10",
];

impl Default for Hpsdr {
    fn default() -> Self {
        Hpsdr {
            enabled: true,
            listen: "0.0.0.0:1024".into(),
            board: 1,
            receivers: 7,
            allow: LAN.iter().map(|n| n.parse().expect("LAN")).collect(),
            atten: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TlsMode {
    /// A self-signed certificate, kept in `state_dir`.
    #[default]
    SelfSigned,
    /// `cert` and `key` (PEM).
    Files,
    /// Plain HTTP only (behind a TLS-terminating proxy).
    Off,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Web {
    pub enabled: bool,
    /// HTTPS and plain HTTP on one port.
    pub listen: String,
    /// The web UI's files.
    pub ui_dir: PathBuf,
    pub tls: TlsMode,
    /// tls = files: the certificate (PEM). A renewed one is used within a
    /// minute, without a restart.
    pub tls_cert: Option<PathBuf>,
    /// tls = files: the private key (PEM).
    pub tls_key: Option<PathBuf>,
    /// Where web888d keeps state (the self-signed certificate).
    pub state_dir: PathBuf,
    /// Initial dial frequency (Hz; default 7.066 MHz if in range).
    pub default_freq: Option<f64>,
    /// Most FFTs averaged per waterfall line (CPU budget; default 30, 6 on
    /// 32-bit ARM, where an FFT costs ~100x more: `doc/m3-multi-user.md` §4).
    pub wf_budget: usize,
    /// Serve Prometheus metrics at `/metrics` (no login).
    pub metrics: bool,
    /// Clients (addresses or networks, e.g. "192.168.1.0/24") allowed to
    /// read `/metrics`; others get 403. Empty: nobody.
    #[schemars(with = "Vec<String>")]
    pub metrics_allow: Vec<IpNet>,
    /// Reverse proxies (addresses or networks, e.g. "10.0.0.5",
    /// "192.168.0.0/16") whose X-Forwarded-For and X-Forwarded-Proto are
    /// believed: for requests from them, the client is the rightmost
    /// forwarded address that isn't a trusted proxy itself.
    #[schemars(with = "Vec<String>")]
    pub trusted_proxies: Vec<IpNet>,
    /// Other web sites whose pages may open listening sessions (`/ws`)
    /// from their visitors' browsers, as origins ("https://example.org");
    /// "*": any site. Pages served from this receiver's own address
    /// always may, and programs (which send no Origin) aren't affected.
    pub allowed_origins: Vec<String>,
}

impl Default for Web {
    fn default() -> Self {
        Web {
            enabled: true,
            listen: "0.0.0.0:8073".into(),
            ui_dir: "/usr/share/web888d/ui".into(),
            tls: TlsMode::default(),
            tls_cert: None,
            tls_key: None,
            state_dir: "/var/lib/web888d".into(),
            default_freq: None,
            wf_budget: if cfg!(target_arch = "arm") { 6 } else { 30 },
            metrics: false,
            metrics_allow: Vec::new(),
            trusted_proxies: Vec::new(),
            allowed_origins: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Sessions per client address (0 = no limit).
    pub per_ip: usize,
    /// Addresses or networks (e.g. "192.0.2.7", "10.0.0.0/8") whose
    /// sessions `per_ip`, `daily_minutes` and the one wide IQ stream per
    /// address don't limit: your own network, test machines.
    #[schemars(with = "Vec<String>")]
    pub trusted: Vec<IpNet>,
    /// Web session time limit, minutes (0 = none). Admins aren't
    /// limited; users get a notice a minute before, and reconnect by hand.
    pub session_minutes: u32,
    /// Idle limit, minutes without input (tuning, mode, waterfall or
    /// audio changes; 0 = none). As `session_minutes` otherwise.
    pub idle_minutes: u32,
    /// Higher classes may take channels from lower ones.
    pub preempt: bool,
    /// Most RX channels HPSDR clients may hold.
    pub hpsdr_channels: usize,
    /// Show users' frequencies to others and allow listen-along, unless
    /// the user opts out.
    pub share_default: bool,
    /// Skimmers give their channels to users when none is free, and get
    /// one again when a channel frees.
    pub skimmers_yield: bool,
    /// Listening time per client address and UTC day, minutes (0 = no
    /// limit): once used up, new sessions are refused and a running one
    /// ends (a minute's notice), until 00:00 UTC. Admins and `trusted`
    /// addresses aren't limited.
    pub daily_minutes: u32,
    /// Addresses or networks refused (web and Kiwi clients), e.g.
    /// "192.0.2.7" or "198.51.100.0/24"; the admin page's Ban adds here.
    /// Admins still get in.
    #[schemars(with = "Vec<String>")]
    pub blocked: Vec<IpNet>,
    /// With a listener password: how many receivers visitors without it
    /// may use at once (they queue for one beyond that; with the password
    /// any). 0: the password is needed to listen at all.
    pub open_channels: usize,
    /// Sessions in all, web and Kiwi, waiting ones included (0 = no
    /// limit); beyond it new ones are refused as busy. Admins aren't
    /// counted against it.
    pub max_sessions: usize,
    /// Listeners may tick "Show data" in the VARA and packet decoders of
    /// their browser, for tests: what stations send each other, which may
    /// be private. Otherwise only who is on is shown. The skimmers never
    /// read it.
    pub show_data: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            per_ip: 4,
            trusted: Vec::new(),
            session_minutes: 0,
            idle_minutes: 0,
            preempt: false,
            hpsdr_channels: 7,
            share_default: true,
            skimmers_yield: true,
            daily_minutes: 0,
            blocked: Vec::new(),
            open_channels: 0,
            max_sessions: 100,
            show_data: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Auth {
    /// argon2 hash of the admin password (`web888d passwd`); none = no
    /// admin login possible.
    pub admin_hash: Option<String>,
    /// argon2 hash of the shared listener password; none = open receiver.
    pub listener_hash: Option<String>,
    /// API tokens for programs (`doc/api.md` §8.3), made in the admin
    /// page; kept as hashes.
    pub tokens: Vec<ApiToken>,
}

/// An API token: a program sends it as `Authorization: Bearer <token>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApiToken {
    /// Shown in the admin page and the session list (unique).
    pub name: String,
    pub scope: TokenScope,
    /// BLAKE2b-512 of the token, hex.
    pub hash: String,
    /// When it was made, and when it stops working (UTC seconds).
    pub created: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<u64>,
    /// The per-address, session, idle and daily limits don't apply to its
    /// sessions (a recorder).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlimited: bool,
}

/// What a token may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TokenScope {
    /// The public JSON (spots, labels, info, propagation), no receiver.
    Read,
    /// Also listening sessions (`/ws`), as a listener login.
    Listen,
    /// Also the admin API, as an admin login.
    Admin,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Station {
    /// Callsign spots are reported under (needed for uploads).
    pub callsign: String,
    /// Maidenhead locator, 4 or 6 characters (needed for uploads; with
    /// `[gps] locator`, used until there is a fix).
    pub locator: String,
    /// Antenna, as shown on PSKReporter.
    pub antenna: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Kiwi {
    /// Accept Kiwi protocol connections (`/<n>/SND`, `/<n>/W/F`) and
    /// answer `/status`.
    pub enabled: bool,
    /// The receiver's name, as clients and `/status` show it (empty:
    /// "web888d" and the callsign).
    pub name: String,
    /// Where it is, in words.
    pub location: String,
    /// dBm = dBFS + this, for the S-meter and the waterfall levels Kiwi
    /// clients get (web888d measures dBFS; calibrate with a known signal).
    pub smeter_offset_db: f32,
}

impl Default for Kiwi {
    fn default() -> Self {
        Kiwi {
            enabled: true,
            name: String::new(),
            location: String::new(),
            smeter_offset_db: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Markers {
    /// IARU region (1-3) of the band ribbon and the amateur frequencies,
    /// until a listener picks another.
    #[schemars(range(min = 1, max = 3))]
    pub region: u8,
    /// The station's own labels (CSV; the admin pages upload and download
    /// it). A relative path is next to this configuration file.
    pub file: PathBuf,
}

impl Default for Markers {
    fn default() -> Self {
        Markers {
            region: 1,
            file: "markers.csv".into(),
        }
    }
}

/// Live DX spots: web888d follows a Spothole server's spot stream
/// (<https://spothole.app>, an aggregator of DX clusters and outdoor
/// activity programmes) and shows the spots in the receiver's range as
/// labels on the spectrum.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DxSpots {
    /// Follow the spots (an HTTPS connection to `server`).
    pub enabled: bool,
    /// The Spothole API's address.
    pub server: String,
    /// Spothole's sources to take: "Cluster" (DX clusters), and e.g.
    /// "POTA", "SOTA", "WWFF", "GMA", "HEMA" (its /options lists them).
    pub sources: Vec<String>,
    /// Only spots by spotters on these continents (EU, NA, SA, AS, AF, OC,
    /// AN); empty: all.
    pub de_continents: Vec<String>,
    /// A spot is shown this long (minutes; Spothole keeps them an hour).
    #[schemars(range(min = 1, max = 60))]
    pub max_age_minutes: u32,
    /// CA certificates (PEM) to check the server with; empty: the
    /// system's, else the built-in roots of Let's Encrypt.
    pub ca_file: PathBuf,
}

impl Default for DxSpots {
    fn default() -> Self {
        DxSpots {
            enabled: true,
            server: "https://spothole.app/api/v3".into(),
            sources: vec!["Cluster".into()],
            de_continents: Vec::new(),
            max_age_minutes: 30,
            ca_file: PathBuf::new(),
        }
    }
}

/// FreeDV stations on the air: while a listener has the FreeDV panel open,
/// web888d follows the FreeDV Reporter (<https://qso.freedv.org>), where
/// FreeDV programs say on which frequency they are, when they transmit and
/// whom they hear. The panel lists the stations with the chance of hearing
/// each (the VOACAP forecast for its path). web888d only reads: nothing
/// about the receiver or its listeners is sent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct FreedvReporter {
    /// List the stations (a connection to `server` while the panel is open
    /// somewhere).
    pub enabled: bool,
    /// The FreeDV Reporter's address.
    pub server: String,
    /// CA certificates (PEM) to check the server with; empty: the
    /// system's, else the built-in roots of Let's Encrypt.
    pub ca_file: PathBuf,
}

impl Default for FreedvReporter {
    fn default() -> Self {
        FreedvReporter {
            enabled: true,
            server: "https://qso.freedv.org".into(),
            ca_file: PathBuf::new(),
        }
    }
}

/// OS updates: on the web888-ng-os image (with RAUC), the admin page shows
/// whether a newer release is out and installs it into the other root
/// slot (the receiver keeps running; a reboot starts the new system, and
/// a system that doesn't come up falls back to the old one).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Update {
    /// Look for new releases and allow installing them (only where RAUC
    /// is installed: the OS image).
    pub enabled: bool,
    /// The releases (the GitHub API's list of a repository's releases).
    pub releases: String,
    /// Look by itself every this many hours (0: only from the admin
    /// page). Nothing is installed without the admin.
    #[schemars(range(max = 720))]
    pub check_hours: u32,
    /// Releases marked as pre-releases count too.
    pub prereleases: bool,
    /// CA certificates (PEM) to check the server with; empty: the
    /// system's.
    pub ca_file: PathBuf,
}

impl Default for Update {
    fn default() -> Self {
        Update {
            enabled: true,
            releases: "https://api.github.com/repos/jeskko/web888-ng-os/releases".into(),
            check_hours: 24,
            prereleases: true,
            ca_file: PathBuf::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SkimMode {
    #[default]
    Ft8,
    Ft4,
    Ft2,
    Wspr,
    // (JS8Call's Normal speed)
    Js8,
    // (experimental)
    Lq8,
    // (who is on VARA HF: beacons, CQs and calls)
    Vara,
    // (300 Bd packet and APRS: the stations)
    Packet,
    // (who calls whom on PACTOR)
    Pactor,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Skimmer {
    pub mode: SkimMode,
    /// Dial frequency (Hz, USB), e.g. 7074000.
    pub dial: f64,
    /// UTC hours to run, e.g. "18-06" or "0-24"; empty = always.
    pub hours: String,
    pub enabled: bool,
    /// Load-shedding order, like a route metric: when the decoders run
    /// short of CPU, a skimmer with a higher metric is shed before one
    /// with a lower; among equal metrics, the one with the fewest recent
    /// decodes goes first. Negative values keep a skimmer longer than the
    /// default 0. Shed skimmers come back in the reverse order.
    pub metric: i32,
}

impl Default for Skimmer {
    fn default() -> Self {
        Skimmer {
            mode: SkimMode::Ft8,
            dial: 0.0,
            hours: String::new(),
            enabled: true,
            metric: 0,
        }
    }
}

impl Skimmer {
    /// Whether it runs at `hour` UTC (0-23).
    pub fn runs_at(&self, hour: u32) -> bool {
        let h = self.hours.trim();
        if h.is_empty() {
            return true;
        }
        let Some((a, b)) = h.split_once('-') else {
            return true;
        };
        let (Ok(a), Ok(b)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>()) else {
            return true;
        };
        if a <= b {
            hour >= a && hour < b
        } else {
            hour >= a || hour < b
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Report {
    /// Upload spots to PSKReporter (needs [station] callsign and locator;
    /// live signals only).
    pub pskreporter: bool,
    /// PSKReporter's address (their test listener: pskreporter.info:14739).
    pub pskreporter_server: String,
    /// Upload WSPR spots to WSPRnet (needs [station] callsign and locator;
    /// live signals only).
    pub wsprnet: bool,
    /// WSPRnet's spot URL.
    pub wsprnet_url: String,
}

impl Default for Report {
    fn default() -> Self {
        Report {
            pskreporter: false,
            pskreporter_server: "report.pskreporter.info:4739".into(),
            wsprnet: false,
            wsprnet_url: "http://wsprnet.org/post".into(),
        }
    }
}

/// Where `path` leads through symlinks (itself if it isn't one).
fn link_target(path: &Path) -> PathBuf {
    let mut p = path.to_path_buf();
    for _ in 0..16 {
        let Ok(t) = std::fs::read_link(&p) else { break };
        p = match p.parent() {
            Some(d) if t.is_relative() => d.join(t),
            _ => t,
        };
    }
    p
}

/// An address or a network: `192.0.2.1`, `10.0.0.0/8`, `fd00::/8`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpNet {
    pub addr: IpAddr,
    pub prefix: u8,
}

impl IpNet {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr.to_canonical(), ip.to_canonical()) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                let mask = u32::MAX.checked_shl(32 - self.prefix as u32).unwrap_or(0);
                u32::from(n) & mask == u32::from(a) & mask
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                let mask = u128::MAX.checked_shl(128 - self.prefix as u32).unwrap_or(0);
                u128::from(n) & mask == u128::from(a) & mask
            }
            _ => false,
        }
    }
}

impl FromStr for IpNet {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (a, p) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = a
            .trim()
            .parse()
            .map_err(|_| format!("{s:?}: not an IP address or network"))?;
        let addr = addr.to_canonical();
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match p {
            Some(p) => p
                .trim()
                .parse::<u8>()
                .ok()
                .filter(|&p| p <= max)
                .ok_or(format!("{s:?}: bad prefix length"))?,
            None => max,
        };
        Ok(IpNet { addr, prefix })
    }
}

impl std::fmt::Display for IpNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let max = if self.addr.is_ipv4() { 32 } else { 128 };
        if self.prefix == max {
            write!(f, "{}", self.addr)
        } else {
            write!(f, "{}/{}", self.addr, self.prefix)
        }
    }
}

impl Serialize for IpNet {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for IpNet {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// What a config change means for a running server.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Settings that take effect at once changed.
    pub live: bool,
    /// Settings that need a restart changed (their section names).
    pub restart: Vec<&'static str>,
}

#[derive(Debug)]
pub enum Error {
    Io(PathBuf, std::io::Error),
    Parse(PathBuf, toml::de::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(p, e) => write!(f, "{}: {e}", p.display()),
            Error::Parse(p, e) => write!(f, "{}: {e}", p.display()),
        }
    }
}

impl std::error::Error for Error {}

impl Config {
    /// Does a log sink (syslog, MQTT) take the session events?
    pub fn logs_sessions(&self) -> bool {
        [
            (&self.syslog.server, &self.syslog.events),
            (&self.mqtt.server, &self.mqtt.events),
        ]
        .iter()
        .any(|(s, e)| !s.is_empty() && e.contains(&LogEvent::Session))
    }

    /// The board's GPS gives the station's locator once it has a fix
    /// (`[gps] locator`, with a receiver).
    pub fn locator_from_gps(&self) -> bool {
        self.gps.locator && !self.gps.device.is_empty()
    }

    /// JSON Schema of the file (the admin page builds its form from it).
    pub fn schema() -> schemars::Schema {
        schemars::schema_for!(Config)
    }

    /// Read `path`; a missing file gives the defaults. What it can't use
    /// is left out ([`Config::parse_lenient`]); [`Config::load_checked`]
    /// says what.
    pub fn load(path: &Path) -> Result<Self, Error> {
        Self::load_checked(path).map(|(c, _)| c)
    }

    /// Read `path` as [`Config::load`], with a warning for each thing
    /// left out of it.
    pub fn load_checked(path: &Path) -> Result<(Self, Vec<String>), Error> {
        match std::fs::read_to_string(path) {
            Ok(s) => Self::parse_lenient(&s).map_err(|e| Error::Parse(path.into(), e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((Self::default(), Vec::new())),
            Err(e) => Err(Error::Io(path.into(), e)),
        }
    }

    /// Read a config strictly: anything it can't use is an error.
    pub fn parse(s: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(s)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config serialises")
    }

    /// Write atomically: a temp file next to `path`, fsync, rename, fsync
    /// the directory. A symlink is followed and its target replaced (the
    /// image links /etc/web888d/web888d.toml to the config partition).
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        let io = |e| Error::Io(path.into(), e);
        let path = &link_target(path);
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(io)?;
        let tmp = dir.join(format!(
            ".{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("config")
        ));
        // owner only: the admin's password hash, token hashes, the MQTT
        // password (also a temp file left over with a wider mode)
        let mut f = {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(io)?;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(io)?;
            f
        };
        f.write_all(self.to_toml().as_bytes()).map_err(io)?;
        f.sync_all().map_err(io)?;
        drop(f);
        std::fs::rename(&tmp, path).map_err(io)?;
        std::fs::File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(io)?;
        Ok(())
    }

    /// What runs after `new` was applied to `self` (running) without a
    /// restart: what [`Self::changes`] lists under `restart` stays as it
    /// was, so that it is still listed until then.
    pub fn applied(&self, new: &Config) -> Config {
        let mut c = new.clone();
        c.radio = Radio {
            atten_db: new.radio.atten_db,
            adc_dither: new.radio.adc_dither,
            adc_pga: new.radio.adc_pga,
            ..self.radio.clone()
        };
        c.hpsdr = self.hpsdr.clone();
        c.web = Web {
            default_freq: new.web.default_freq,
            wf_budget: new.web.wf_budget,
            metrics: new.web.metrics,
            metrics_allow: new.web.metrics_allow.clone(),
            trusted_proxies: new.web.trusted_proxies.clone(),
            allowed_origins: new.web.allowed_origins.clone(),
            ..self.web.clone()
        };
        c.timecode = Timecode {
            correct_clock: new.timecode.correct_clock,
            ..self.timecode.clone()
        };
        c.timesync = Timesync {
            serve_lan: new.timesync.serve_lan,
            ..self.timesync.clone()
        };
        if (self.ext_clk.mode == ExtClkMode::In) != (new.ext_clk.mode == ExtClkMode::In) {
            c.ext_clk = self.ext_clk.clone();
        }
        c
    }

    /// Classify the differences from `self` (running) to `new`.
    pub fn changes(&self, new: &Config) -> Changes {
        let mut c = Changes::default();
        // the attenuator and the ADC's dither and PGA apply at once
        let fixed = |r: &Radio| Radio {
            atten_db: 0.0,
            adc_dither: false,
            adc_pga: false,
            ..r.clone()
        };
        if fixed(&self.radio) != fixed(&new.radio) {
            c.restart.push("radio");
        }
        if self.hpsdr != new.hpsdr {
            c.restart.push("hpsdr");
        }
        let (a, b) = (&self.web, &new.web);
        // what applies at once
        let fixed = |w: &Web| Web {
            default_freq: None,
            wf_budget: 0,
            metrics: false,
            metrics_allow: Vec::new(),
            trusted_proxies: Vec::new(),
            allowed_origins: Vec::new(),
            ..w.clone()
        };
        // the time sources: serving NTP to the LAN applies at once
        // (ntpserve follows the live config), the rest at a restart
        let tc = |t: &Timecode| Timecode {
            correct_clock: false,
            ..t.clone()
        };
        if tc(&self.timecode) != tc(&new.timecode) {
            c.restart.push("timecode");
        }
        let ts = |t: &Timesync| Timesync {
            serve_lan: false,
            ..t.clone()
        };
        if ts(&self.timesync) != ts(&new.timesync) {
            c.restart.push("timesync");
        }
        // the reference is chosen at start; the clock out follows at once
        let ext_in = |e: &ExtClk| e.mode == ExtClkMode::In;
        if ext_in(&self.ext_clk) != ext_in(&new.ext_clk) {
            c.restart.push("ext_clk");
        }
        let web_restart = fixed(a) != fixed(b);
        if web_restart {
            c.restart.push("web");
        }
        c.live = self.radio.atten_db != new.radio.atten_db
            || self.radio.adc_dither != new.radio.adc_dither
            || self.radio.adc_pga != new.radio.adc_pga
            || self.info != new.info
            || self.propagation != new.propagation
            || self.station != new.station
            || self.skimmer != new.skimmer
            || self.report != new.report
            || self.syslog != new.syslog
            || self.mqtt != new.mqtt
            || self.kiwi != new.kiwi
            || self.markers != new.markers
            || self.dxspots != new.dxspots
            || self.freedv != new.freedv
            || self.update != new.update
            || a.default_freq != b.default_freq
            || a.wf_budget != b.wf_budget
            || a.metrics != b.metrics
            || a.metrics_allow != b.metrics_allow
            || a.trusted_proxies != b.trusted_proxies
            || a.allowed_origins != b.allowed_origins
            || self.limits != new.limits
            || self.timesync.serve_lan != new.timesync.serve_lan
            || self.timecode.correct_clock != new.timecode.correct_clock
            || self.gps != new.gps
            || self.overload != new.overload
            || (self.ext_clk != new.ext_clk && ext_in(&self.ext_clk) == ext_in(&new.ext_clk))
            || self.auth != new.auth;
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_station_s_place() {
        let g = |s: &str| {
            Gps {
                static_position: s.into(),
                ..Default::default()
            }
            .place()
        };
        assert_eq!(g("  "), Ok(None));
        assert_eq!(g("42.5, -71.25"), Ok(Some((42.5, -71.25, None))));
        assert_eq!(g("-42.5,171,12.5"), Ok(Some((-42.5, 171.0, Some(12.5)))));
        for bad in [
            "42.5",
            "91, 0",
            "0, 181",
            "1, 2, 3, 4",
            "FN42aa",
            "42.5, nan",
            "1,,2",
        ] {
            assert!(g(bad).is_err(), "{bad}");
        }
    }

    /// The manual's suggested skimmers (`doc/skimmers.toml`) are read
    /// whole, and WSPR is the first to give way.
    #[test]
    fn the_suggested_skimmers_are_read() {
        let c = Config::parse(include_str!("../../../doc/skimmers.toml")).unwrap();
        let count = |m| c.skimmer.iter().filter(|s| s.mode == m).count();
        assert_eq!(count(SkimMode::Ft8), 11);
        assert_eq!(count(SkimMode::Ft4), 3);
        assert_eq!(count(SkimMode::Ft2), 0);
        assert_eq!(count(SkimMode::Wspr), 4);
        for s in &c.skimmer {
            assert!(s.enabled && s.hours.is_empty());
            assert!((1.8e6..54e6).contains(&s.dial), "{}", s.dial);
            assert_eq!(s.metric > 0, s.mode == SkimMode::Wspr);
        }
    }

    /// And those of the newer modes (`doc/skimmers-extra.toml`), which give
    /// way before them.
    #[test]
    fn the_extra_skimmers_are_read() {
        let c = Config::parse(include_str!("../../../doc/skimmers-extra.toml")).unwrap();
        let count = |m| c.skimmer.iter().filter(|s| s.mode == m).count();
        assert_eq!(count(SkimMode::Ft2), 2);
        assert_eq!(count(SkimMode::Js8), 3);
        assert_eq!(count(SkimMode::Lq8), 1);
        assert_eq!(count(SkimMode::Vara), 3);
        assert_eq!(c.skimmer.len(), 9);
        assert!(c.skimmer.iter().all(|s| s.enabled && s.metric > 10));
    }

    #[test]
    fn sessions_are_logged_only_when_asked() {
        let mut c = Config::default();
        assert!(!c.logs_sessions());
        c.syslog.server = "logs.example".into();
        assert!(!c.logs_sessions(), "not in the default events");
        c.syslog.events.push(LogEvent::Session);
        assert!(c.logs_sessions());
        c.syslog.server.clear();
        assert!(!c.logs_sessions(), "no server");
        c.mqtt.server = "mqtt.example".into();
        c.mqtt.events = vec![LogEvent::Session];
        assert!(c.logs_sessions());
    }

    #[test]
    fn ext_clk_out_applies_at_once_and_in_needs_a_restart() {
        let off = Config::default();
        let mut out = off.clone();
        out.ext_clk.mode = ExtClkMode::Out;
        let ch = off.changes(&out);
        assert!(ch.live && ch.restart.is_empty());
        let mut hz = out.clone();
        hz.ext_clk.hz = 1e6;
        assert!(out.changes(&hz).live);
        let mut inn = off.clone();
        inn.ext_clk.mode = ExtClkMode::In;
        let ch = out.changes(&inn);
        assert_eq!(ch.restart, ["ext_clk"]);
        assert!(!ch.live);
        assert_eq!(inn.changes(&off).restart, ["ext_clk"]);
    }

    #[test]
    fn empty_file_is_defaults_and_defaults_round_trip() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
        let c = Config::default();
        assert_eq!(Config::parse(&c.to_toml()).unwrap(), c);
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let c = Config::parse(
            r#"
            [radio]
            backend = "iq"
            [radio.iq]
            source = "soapy:driver=hackrf"
            freq = 8.6e6
            loop = true
            gains = { LNA = 16, VGA = 20 }
            [web]
            tls = "off"
            "#,
        )
        .unwrap();
        assert_eq!(c.radio.backend, Backend::Iq);
        assert_eq!(c.radio.iq.freq, Some(8.6e6));
        assert!(c.radio.iq.loop_file);
        assert_eq!(c.radio.iq.gains["LNA"], 16.0);
        assert_eq!(c.radio.iq.rate, 7.68e6);
        assert_eq!(c.web.tls, TlsMode::Off);
        assert_eq!(c.web.listen, "0.0.0.0:8073");
        assert_eq!(c.hpsdr, Hpsdr::default());
    }

    /// NTP for the LAN applies at once (the Clock tab's switch); the
    /// other time-source settings at a restart.
    #[test]
    fn time_source_changes() {
        let a = Config::default();
        let mut b = a.clone();
        b.timesync.serve_lan = true;
        let ch = a.changes(&b);
        assert!(ch.live && ch.restart.is_empty(), "{ch:?}");
        let mut b = a.clone();
        b.timecode.correct_clock = true;
        let ch = a.changes(&b);
        assert!(ch.live && ch.restart.is_empty(), "{ch:?}");
        let mut b = a.clone();
        b.timesync.max_sigma_ms = 1.0;
        b.timecode.enabled = true;
        let ch = a.changes(&b);
        assert!(!ch.live);
        assert_eq!(ch.restart, ["timecode", "timesync"]);
    }

    #[test]
    fn typos_are_errors() {
        let e = Config::parse("[web]\nlisten_addr = \"x\"\n").unwrap_err();
        assert!(e.to_string().contains("listen_addr"), "{e}");
        assert!(Config::parse("[radio]\nbackend = \"usb\"\n").is_err());
    }

    #[test]
    fn save_is_atomic_and_load_reads_it_back() {
        let dir = std::env::temp_dir().join(format!("web888-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("sub/web888d.toml");
        assert_eq!(
            Config::load(&p).unwrap(),
            Config::default(),
            "missing = defaults"
        );
        let mut c = Config::default();
        c.limits.per_ip = 2;
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p).unwrap(), c);
        let names: Vec<_> = std::fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["web888d.toml"], "no temp file left");
        // the owner's only (password hashes), also over a wider old file
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&p), 0o600);
        let tmp = p.with_file_name(".web888d.toml.tmp");
        std::fs::write(&tmp, "").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
        c.save(&p).unwrap();
        assert_eq!(mode(&p), 0o600);
        std::fs::write(&p, "[[[").unwrap();
        assert!(matches!(Config::load(&p), Err(Error::Parse(..))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn save_through_a_symlink_replaces_its_target() {
        let dir = std::env::temp_dir().join(format!("web888-config-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("etc")).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        let link = dir.join("etc/web888d.toml");
        std::os::unix::fs::symlink("../config/web888d.toml", &link).unwrap();
        let mut c = Config::default();
        c.limits.per_ip = 3;
        c.save(&link).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(Config::load(&dir.join("config/web888d.toml")).unwrap(), c);
        assert_eq!(Config::load(&link).unwrap(), c);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hpsdr_answers_the_lan_by_default() {
        let h = Hpsdr::default();
        let ok = |s: &str| h.allow.iter().any(|n| n.contains(s.parse().unwrap()));
        for lan in [
            "127.0.0.1",
            "10.1.2.3",
            "172.20.0.1",
            "192.168.1.9",
            "169.254.1.1",
            "::1",
            "fd00::5",
            "fe80::1",
        ] {
            assert!(ok(lan), "{lan}");
        }
        for wan in ["192.0.2.7", "203.0.113.9", "2001:db8::1", "172.32.0.1"] {
            assert!(!ok(wan), "{wan}");
        }
        assert!(!h.atten);
        assert_eq!(
            Config::parse(&Config::default().to_toml()).unwrap().hpsdr,
            h
        );
    }

    #[test]
    fn syslog_servers_are_one_host() {
        let s = |v: &str| Syslog {
            server: v.into(),
            ..Default::default()
        };
        assert!(s("").server_ok() && s(" logs.example:514 ").server_ok());
        assert!(s("[2001:db8::1]:514").server_ok());
        for bad in ["a b", "logs.example\nProtocol=tcp", "x\ty", "x\u{1b}"] {
            assert!(!s(bad).server_ok(), "{bad:?}");
        }
    }

    #[test]
    fn networks_parse_and_match() {
        let n: IpNet = "10.0.0.0/8".parse().unwrap();
        assert!(n.contains("10.200.3.4".parse().unwrap()));
        assert!(!n.contains("11.0.0.1".parse().unwrap()));
        // a v4 peer seen on a v6 socket
        assert!(n.contains("::ffff:10.1.2.3".parse().unwrap()));
        let one: IpNet = "192.0.2.7".parse().unwrap();
        assert!(one.contains("192.0.2.7".parse().unwrap()));
        assert!(!one.contains("192.0.2.8".parse().unwrap()));
        let v6: IpNet = "fd00::/8".parse().unwrap();
        assert!(v6.contains("fd12::1".parse().unwrap()));
        assert!(!v6.contains("10.0.0.1".parse().unwrap()));
        let all: IpNet = "0.0.0.0/0".parse().unwrap();
        assert!(all.contains("203.0.113.9".parse().unwrap()));
        for bad in ["10.0.0.0/33", "nonsense", "10.0.0.0/x"] {
            assert!(bad.parse::<IpNet>().is_err(), "{bad}");
        }
        let c =
            Config::parse("[web]\ntrusted_proxies = [\"127.0.0.1\", \"10.0.0.0/8\"]\n").unwrap();
        assert_eq!(c.web.trusted_proxies.len(), 2);
        assert_eq!(Config::parse(&c.to_toml()).unwrap(), c);
        assert!(Config::parse("[web]\ntrusted_proxies = [\"x\"]\n").is_err());
    }

    #[test]
    fn changes_are_classified() {
        let a = Config::default();
        let mut b = a.clone();
        assert_eq!(a.changes(&b), Changes::default());
        b.limits.per_ip = 1;
        b.web.wf_budget = 10;
        b.web.metrics = true;
        b.web.metrics_allow = vec!["10.0.0.0/8".parse().unwrap()];
        b.web.trusted_proxies = vec!["10.0.0.1".parse().unwrap()];
        b.web.allowed_origins = vec!["https://tdoa.example.org".into()];
        b.radio.atten_db = 10.0;
        b.limits.max_sessions = 5;
        assert_eq!(
            a.changes(&b),
            Changes {
                live: true,
                restart: vec![]
            }
        );
        // HPSDR's settings at a restart (its server starts once)
        let mut h = a.clone();
        h.hpsdr.atten = true;
        assert_eq!(a.changes(&h).restart, ["hpsdr"]);
        let mut h = a.clone();
        h.hpsdr.allow.clear();
        assert_eq!(a.changes(&h).restart, ["hpsdr"]);
        b.web.listen = "0.0.0.0:80".into();
        b.radio.backend = Backend::Sim;
        assert_eq!(a.changes(&b).restart, ["radio", "web"]);
    }

    /// A restart still due is listed after later live changes too.
    #[test]
    fn a_pending_restart_stays_listed() {
        let a = Config::default();
        let mut b = a.clone();
        b.web.listen = "0.0.0.0:80".into();
        b.radio.backend = Backend::Sim;
        b.radio.atten_db = 10.0;
        b.hpsdr.atten = true;
        b.timecode.centre_hz += 1.0;
        b.timecode.correct_clock = !a.timecode.correct_clock;
        b.timesync.pool_minutes += 1;
        b.timesync.serve_lan = !a.timesync.serve_lan;
        b.ext_clk.mode = ExtClkMode::In;
        b.limits.per_ip = 9;
        let all = a.changes(&b).restart;
        assert_eq!(all.len(), 6, "{all:?}");
        let run = a.applied(&b);
        // everything live is in, nothing that waits
        assert_eq!(a.changes(&run).restart, Vec::<&str>::new());
        assert_eq!(
            run.changes(&b),
            Changes {
                live: false,
                restart: all.clone()
            }
        );
        // a live change later
        b.limits.per_ip = 3;
        assert_eq!(run.applied(&b).changes(&b).restart, all);
        // and taken back: nothing waits
        assert_eq!(run.changes(&a).restart, Vec::<&str>::new());
    }

    #[test]
    fn skimmer_hours() {
        let s = |h: &str| Skimmer {
            hours: h.into(),
            ..Default::default()
        };
        assert!(s("").runs_at(3));
        assert!(s("18-06").runs_at(23) && s("18-06").runs_at(5) && !s("18-06").runs_at(12));
        assert!(s("6-18").runs_at(12) && !s("6-18").runs_at(18));
    }

    #[test]
    fn skimmers_from_toml() {
        let c: Config = toml::from_str(
            "[station]\ncallsign = \"N0CALL\"\nlocator = \"FN42\"\n\n[[skimmer]]\ndial = 7074000\n\n[[skimmer]]\nmode = \"ft8\"\ndial = 14074000\nhours = \"6-18\"\n",
        )
        .unwrap();
        assert_eq!(c.skimmer.len(), 2);
        assert_eq!(c.skimmer[1].dial, 14_074_000.0);
        assert!(c.skimmer[0].enabled);
        assert_eq!(c.station.callsign, "N0CALL");
    }
}
