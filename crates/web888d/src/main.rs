// SPDX-License-Identifier: GPL-3.0-or-later
//! web888d.
//!
//! `serve`: run the radio (simulated, or the stock driver on a unit) and
//! offer its channels over HPSDR Protocol 1 (UDP 1024) and the web UI
//! (HTTPS/HTTP on 8073):
//!
//!   web888d serve --backend zynqsdr          # on the unit, stock server stopped
//!   web888d serve --backend sim --tone 7.0755e6:-40 --noise
//!   web888d serve --backend iq --iq file:cap.cs8 --iq-freq 10.5e6 --iq-loop
//!   web888d serve --backend iq --iq soapy:driver=hackrf --iq-freq 10.5e6 \
//!     --iq-gain LNA=16 --iq-gain VGA=20     (built with --features soapy)
//!
//! `passwd`: set the admin password (or `--listener`: the shared listener
//! password) in the configuration file; a running server picks it up:
//!
//!   web888d passwd
//!
//! `sim`: one demodulated channel to stdout (raw f32 LE), for listening:
//!
//!   web888d sim --tone 7.0755e6:-40 --noise --tune 7.074e6 --mode usb \
//!     | aplay -t raw -f FLOAT_LE -r 24000 -c 1

mod extclk;

use clap::{Parser, Subcommand, ValueEnum};
use std::io::Write;
use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use web888_config::{Backend, Config, TlsMode};
use web888_core::leases::{Channels, Class, Lease, Policy};
use web888_dsp::chan::{ChannelSpec, Droop, design};
use web888_dsp::demod::{Am, ssb};
use web888_dsp::ols::OverlapSave;
use web888_dsp::{C32, rx_to_c32};
use web888_radio::*;
use web888_sim::*;

#[derive(Parser)]
#[command(version, about = "web888-ng server for the Web-888 SDR")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run one receiver channel on the simulated radio.
    Sim(SimArgs),
    /// Run the radio and serve its channels (HPSDR Protocol 1, web UI).
    Serve(Box<ServeArgs>),
    /// Set the admin password (read from the terminal or stdin).
    Passwd(PasswdArgs),
}

#[derive(clap::Args)]
struct PasswdArgs {
    /// Configuration file to write the password hash to.
    #[arg(long, default_value = web888_config::DEFAULT_PATH)]
    config: PathBuf,
    /// Set the shared listener password instead (a private receiver).
    #[arg(long)]
    listener: bool,
    /// Remove the listener password (an open receiver again).
    #[arg(long, requires = "listener")]
    remove: bool,
}

/// `serve` options. Each overrides its key in the configuration file
/// (`--print-config` shows the result); flags can only switch things on
/// or off as named.
#[derive(clap::Args, Clone)]
struct ServeArgs {
    /// Configuration file (TOML; a missing file means all defaults).
    #[arg(long, default_value = web888_config::DEFAULT_PATH)]
    config: PathBuf,
    /// Print the effective configuration (file + options) and exit.
    #[arg(long)]
    print_config: bool,
    /// Radio: sim (simulated), zynqsdr (/dev/zynqsdr; stop the stock server
    /// first), iq (wideband IQ from an SDR or a recording, --iq ...).
    #[arg(long)]
    backend: Option<Backend>,
    /// Safe mode: the web and admin pages (settings, logs, OS updates)
    /// without the radio: no hardware touched, no skimmers, uploads, DX
    /// spots or HPSDR. For a unit whose normal start keeps failing
    /// (web888-ng-os docs/safe-mode.md).
    #[arg(long)]
    safe: bool,
    /// Bitstream to load first (zynqsdr backend): a path, `auto` for the
    /// image's channelizer for the band (web888-ng-os, /usr/share/web888)
    /// or else `standard`, `standard` for the band's standard file in
    /// /usr/share/web888 or else the stock one on the SD card,
    /// `channelizer` for the image's channelizer for the band, or `none`
    /// if it's already loaded.
    #[arg(long)]
    bitstream: Option<String>,
    /// Band (zynqsdr backend): hf, or vhf (the VHF path, a 98.304 MHz ADC
    /// clock, 98.304..147.456 MHz undersampled).
    #[arg(long)]
    band: Option<web888_config::Band>,
    /// EXPERIMENTAL (test unit only): reprogram the Si5351 ADC clock to this
    /// frequency before loading the bitstream. Default: keep the FSBL setting.
    #[arg(long)]
    si5351_adc: Option<f64>,
    /// RX channels from the channelizer's bins: how many (backend iq: its
    /// software bank; zynqsdr: the channelizer bitstream, all its tuner has by default).
    #[arg(long)]
    bins: Option<usize>,
    /// Bins mode: run the zoomed waterfalls' FFTs here even when the
    /// source has a zoom engine.
    #[arg(long)]
    no_zoom_engine: bool,
    /// HPSDR Protocol 1 listen address [0.0.0.0:1024].
    #[arg(long)]
    hpsdr: Option<String>,
    /// Board id reported to HPSDR clients (1 = Hermes, 5 = Orion, 6 = Hermes-Lite).
    #[arg(long)]
    hpsdr_board: Option<u8>,
    /// Receivers offered to HPSDR clients (max 7; each takes an RX channel
    /// lease while the client streams, limits.hpsdr_channels at most).
    #[arg(long)]
    hpsdr_rx: Option<usize>,
    /// Don't serve HPSDR.
    #[arg(long)]
    no_hpsdr: bool,
    /// Web UI listen address, HTTPS and plain HTTP on one port [0.0.0.0:8073].
    #[arg(long)]
    http: Option<String>,
    /// Don't serve the web UI.
    #[arg(long)]
    no_web: bool,
    /// Web UI files [/usr/share/web888d/ui].
    #[arg(long)]
    ui_dir: Option<PathBuf>,
    /// TLS certificate and key (PEM); default: a self-signed pair in --state-dir.
    #[arg(long, requires = "tls_key")]
    tls_cert: Option<PathBuf>,
    #[arg(long, requires = "tls_cert")]
    tls_key: Option<PathBuf>,
    /// Plain HTTP only (e.g. behind a TLS-terminating proxy).
    #[arg(long, conflicts_with = "tls_cert")]
    no_tls: bool,
    /// Where web888d keeps state, e.g. the self-signed certificate [/var/lib/web888d].
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Initial web dial frequency in Hz (default: 7.074 MHz if in range).
    #[arg(long)]
    web_freq: Option<f64>,
    /// Most FFTs averaged per waterfall line, a CPU budget [30, 6 on armv7].
    #[arg(long)]
    wf_budget: Option<usize>,
    /// Simulated scene (sim backend): tones FREQ_HZ:DBFS (replaces the file's).
    #[arg(long = "tone", value_parser = parse_tone)]
    tones: Vec<(f64, f64)>,
    #[arg(long)]
    noise: bool,
    /// IQ backend input: `file:PATH` (.cs8 as from hackrf_transfer, .cs16,
    /// .cf32) or `soapy:ARGS` (e.g. soapy:driver=hackrf).
    #[arg(long)]
    iq: Option<String>,
    /// IQ input centre frequency (Hz); the clean band is +-0.45 x rate,
    /// tuning works to +-1.5 x rate (out-of-band signals folded in).
    #[arg(long)]
    iq_freq: Option<f64>,
    /// IQ input sample rate: 122.88 MHz / 8, 16, ..., 256 [7.68e6].
    #[arg(long)]
    iq_rate: Option<f64>,
    /// Device gain element NAME=DB (soapy; repeatable, replaces the file's),
    /// e.g. LNA=16, VGA=20, AMP=0.
    #[arg(long = "iq-gain", value_parser = parse_gain)]
    iq_gains: Vec<(String, f64)>,
    /// Device analog bandwidth in Hz (soapy; default: the driver's choice).
    #[arg(long)]
    iq_bw: Option<f64>,
    /// Device antenna port (soapy).
    #[arg(long)]
    iq_antenna: Option<String>,
    /// Start a file again at its end.
    #[arg(long)]
    iq_loop: bool,
    #[arg(short, long)]
    verbose: bool,
}

impl ServeArgs {
    /// Apply the options given on the command line over `c`.
    fn apply(&self, c: &mut Config) {
        fn set<T: Clone>(dst: &mut T, v: &Option<T>) {
            if let Some(v) = v {
                *dst = v.clone();
            }
        }
        if self.safe {
            // nothing of the hardware, nothing that runs by itself: a
            // silent simulated radio keeps the pages working
            c.radio.backend = Backend::Sim;
            c.radio.sim.tones.clear();
            c.radio.sim.noise = false;
            c.hpsdr.enabled = false;
            c.skimmer.clear();
            c.report.pskreporter = false;
            c.report.wsprnet = false;
            c.dxspots.enabled = false;
            c.freedv.enabled = false;
            web888_web::webcheck::rescue(&mut c.web);
        }
        let r = &mut c.radio;
        if !self.safe {
            set(&mut r.backend, &self.backend);
        }
        set(&mut r.bitstream, &self.bitstream);
        set(&mut r.band, &self.band);
        if self.si5351_adc.is_some() {
            r.si5351_adc = self.si5351_adc;
        }
        if self.bins.is_some() {
            r.bins = self.bins;
        }
        r.zoom_engine &= !self.no_zoom_engine;
        if !self.tones.is_empty() {
            r.sim.tones = self.tones.iter().map(|&(f, l)| [f, l]).collect();
        }
        r.sim.noise |= self.noise;
        if self.iq.is_some() {
            r.iq.source = self.iq.clone();
        }
        if self.iq_freq.is_some() {
            r.iq.freq = self.iq_freq;
        }
        set(&mut r.iq.rate, &self.iq_rate);
        if !self.iq_gains.is_empty() {
            r.iq.gains = self.iq_gains.iter().cloned().collect();
        }
        set(&mut r.iq.bandwidth, &self.iq_bw);
        if self.iq_antenna.is_some() {
            r.iq.antenna = self.iq_antenna.clone();
        }
        r.iq.loop_file |= self.iq_loop;

        let h = &mut c.hpsdr;
        set(&mut h.listen, &self.hpsdr);
        set(&mut h.board, &self.hpsdr_board);
        set(&mut h.receivers, &self.hpsdr_rx);
        if self.no_hpsdr {
            h.enabled = false;
        }

        let w = &mut c.web;
        set(&mut w.listen, &self.http);
        set(&mut w.ui_dir, &self.ui_dir);
        set(&mut w.state_dir, &self.state_dir);
        if self.tls_cert.is_some() {
            w.tls = TlsMode::Files;
            w.tls_cert = self.tls_cert.clone();
            w.tls_key = self.tls_key.clone();
        }
        if self.no_tls {
            w.tls = TlsMode::Off;
        }
        if self.web_freq.is_some() {
            w.default_freq = self.web_freq;
        }
        set(&mut w.wf_budget, &self.wf_budget);
        if self.no_web {
            w.enabled = false;
        }
    }

    /// The configuration file with the command line applied. What the
    /// file has that can't be used is logged and left out.
    fn effective(&self) -> AnyResult<Config> {
        let (mut c, warnings) = Config::load_checked(&self.config)?;
        for w in warnings {
            eprintln!("config: {}: {w}", self.config.display());
        }
        self.apply(&mut c);
        Ok(c)
    }

    /// The configuration to start with: [`Self::effective`]; in safe mode
    /// the defaults when the file can't be read (no admin password then,
    /// so no admin page; the banner and the way in over SSH remain).
    fn starting(&self) -> AnyResult<Config> {
        match self.effective() {
            Err(e) if self.safe => {
                eprintln!("safe mode: {e}: starting with the defaults");
                let mut c = Config::default();
                self.apply(&mut c);
                Ok(c)
            }
            r => r,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Mode {
    Usb,
    Lsb,
    Am,
    Iq,
}

#[derive(clap::Args)]
struct SimArgs {
    /// Tone at the antenna, FREQ_HZ:DBFS (repeatable).
    #[arg(long = "tone", value_parser = parse_tone)]
    tones: Vec<(f64, f64)>,
    /// AM station FREQ_HZ:DBFS (1 kHz tone, 50 % depth; repeatable).
    #[arg(long = "am", value_parser = parse_tone)]
    am: Vec<(f64, f64)>,
    /// Add the typical ADC noise floor.
    #[arg(long)]
    noise: bool,
    /// Hardware NCO frequency (Hz).
    #[arg(long)]
    tune: f64,
    #[arg(long, value_enum, default_value = "usb")]
    mode: Mode,
    /// Hardware output rate (12000/24000/48000).
    #[arg(long, default_value_t = 24_000.0)]
    rate: f64,
    /// Stop after this many seconds (0 = run until killed).
    #[arg(long, default_value_t = 0.0)]
    seconds: f64,
    /// Simulated ADC clock error in ppm.
    #[arg(long, default_value_t = 0.0)]
    ppm: f64,
}

fn parse_tone(s: &str) -> std::result::Result<(f64, f64), String> {
    let (f, l) = s.split_once(':').ok_or("expected FREQ_HZ:DBFS")?;
    Ok((
        f.parse().map_err(|e| format!("{e}"))?,
        l.parse().map_err(|e| format!("{e}"))?,
    ))
}

fn parse_gain(s: &str) -> std::result::Result<(String, f64), String> {
    let (n, g) = s.split_once('=').ok_or("expected NAME=DB")?;
    Ok((n.to_string(), g.parse().map_err(|e| format!("{e}"))?))
}

/// The radio, and in bins mode the tap for waterfalls from the bins.
type Opened = (Box<dyn Radio>, Option<web888_dsp::binrx::BinTap>);

/// `radio`'s bins as `n` RX channels.
fn bin_rx<R: Radio + web888_radio::bins::BinRadio + 'static>(
    radio: R,
    n: usize,
    zoom: bool,
) -> AnyResult<Opened> {
    let mut r = web888_dsp::binrx::BinRx::new(radio, n)?;
    r.set_zoom_engine(zoom);
    let tap = r.tap();
    log_zoom(&tap);
    Ok((Box::new(r), Some(tap)))
}

/// Whether zoomed views use the source's zoom engine.
fn log_zoom(tap: &web888_dsp::binrx::BinTap) {
    if tap.zoom_caps().is_some() {
        eprintln!("bins: zoomed waterfalls from the source's zoom engine");
    }
}

fn open_iq(a: &web888_config::Iq, bins: Option<usize>, zoom: bool) -> AnyResult<Opened> {
    use web888_iq::source::{FileSource, Format, IqSource};
    use web888_iq::{IqConfig, IqRadio};
    let spec = a
        .source
        .as_deref()
        .ok_or("backend iq needs --iq file:PATH or --iq soapy:ARGS ([radio.iq] source)")?;
    let fc = a
        .freq
        .ok_or("backend iq needs --iq-freq, the input centre frequency ([radio.iq] freq)")?;
    let mut cfg = IqConfig::new(fc, a.rate);
    cfg.bins = bins.is_some();
    let src: Box<dyn IqSource> = if let Some(p) = spec.strip_prefix("file:") {
        let path = std::path::Path::new(p);
        let fmt = Format::from_path(path).ok_or("IQ file: use extension .cs8, .cs16 or .cf32")?;
        Box::new(FileSource::open(path, fmt, a.loop_file).map_err(|e| format!("{p}: {e}"))?)
    } else if let Some(args) = spec.strip_prefix("soapy:") {
        open_soapy(args, fc, a)?
    } else {
        return Err("--iq: expected file:PATH or soapy:ARGS".into());
    };
    eprintln!(
        "iq: {spec}, {:.3} MS/s around {:.6} MHz (clean band {:.3}..{:.3} MHz)",
        a.rate / 1e6,
        fc / 1e6,
        (fc - 0.45 * a.rate) / 1e6,
        (fc + 0.45 * a.rate) / 1e6
    );
    let radio = IqRadio::new(cfg, src)?;
    match bins {
        Some(n) => {
            eprintln!("bins: {n} RX channels from the software bank's 30 kHz bins");
            bin_rx(radio, n, zoom)
        }
        None => Ok((Box::new(radio), None)),
    }
}

#[cfg(feature = "soapy")]
fn open_soapy(
    args: &str,
    fc: f64,
    a: &web888_config::Iq,
) -> AnyResult<Box<dyn web888_iq::source::IqSource>> {
    use web888_iq::source::{SoapyConfig, SoapySource};
    let c = SoapyConfig {
        args: args.to_string(),
        center_hz: fc,
        rate_hz: a.rate,
        bandwidth_hz: a.bandwidth,
        gains: a.gains.iter().map(|(k, v)| (k.clone(), *v)).collect(),
        antenna: a.antenna.clone(),
    };
    Ok(Box::new(
        SoapySource::open(&c).map_err(|e| format!("soapy:{args}: {e}"))?,
    ))
}

#[cfg(not(feature = "soapy"))]
fn open_soapy(
    _: &str,
    _: f64,
    _: &web888_config::Iq,
) -> AnyResult<Box<dyn web888_iq::source::IqSource>> {
    Err("this web888d was built without SoapySDR (cargo build --features soapy)".into())
}

fn main() {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Sim(a) => {
            if let Err(e) = run_sim(a) {
                eprintln!("web888d: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Serve(a) => {
            if let Err(e) = run_serve(*a) {
                eprintln!("web888d: {e}");
                std::process::exit(1);
            }
        }
        Cmd::Passwd(a) => {
            if let Err(e) = run_passwd(a) {
                eprintln!("web888d: {e}");
                std::process::exit(1);
            }
        }
    }
}

type AnyResult<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Read a line from stdin; without echo, after `prompt`, on a terminal.
fn read_password(prompt: &str) -> AnyResult<String> {
    // SAFETY: isatty/tcgetattr/tcsetattr on fd 0 with a zeroed termios
    let tty = unsafe { libc::isatty(0) } == 1;
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    if tty {
        eprint!("{prompt}");
        unsafe {
            libc::tcgetattr(0, &mut old);
            let mut t = old;
            t.c_lflag &= !libc::ECHO;
            libc::tcsetattr(0, libc::TCSANOW, &t);
        }
    }
    let mut line = String::new();
    let r = std::io::stdin().read_line(&mut line);
    if tty {
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &old) };
        eprintln!();
    }
    r?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn run_passwd(a: PasswdArgs) -> AnyResult<()> {
    use web888_web::auth;
    let mut c = Config::load(&a.config)?;
    let what = if a.listener { "listener" } else { "admin" };
    if a.remove {
        c.auth.listener_hash = None;
    } else {
        let pw = read_password(&format!("New {what} password: "))?;
        // SAFETY: isatty has no preconditions
        if unsafe { libc::isatty(0) } == 1 && read_password("Again: ")? != pw {
            return Err("the passwords differ".into());
        }
        let min = if a.listener { 1 } else { auth::ADMIN_MIN_LEN };
        if pw.chars().count() < min {
            return Err(format!("the {what} password needs at least {min} characters").into());
        }
        let h = auth::hash(&pw);
        if a.listener {
            c.auth.listener_hash = Some(h);
        } else {
            c.auth.admin_hash = Some(h);
        }
    }
    c.save(&a.config)?;
    eprintln!(
        "{what} password {} in {}",
        if a.remove { "removed" } else { "set" },
        a.config.display()
    );
    Ok(())
}

/// A first admin password put on the SD card: applied at start, then the
/// file is deleted (also a way back in after a forgotten password). Where
/// it can't be deleted (the image mounts /boot read-only), a fingerprint
/// in the state directory remembers it was applied, so it isn't applied
/// again over a password changed since; a file with new content is.
const FIRST_PASSWORD: &str = "/boot/web888d-admin";
const FIRST_PASSWORD_SEEN: &str = "boot-admin-applied";

fn first_password(
    p: &std::path::Path,
    config: &std::path::Path,
    state_dir: &std::path::Path,
) -> AnyResult<()> {
    let Ok(s) = std::fs::read_to_string(p) else {
        return Ok(());
    };
    let seen = state_dir.join(FIRST_PASSWORD_SEEN);
    if std::fs::read_to_string(&seen).is_ok_and(|h| web888_web::auth::verify(h.trim(), &s)) {
        return Ok(());
    }
    let pw = s.lines().next().unwrap_or("").trim_end_matches('\r');
    if pw.chars().count() < web888_web::auth::ADMIN_MIN_LEN {
        eprintln!(
            "auth: {}: too short (at least {} characters), ignored",
            p.display(),
            web888_web::auth::ADMIN_MIN_LEN
        );
    } else {
        let mut c = Config::load(config)?;
        c.auth.admin_hash = Some(web888_web::auth::hash(pw));
        c.save(config)?;
        eprintln!("auth: admin password set from {}", p.display());
    }
    if let Err(e) = std::fs::remove_file(p) {
        std::fs::create_dir_all(state_dir)?;
        std::fs::write(&seen, web888_web::auth::hash(&s))?;
        eprintln!(
            "auth: can't delete {} ({e}); it won't be applied again unless it changes",
            p.display()
        );
    }
    Ok(())
}

/// The station as reported: the configured one, with the board GPS
/// fix's locator once there is one (`[gps] locator`).
fn station(
    c: &Config,
    gps: &std::sync::Mutex<web888_skim::fixloc::FixLocator>,
) -> web888_config::Station {
    let mut s = c.station.clone();
    if c.locator_from_gps()
        && let Some(l) = gps.lock().unwrap().locator.clone()
    {
        s.locator = l;
    }
    s
}

/// Background decoders: bands from the config (and its reloads), run in
/// their UTC hours; spots are logged.
fn start_skimmers(
    cfg: &Config,
    live: &tokio::sync::watch::Receiver<Arc<Config>>,
    channels: Arc<Channels>,
    pool: Arc<web888_core::pool::DspPool>,
    rx_rate: f64,
    radio_live: bool,
    rf: std::ops::RangeInclusive<f64>,
) -> AnyResult<web888_web::session::Skim> {
    let threads = pool.workers();
    let sk = web888_skim::Skimmers::new(channels, pool, rx_rate, radio_live, rf, threads)?;
    sk.set_offset(cfg.radio.freq_offset_hz);
    let hour = || {
        (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            / 3600
            % 24) as u32
    };
    // before the bands start, so syslog and MQTT have their start events
    {
        let live = live.clone();
        web888_skim::syslog::spawn(sk.bus.clone(), move || live.borrow().syslog.clone())?;
    }
    {
        let live = live.clone();
        web888_skim::mqtt::spawn(sk.bus.clone(), move || live.borrow().mqtt.clone())?;
    }
    sk.apply(&cfg.skimmer, hour());
    if !cfg.skimmer.is_empty() && !radio_live {
        eprintln!(
            "skim: this radio isn't live (a recording or simulation): spots won't be uploaded"
        );
    }
    let mut cfg_rx = live.clone();
    let s = sk.clone();
    std::thread::Builder::new()
        .name("skim-cfg".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(10));
                let c = cfg_rx.borrow_and_update().clone();
                s.apply(&c.skimmer, hour());
            }
        })?;
    let gps = Arc::new(std::sync::Mutex::new(
        web888_skim::fixloc::FixLocator::default(),
    ));
    // the board's GPS (`[gps]`): its fix gives the locator when
    // `[gps] locator` is on
    let board_gps = {
        let (cfg_live, fix_live, gps) = (live.clone(), live.clone(), gps.clone());
        web888_gps::spawn(
            move || cfg_live.borrow().gps.reader(),
            Box::new(move |mode, loc| {
                if !fix_live.borrow().locator_from_gps() {
                    return;
                }
                let mut s = gps.lock().unwrap();
                s.mode = mode;
                if let Some(l) = loc {
                    s.last_fix = Some(web888_skim::unix_now());
                    if s.locator.as_ref() != Some(&l) {
                        s.locator = Some(l.clone());
                        drop(s);
                        web888_skim::events::emit(
                            web888_skim::events::Level::Notice,
                            "gps",
                            format!("locator {l}"),
                        );
                    }
                }
            }),
        )?
    };
    let psk = {
        let (live, gps) = (live.clone(), gps.clone());
        web888_skim::pskreporter::spawn(
            sk.bus.clone(),
            move || {
                let c = live.borrow().clone();
                (station(&c, &gps), c.report.clone())
            },
            env!("CARGO_PKG_VERSION"),
        )?
    };
    let wsprnet = {
        let (live, gps) = (live.clone(), gps.clone());
        web888_skim::wsprnet::spawn(
            sk.bus.clone(),
            move || {
                let c = live.borrow().clone();
                (station(&c, &gps), c.report.clone())
            },
            env!("CARGO_PKG_VERSION"),
        )?
    };
    let mut spots = sk.bus.subscribe();
    std::thread::Builder::new()
        .name("skim-log".into())
        .spawn(move || {
            loop {
                match spots.blocking_recv() {
                    Ok(s) => eprintln!("spot: {}", s.log_line()),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => return,
                }
            }
        })?;
    Ok(web888_web::session::Skim {
        bus: sk.bus.clone(),
        skimmers: Some(sk),
        pskreporter: Some(psk),
        wsprnet: Some(wsprnet),
        fix_locator: Some(gps),
        gps: Some(board_gps),
        live: radio_live,
    })
}

/// The widest waterfall span the UI may ask for (as a decimation): a view
/// is captured at half its decimation (`web888_web::wfsvc`), and no span
/// is wider than the tunable range.
fn wf_span_decim_min(caps: &Caps) -> u16 {
    let width = caps.rf_range.end() - caps.rf_range.start();
    let mut d = (2 * caps.wf_decim_min).max(2);
    while d < caps.wf_decim_max && caps.adc_hz / (d as f64) > width {
        d *= 2;
    }
    d
}

fn open_radio(a: &web888_config::Radio, ext_clk: &web888_config::ExtClk) -> AnyResult<Opened> {
    match a.backend {
        Backend::Sim => {
            let mut scene = Scene::new();
            for &[f, l] in &a.sim.tones {
                scene = scene.tone(f, l);
            }
            if a.sim.noise {
                scene = scene.adc_noise();
            }
            Ok((
                Box::new(SimRadio::new(SimConfig::hf(scene, Pacing::RealTime))),
                None,
            ))
        }
        Backend::Iq => open_iq(&a.iq, a.bins, a.zoom_engine),
        Backend::Zynqsdr => {
            use web888_config::Band;
            use web888_zynqsdr::{ZynqConfig, ZynqsdrRadio, bitstream, dev::ZynqsdrDev, si5351};
            only_one(std::path::Path::new(RADIO_LOCK))?;
            let mut cfg = match a.band {
                Band::Hf => ZynqConfig::default(),
                Band::Vhf => ZynqConfig::vhf(),
            };
            // the ADC clock: as configured, the band's, or for HF the
            // FSBL's/U-Boot's 122.88 MHz back if a VHF run (or one from
            // the 10 MHz reference) left another
            let left = std::fs::read_to_string(ADC_CLOCK_MARK).ok().and_then(|s| {
                let mut w = s.split_whitespace();
                let f = w.next()?.parse::<f64>().ok()?;
                Some((f, w.next() == Some("ext")))
            });
            let ext_in = ext_clk.mode == web888_config::ExtClkMode::In;
            let clock = match (a.si5351_adc, a.band) {
                (Some(f), _) => Some(f),
                (None, Band::Vhf) => Some(web888_zynqsdr::ADC_HZ_VHF),
                (None, Band::Hf) if ext_in => Some(ADC_HZ_HF),
                (None, Band::Hf) => left
                    .filter(|&(f, ext)| f != ADC_HZ_HF || ext)
                    .map(|_| ADC_HZ_HF),
            };
            let program_adc = |f: f64, ext: bool| -> AnyResult<f64> {
                let f_ref = if ext {
                    si5351::EXT_REF_HZ
                } else {
                    si5351::REF_HZ
                };
                let p = si5351::plan(f, f_ref).ok_or("no Si5351 plan for that frequency")?;
                si5351::program("/dev/i2c-0", &p).map_err(|e| format!("si5351: {e}"))?;
                eprintln!(
                    "si5351: CLK0 {:.3} Hz from {} (PLLA {}+{}/{}, MS0 {})",
                    p.out_hz,
                    if ext {
                        "10 MHz on EXT CLK"
                    } else {
                        "the board's oscillator"
                    },
                    p.pll.a,
                    p.pll.b,
                    p.pll.c,
                    p.ms.a
                );
                // for the next start (/run: until a reboot, which sets
                // 122.88 MHz from the oscillator again)
                let mark = std::path::Path::new(ADC_CLOCK_MARK);
                if let Err(e) = mark
                    .parent()
                    .map_or(Ok(()), std::fs::create_dir_all)
                    .and_then(|()| {
                        std::fs::write(
                            mark,
                            format!("{}{}\n", p.out_hz, if ext { " ext" } else { "" }),
                        )
                    })
                {
                    eprintln!(
                        "si5351: {ADC_CLOCK_MARK}: {e} (a later HF start won't restore 122.88 MHz)"
                    );
                }
                Ok(p.out_hz)
            };
            if let Some(f) = clock {
                if ext_in {
                    // the connector is an input now: CLK2 off and high
                    // impedance before the switch
                    if let Err(e) =
                        si5351::Bus::open("/dev/i2c-0").and_then(|mut b| b.clk2_off(true))
                    {
                        eprintln!("ext_clk: CLK2 off: {e}");
                    }
                }
                cfg.adc_hz = program_adc(f, ext_in)?;
                if cfg.adc_hz < 100e6 {
                    cfg.variant = Variant::Vhf; // stock rule: ADC < 100 MHz uses the VHF bitstream
                }
            }
            let image = std::path::Path::new(bitstream::IMAGE_DIR);
            let bit = match a.bitstream.as_str() {
                "none" => None,
                "auto" => Some(bitstream::auto_path(cfg.variant, &[image])),
                "standard" => Some(bitstream::standard_path(cfg.variant, &[image])),
                "channelizer" => Some(image.join(bitstream::channelizer_name(cfg.variant))),
                p => Some(std::path::PathBuf::from(p)),
            };
            if a.band == Band::Vhf {
                eprintln!(
                    "band: VHF, {:.3}..{:.3} MHz (the VHF path, Nyquist zone {})",
                    cfg.rf_base(cfg.adc_hz) / 1e6,
                    (cfg.rf_base(cfg.adc_hz) + cfg.adc_hz / 2.0) / 1e6,
                    cfg.nyquist_zone
                );
            }
            if let Some(bit) = bit {
                use std::path::Path;
                let (n, via) = if bitstream::has_devcfg() {
                    (
                        bitstream::load(&bit, Path::new(bitstream::XDEVCFG)),
                        "devcfg",
                    )
                } else {
                    let n = bitstream::load_fpga_mgr(
                        &bit,
                        Path::new(bitstream::FPGA_MGR),
                        Path::new(bitstream::FW_DIR),
                        bitstream::FW_NAME,
                    );
                    (n, "fpga_manager")
                };
                let n = n.map_err(|e| format!("loading {} ({via}): {e}", bit.display()))?;
                eprintln!("bitstream: {} ({n} bytes, {via})", bit.display());
            }
            let mut dev = ZynqsdrDev::open(ZynqsdrDev::PATH)
                .map_err(|e| format!("{}: {e} (is the stock server running?)", ZynqsdrDev::PATH))?;
            if let Some(f) = clock.filter(|_| ext_in) {
                cfg.ext_ref = ext_ref_locks(&mut dev);
                if cfg.ext_ref {
                    eprintln!("ext_clk: the ADC clock is made from the 10 MHz on EXT CLK");
                } else {
                    eprintln!(
                        "ext_clk: no lock to EXT CLK ([ext_clk] mode = \"in\": is 10 MHz connected?): the board's oscillator instead"
                    );
                    cfg.adc_hz = program_adc(f, false)?;
                }
                web888_web::extclk::update(|s| {
                    s.reference = if cfg.ext_ref { "ext" } else { "board" };
                    s.ref_fallback = !cfg.ext_ref;
                });
            } else {
                web888_web::extclk::update(|_| {});
            }
            let radio = ZynqsdrRadio::new(dev, cfg)?;
            let sig = radio.identity().signature;
            if web888_zynqsdr::is_channelizer(sig)
                && a.bins.is_none()
                && radio.caps().rx_channels > 0
            {
                eprintln!(
                    "bins tuner: {} RX channels at 12 kS/s from the channelizer; its bins for the waterfall",
                    radio.caps().rx_channels
                );
                let mut r = web888_dsp::binrx::BinRx::tap_only(radio)?;
                r.set_zoom_engine(a.zoom_engine);
                let tap = r.tap();
                log_zoom(&tap);
                Ok((Box::new(r), Some(tap)))
            } else if web888_zynqsdr::is_channelizer(sig) {
                let n = a.bins.unwrap_or(32);
                eprintln!("bins: {n} RX channels from the channelizer bitstream");
                bin_rx(radio, n, a.zoom_engine)
            } else if a.bins.is_some() {
                Err(format!("bins: needs the channelizer bitstream (signature 0x{sig:08x})").into())
            } else {
                Ok((Box::new(radio), None))
            }
        }
    }
}

/// Held by the web888d that uses the board's radio.
const RADIO_LOCK: &str = "/run/web888/radio.lock";

/// Takes the lock at `path` until the process ends; an error if another
/// process has it. The driver refuses a second user too, but only once
/// the clock chip and the FPGA are programmed anew, under the first one.
/// Where the lock can't be made at all, only the driver's check is left.
fn only_one(path: &std::path::Path) -> AnyResult<()> {
    static HELD: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();
    if HELD.get().is_some() {
        return Ok(());
    }
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path);
    let f = match f {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{}: {e} (no check for another web888d)", path.display());
            return Ok(());
        }
    };
    match f.try_lock() {
        Ok(()) => {
            let _ = HELD.set(f);
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err("another web888d uses the radio (stop it first)".into());
        }
        Err(std::fs::TryLockError::Error(e)) => {
            eprintln!("{}: {e} (no check for another web888d)", path.display());
        }
    }
    Ok(())
}

/// The ADC clock web888d last programmed (Hz), until a reboot.
const ADC_CLOCK_MARK: &str = "/run/web888/adc-clock";

/// The clock chip's reference switched to EXT CLK (`CLK_SET 0`, with
/// CLK0 already planned from 10 MHz): whether PLLA locks to it. If not
/// (nothing connected: the PLL runs free, once ~188 MHz out) the board's
/// oscillator is selected again (`CLK_SET 1`) and false returned.
fn ext_ref_locks(dev: &mut web888_zynqsdr::dev::ZynqsdrDev) -> bool {
    use web888_zynqsdr::abi::CLK_SET;
    use web888_zynqsdr::dev::Device;
    use web888_zynqsdr::si5351;
    let locked = dev.set(CLK_SET, 0).is_ok()
        && si5351::Bus::open("/dev/i2c-0").is_ok_and(|mut b| {
            // AN619: lock within ~10 ms of a PLL reset; then steady
            let _ = b.write(177, 0x20);
            let mut good = 0;
            for _ in 0..30 {
                std::thread::sleep(std::time::Duration::from_millis(10));
                match b.read(0) {
                    Ok(r) if r & (si5351::SYS_INIT | si5351::LOL_A) == 0 => good += 1,
                    _ => good = 0,
                }
                if good >= 10 {
                    return true;
                }
            }
            false
        });
    if !locked {
        let _ = dev.set(CLK_SET, 1);
    }
    locked
}

fn eth0_mac() -> [u8; 6] {
    let mut mac = [0x02, 0, 0, 0x88, 0x88, 0x01];
    if let Ok(s) = std::fs::read_to_string("/sys/class/net/eth0/address") {
        for (k, b) in s.trim().split(':').take(6).enumerate() {
            mac[k] = u8::from_str_radix(b, 16).unwrap_or(0);
        }
    }
    mac
}

/// Set by SIGHUP: reload the configuration now.
static RELOAD: AtomicBool = AtomicBool::new(false);

extern "C" fn on_sighup(_: libc::c_int) {
    RELOAD.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Applies the configuration file to the running server: settings that
/// apply at once go out through `tx`, the others are logged as needing a
/// restart.
struct Reloader {
    args: ServeArgs,
    running: std::sync::Mutex<Config>,
    tx: tokio::sync::watch::Sender<Arc<Config>>,
    channels: Arc<Channels>,
    hw: mpsc::Sender<web888_hw::HwCmd>,
}

impl Reloader {
    fn reload(&self) -> std::result::Result<(), String> {
        let new = self.args.effective().map_err(|e| e.to_string())?;
        let mut running = self.running.lock().unwrap();
        let ch = running.changes(&new);
        if !ch.restart.is_empty() {
            eprintln!(
                "config: changes to [{}] take effect after a restart",
                ch.restart.join("], [")
            );
        }
        if new.radio.atten_db != running.radio.atten_db {
            eprintln!("config: RF attenuator {} dB", new.radio.atten_db);
            let _ = self.hw.send(web888_hw::HwCmd::Atten {
                db: new.radio.atten_db,
            });
        }
        let (r, n) = (&running.radio, &new.radio);
        if (n.adc_dither, n.adc_pga) != (r.adc_dither, r.adc_pga) {
            eprintln!("config: ADC dither {}, PGA {}", n.adc_dither, n.adc_pga);
            let _ = self.hw.send(web888_hw::HwCmd::Adc {
                dither: n.adc_dither,
                pga: n.adc_pga,
            });
        }
        // what waits for a restart stays as it runs: the admin page
        // compares with this
        let now = running.applied(&new);
        if ch.live {
            eprintln!("config: reloaded");
            self.channels.set_policy(Policy::from_limits(&now.limits));
            let _ = self.tx.send(Arc::new(now.clone()));
        }
        *running = now;
        Ok(())
    }
}

/// Reload the configuration when the file changes (checked every 2 s) or
/// on SIGHUP. A broken file is logged and ignored.
fn watch_config(r: Arc<Reloader>) {
    // SAFETY: the handler only stores to an atomic
    unsafe { libc::signal(libc::SIGHUP, on_sighup as *const () as libc::sighandler_t) };
    let mtime = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut seen = mtime(&r.args.config);
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let now = mtime(&r.args.config);
        let hup = RELOAD.swap(false, std::sync::atomic::Ordering::Relaxed);
        if now == seen && !hup {
            continue;
        }
        seen = now;
        if let Err(e) = r.reload() {
            eprintln!("config: not reloaded: {e}");
        }
    }
}

/// The HPSDR server's host: one RX channel lease per receiver while the
/// client streams; receivers without a channel get zeros.
struct HpsdrHost {
    channels: Arc<Channels>,
    hw: mpsc::Sender<web888_hw::HwCmd>,
    /// Each receiver's frequency, kept while it has no lease.
    hz: Vec<f64>,
    leases: Vec<Lease>,
}

impl web888_hpsdr::server::Host for HpsdrHost {
    fn control(&mut self, c: web888_hpsdr::server::Control) {
        use web888_hpsdr::server::Control;
        match c {
            Control::Tune { rx, hz } => {
                if let Some(f) = self.hz.get_mut(rx) {
                    *f = hz;
                }
                if let Some(l) = self.leases.get(rx) {
                    l.tune(hz);
                }
            }
            Control::Atten { db } => {
                let _ = self.hw.send(web888_hw::HwCmd::Atten { db });
            }
            Control::Receivers(n) => {
                let n = n.min(self.hz.len());
                self.leases.truncate(n);
                while self.leases.len() < n {
                    let rx = self.leases.len();
                    let l = self.channels.acquire(
                        Class::Protocol,
                        &format!("hpsdr rx{rx}"),
                        self.hz[rx],
                    );
                    if l.channel().is_none() {
                        eprintln!("hpsdr: rx{rx} waits for a channel (zeros until then)");
                    }
                    self.leases.push(l);
                }
            }
        }
    }

    fn channel(&mut self, rx: usize) -> Option<usize> {
        self.leases.get(rx)?.channel()
    }
}

fn run_serve(a: ServeArgs) -> AnyResult<()> {
    use web888_hpsdr::{proto::Board, server};
    raise_nofile(8192);
    exit_when_a_worker_dies();
    if !a.print_config {
        let r = first_password(
            std::path::Path::new(FIRST_PASSWORD),
            &a.config,
            &a.starting()?.web.state_dir,
        );
        match r {
            Err(e) if a.safe => eprintln!("safe mode: the first admin password: {e}"),
            r => r?,
        }
    }
    let cfg = if a.print_config {
        a.effective()?
    } else {
        a.starting()?
    };
    if a.safe {
        web888_web::safe::enter(&web888_web::safe::default_file());
        let why = web888_web::safe::state()
            .map(|s| s.reason.as_str())
            .unwrap_or("");
        eprintln!("safe mode: no radio, skimmers, uploads or HPSDR ({why})");
    }
    if a.print_config {
        print!("{}", cfg.to_toml());
        return Ok(());
    }
    if std::fs::metadata(&a.config).is_ok() {
        eprintln!("config: {}", a.config.display());
    } else {
        eprintln!("config: {} not found, using defaults", a.config.display());
    }
    let (mut radio, bin_tap) = open_radio(&cfg.radio, &cfg.ext_clk)?;
    let caps = radio.caps();
    let id = radio.identity();
    eprintln!(
        "radio: {} signature {:#010x}, {} RX / {} WF channels, ADC {:.0} Hz",
        id.backend, id.signature, caps.rx_channels, caps.wf_channels, caps.adc_hz
    );
    web888_web::metrics::set_info(vec![(
        "signature".into(),
        format!("{:#010x}", id.signature),
    )]);
    // HPSDR P1 is served at 48 kS/s; the web audio chain decimates from it
    // bins mode: RX at the bins' frame rate, no resampler in BinRx (HPSDR
    // resamples its receivers to 48 kS/s)
    let r2 = if caps.rx_r2.start() == caps.rx_r2.end() {
        *caps.rx_r2.start() // one rate only (the bins tuner's)
    } else {
        match &bin_tap {
            Some(t) => r2_for_rate(caps.adc_hz, t.caps().frame_rate),
            None => r2_for_rate(caps.adc_hz, 48_000.0),
        }
    };
    radio.set_rx_rate(r2)?;

    let stop = Arc::new(AtomicBool::new(false));
    let status = Arc::new(web888_hw::HwStatus::default());
    let (ctl_tx, ctl_rx) = mpsc::channel();
    let channels = Channels::new(
        caps.rx_channels,
        Policy::from_limits(&cfg.limits),
        ctl_tx.clone(),
    );
    let (live_tx, live_rx) = tokio::sync::watch::channel(Arc::new(cfg.clone()));
    let reloader = Arc::new(Reloader {
        args: a.clone(),
        running: std::sync::Mutex::new(cfg.clone()),
        tx: live_tx,
        channels: channels.clone(),
        hw: ctl_tx.clone(),
    });
    if cfg.radio.atten_db != 0.0 {
        ctl_tx.send(web888_hw::HwCmd::Atten {
            db: cfg.radio.atten_db,
        })?;
    }
    if cfg.radio.adc_dither || cfg.radio.adc_pga {
        ctl_tx.send(web888_hw::HwCmd::Adc {
            dither: cfg.radio.adc_dither,
            pga: cfg.radio.adc_pga,
        })?;
    }
    {
        let r = reloader.clone();
        std::thread::Builder::new()
            .name("config".into())
            .spawn(move || watch_config(r))?;
    }

    let mut threads = Vec::new();
    let mut edge_utc: Option<web888_hw::EdgeUtc> = None;
    let pool = Arc::new(web888_core::pool::DspPool::per_cpu(&ctl_tx)?);
    eprintln!("dsp: {} pool workers", pool.workers());
    let skim = start_skimmers(
        &cfg,
        &live_rx,
        channels.clone(),
        pool.clone(),
        rx_rate(caps.adc_hz, r2),
        id.live,
        caps.rf_range.clone(),
    )?;
    if cfg.hpsdr.enabled {
        let h = &cfg.hpsdr;
        let (sub, blk_rx, _drops) = web888_hw::Subscriber::new(64);
        ctl_tx.send(web888_hw::HwCmd::SubscribeRx(sub))?;
        let sock = UdpSocket::bind(&h.listen).map_err(|e| format!("bind {}: {e}", h.listen))?;
        let max_rx = h.receivers.min(caps.rx_channels).min(7);
        let scfg = server::Config {
            board: Board {
                mac: eth0_mac(),
                code_version: 1,
                board_id: h.board,
            },
            max_rx,
            rx_rate: rx_rate(caps.adc_hz, r2),
            atten: h.atten,
        };
        let allow = h.allow.clone();
        let mut srv = server::Server::new(sock, scfg)?
            .with_allow(move |ip| allow.iter().any(|n| n.contains(ip)));
        eprintln!(
            "hpsdr: listening on {} ({max_rx} receivers)",
            srv.local_addr()?
        );
        let srv_stop = stop.clone();
        let host = HpsdrHost {
            channels: channels.clone(),
            hw: ctl_tx.clone(),
            hz: vec![7_074_000.0; max_rx],
            leases: Vec::new(),
        };
        threads.push(
            std::thread::Builder::new()
                .name("hpsdr".into())
                .spawn(move || srv.run(blk_rx, host, srv_stop))?,
        );
    }

    if cfg.web.enabled {
        let w = &cfg.web;
        let rf = caps.rf_range.clone();
        let shared = Arc::new(web888_web::session::Shared {
            status: status.clone(),
            radio: web888_web::proto::RadioInfo {
                backend: id.backend.into(),
                variant: format!("{:?}", caps.variant).to_lowercase(),
                adc_hz: caps.adc_hz,
                rx_rate: rx_rate(caps.adc_hz, r2),
                rf_lo: *rf.start(),
                rf_hi: *rf.end(),
                wf_decim_min: wf_span_decim_min(&caps),
                wf_decim_max: caps.wf_decim_max,
                freq_offset_hz: cfg.radio.freq_offset_hz,
            },
            channels: channels.clone(),
            waterfalls: match bin_tap {
                Some(tap) => web888_web::wfsvc::Waterfalls::from_bins(
                    tap,
                    caps.adc_hz,
                    ctl_tx.clone(),
                    pool.clone(),
                ),
                None => web888_web::wfsvc::Waterfalls::new(
                    caps.wf_channels,
                    caps.adc_hz,
                    caps.wf_block,
                    ctl_tx.clone(),
                    pool.clone(),
                ),
            },
            pool,
            rx_r2: r2,
            live: live_rx,
            ips: Default::default(),
            sessions: Default::default(),
            next_session: Default::default(),
            users: Default::default(),
            admin: web888_web::admin::Admin::new(web888_web::admin::Hooks {
                config_path: Some(a.config.clone()),
                reload: Some(Box::new(move || reloader.reload())),
                restart: Some(Box::new(|| {
                    eprintln!("web888d: restart requested by the admin");
                    // non-zero: systemd's Restart=on-failure starts it again
                    std::process::exit(75);
                })),
                overlay: Some(Box::new({
                    let a = a.clone();
                    move |c| a.apply(c)
                })),
            }),
            skim: Some(skim),
            limit_unit: Duration::from_secs(60),
            kiwi: Default::default(),
        });
        let acceptor = web888_web::Tls::from_config(w)
            .map_err(Into::into)
            .and_then(|t| web888_web::tls::acceptor(&t));
        let acceptor = match acceptor {
            Err(e) if a.safe => {
                eprintln!("safe mode: tls: {e}: using a self-signed certificate");
                web888_web::tls::acceptor(&web888_web::Tls::SelfSigned(w.state_dir.clone()))
            }
            r => r,
        }
        .map_err(|e| format!("tls: {e}"))?;
        // One worker: two (one per core) spent ~2 % of both cores parking
        // and waking each other; blocking work (password hashing, RAUC,
        // logs) goes to the blocking pool either way.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("web")
            .enable_all()
            .build()?;
        let bind = |at: &str| {
            rt.block_on(tokio::net::TcpListener::bind(at))
                .map_err(|e| format!("bind {at}: {e}"))
        };
        let listener = match bind(&w.listen) {
            Err(e) if a.safe => {
                let to = web888_web::webcheck::FALLBACK;
                eprintln!("safe mode: {e}: using {to}");
                bind(to)
            }
            r => r,
        }?;
        eprintln!(
            "web: {}://{} (UI from {})",
            if acceptor.is_some() { "https" } else { "http" },
            listener.local_addr()?,
            w.ui_dir.display()
        );
        // live DX spots (`[dxspots]`): one connection, on this runtime
        rt.spawn(web888_web::dxspots::run(
            shared.live.clone(),
            shared.radio.rf_lo,
            shared.radio.rf_hi,
        ));
        // ADC overload events, with the channelizer's spectrum when there is one
        web888_web::ovl::spawn(
            shared.status.clone(),
            shared.waterfalls.tap().cloned(),
            shared.live.clone(),
            ctl_tx.clone(),
        )?;
        // LF time-code stations (`[timecode]`)
        {
            let c = shared.live.borrow().clone();
            // the state directory as given (`--state-dir` over the file's)
            web888_web::tcmon::spawn(
                &shared,
                c.timecode.clone(),
                &c.station.locator,
                w.state_dir.clone(),
                ctl_tx.clone(),
            )?;
            // their offsets to chrony (`[timesync]`)
            if c.timecode.enabled {
                web888_web::timesync::spawn(c.timesync.clone())?;
            }
        }
        // the board's GPS names each PPS stamp's second: the frames' times
        if let Some(g) = shared.skim.as_ref().and_then(|s| s.gps.clone()) {
            edge_utc = Some(Box::new(move |seen| g.lock().unwrap().pps.edge_utc(seen)));
        }
        // the stations on the FreeDV Reporter (`[freedv]`), when asked for
        rt.spawn(web888_web::freedvrep::run(shared.live.clone()));
        // HF propagation forecasts (`[propagation]`)
        let gps = shared.skim.as_ref().and_then(|s| s.fix_locator.clone());
        rt.spawn(web888_web::prop::run(shared.live.clone(), gps));
        rt.spawn(web888_web::spacewx::run(shared.live.clone()));
        // chrony told when the board's GPS stops and comes back
        if let Some(g) = shared.skim.as_ref().and_then(|s| s.gps.clone()) {
            rt.spawn(web888_web::gpschrony::run(shared.live.clone(), g.clone()));
            // is what it says believable
            rt.spawn(web888_web::gpswatch::run(
                shared.live.clone(),
                g,
                w.state_dir.clone(),
            ));
        }
        // the EXT CLK connector's clock out (`[ext_clk]`, zynqsdr)
        if cfg.radio.backend == Backend::Zynqsdr {
            let (live, status, started) =
                (shared.live.clone(), shared.status.clone(), cfg.ext_clk.mode);
            let nominal = caps.adc_hz;
            std::thread::Builder::new()
                .name("ext_clk".into())
                .spawn(move || extclk::run(live, status, nominal, started))?;
        }
        // the clock served to the LAN (`[timesync] serve_lan`)
        rt.spawn(web888_web::ntpserve::run(shared.live.clone()));
        // the system log to the syslog server (`[syslog] system`)
        rt.spawn(web888_web::netlogd::run(
            shared.live.clone(),
            web888_web::netlogd::Paths::default(),
        ));
        // OS releases (`[update]`; only where RAUC is)
        rt.spawn(web888_web::update::run(shared.live.clone()));
        // trusted proxies: all their clients share their address
        let proxies = {
            let live = shared.live.clone();
            Arc::new(move |ip: std::net::IpAddr| {
                live.borrow()
                    .web
                    .trusted_proxies
                    .iter()
                    .any(|n| n.contains(ip))
            })
        };
        let app = web888_web::router(shared, w.ui_dir.clone());
        let web_stop = stop.clone();
        threads.push(
            std::thread::Builder::new()
                .name("web".into())
                .spawn(move || {
                    if let Err(e) =
                        rt.block_on(web888_web::serve_with(listener, app, acceptor, proxies))
                    {
                        eprintln!("web: {e}");
                        web_stop.store(true, std::sync::atomic::Ordering::Relaxed);
                        // a receiver nobody can reach: non-zero, so
                        // systemd's Restart=on-failure starts it again
                        std::process::exit(1);
                    }
                })?,
        );
    }
    drop(ctl_tx);

    let hw = web888_hw::HwLoop {
        radio,
        ctl: ctl_rx,
        stop: stop.clone(),
        status,
        verbose: a.verbose,
        edge_utc,
    };
    web888_core::pool::prefer(web888_core::pool::HW_NICE);
    let res = hw.run();
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    // the web thread runs until the process exits
    drop(threads);
    res.map_err(|e| e.into())
}

/// The soft open-files limit raised toward the hard one (at most `max`):
/// every web connection is a descriptor, and the usual soft 1024 is a
/// small budget next to the connection caps (`web888_web::MAX_CONNS`).
fn raise_nofile(max: u64) {
    // SAFETY: getrlimit/setrlimit with a valid struct
    unsafe {
        let mut r: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) != 0 {
            return;
        }
        let want = (max as libc::rlim_t).min(r.rlim_max);
        if r.rlim_cur < want {
            r.rlim_cur = want;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &r) != 0 {
                eprintln!("open files limit: {}", std::io::Error::last_os_error());
            }
        }
    }
}

/// A DSP pool worker (`dsp0`, `dsp1` ...) or the hardware loop (the main
/// thread) that panics leaves a half-dead receiver: the pool still hands
/// the dead worker jobs, the sessions get silence. After the usual
/// message, exit non-zero so systemd starts it again. Other threads and
/// the web runtime's tasks keep today's behaviour (a panicking session
/// ends alone).
fn exit_when_a_worker_dies() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        let t = std::thread::current();
        let name = t.name().unwrap_or("");
        let worker = name
            .strip_prefix("dsp")
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        if worker || name == "main" {
            eprintln!("web888d: thread {name} died, exiting");
            std::process::exit(70);
        }
    }));
}

fn run_sim(a: SimArgs) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut scene = Scene::new();
    for (f, l) in a.tones {
        scene = scene.tone(f, l);
    }
    for (f, l) in a.am {
        scene = scene.am(f, l, 1000.0, 0.5);
    }
    if a.noise {
        scene = scene.adc_noise();
    }
    let mut cfg = SimConfig::hf(scene, Pacing::RealTime);
    cfg.adc_ppm = a.ppm;
    let mut radio = SimRadio::new(cfg);

    let r2 = r2_for_rate(ADC_HZ_HF, a.rate);
    radio.set_rx_rate(r2)?;
    radio.tune_rx(0, a.tune)?;
    let fs = rx_rate(ADC_HZ_HF, r2);
    let droop = Droop::Rx {
        adc_hz: ADC_HZ_HF,
        r2,
    };
    let spec = match a.mode {
        Mode::Usb | Mode::Iq => ChannelSpec::usb(300.0, 2700.0),
        Mode::Lsb => ChannelSpec::lsb(300.0, 2700.0),
        Mode::Am => ChannelSpec::am(5000.0),
    };
    let taps = design(spec, fs, droop);
    let mut ols = OverlapSave::new(&taps);
    let mut am = Am::new(fs);
    eprintln!(
        "web888d sim: {} channels, {:.0} S/s (r2 {}), NCO {:.3} Hz, {} taps",
        radio.caps().rx_channels,
        fs,
        r2,
        a.tune,
        taps.len()
    );

    let n = radio.caps().rx_channels;
    let mut buf = vec![Iq32::default(); 4096 * n];
    let mut ch = Vec::<C32>::new();
    let mut filt = Vec::<C32>::new();
    let mut audio = Vec::<f32>::new();
    let mut bytes = Vec::<u8>::new();
    let mut out = std::io::stdout().lock();
    let t0 = Instant::now();
    let mut last = Instant::now();
    let mut peak = 0f32;
    loop {
        let got = radio.read_rx(&mut buf)?;
        if got == 0 {
            std::thread::sleep(Duration::from_millis(10));
        } else {
            ch.clear();
            ch.extend((0..got).map(|f| rx_to_c32(buf[f * n])));
            filt.clear();
            ols.process(&ch, &mut filt);
            bytes.clear();
            match a.mode {
                Mode::Iq => {
                    for z in &filt {
                        peak = peak.max(z.norm());
                        bytes.extend_from_slice(&z.re.to_le_bytes());
                        bytes.extend_from_slice(&z.im.to_le_bytes());
                    }
                }
                _ => {
                    audio.clear();
                    match a.mode {
                        Mode::Am => am.process(&filt, &mut audio),
                        _ => ssb(&filt, &mut audio),
                    }
                    for s in &audio {
                        peak = peak.max(s.abs());
                        bytes.extend_from_slice(&s.to_le_bytes());
                    }
                }
            }
            if out.write_all(&bytes).is_err() {
                return Ok(()); // reader went away
            }
        }
        if let Some(p) = radio.pps()? {
            eprintln!("pps: {p} ADC clocks");
        }
        if last.elapsed() >= Duration::from_secs(1) {
            last = Instant::now();
            eprintln!(
                "peak {:6.1} dBFS, overruns {}",
                20.0 * (peak.max(1e-12) as f64).log10(),
                radio.stats().rx_overrun_frames
            );
            peak = 0.0;
        }
        if a.seconds > 0.0 && t0.elapsed().as_secs_f64() >= a.seconds {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use web888_web::auth::verify;

    #[test]
    fn a_second_web888d_is_refused_before_it_touches_the_board() {
        let dir = std::env::temp_dir().join(format!("web888d-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("radio.lock");
        let other = std::fs::File::create(&path).unwrap();
        other.lock().unwrap();
        let e = only_one(&path).unwrap_err().to_string();
        assert!(e.contains("another web888d"), "{e}");
        drop(other);
        only_one(&path).unwrap();
        // held now: nobody else gets it, and asking again is fine
        let other = std::fs::File::open(&path).unwrap();
        assert!(other.try_lock().is_err());
        only_one(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_boot_password_that_cant_be_deleted_applies_once_per_content() {
        let dir = std::env::temp_dir().join(format!("web888d-bootpw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let boot = dir.join("boot");
        std::fs::create_dir_all(&boot).unwrap();
        let file = boot.join("web888d-admin");
        let (config, state) = (dir.join("c.toml"), dir.join("state"));
        let admin = || Config::load(&config).unwrap().auth.admin_hash.unwrap();
        let ro = |on: bool| {
            let mode = if on { 0o555 } else { 0o755 };
            std::fs::set_permissions(&boot, std::fs::Permissions::from_mode(mode)).unwrap();
        };

        std::fs::write(&file, "first-password\n").unwrap();
        ro(true); // as the image's read-only /boot
        first_password(&file, &config, &state).unwrap();
        assert!(verify(&admin(), "first-password"));
        assert!(file.exists());

        // changed since (e.g. in the admin page): the old file doesn't undo it
        let mut c = Config::load(&config).unwrap();
        c.auth.admin_hash = Some(web888_web::auth::hash("changed-later"));
        c.save(&config).unwrap();
        first_password(&file, &config, &state).unwrap();
        assert!(verify(&admin(), "changed-later"));

        // a new file is a reset
        ro(false);
        std::fs::write(&file, "reset-password\n").unwrap();
        ro(true);
        first_password(&file, &config, &state).unwrap();
        assert!(verify(&admin(), "reset-password"));

        // where it can be deleted, it is
        ro(false);
        first_password(&file, &config, &state).unwrap();
        assert!(verify(&admin(), "reset-password"));
        std::fs::write(&file, "deleted-password\n").unwrap();
        first_password(&file, &config, &state).unwrap();
        assert!(!file.exists());
        assert!(verify(&admin(), "deleted-password"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
