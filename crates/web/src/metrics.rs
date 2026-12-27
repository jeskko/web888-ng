// SPDX-License-Identifier: GPL-3.0-or-later
//! `GET /metrics`: the server's state in Prometheus' text format (when
//! `web.metrics` is on). Everything here is a gauge or a counter read at
//! the scrape; the history is the scraper's.
//!
//! What it covers: the build and the radio; sessions by protocol and the
//! channels they lease by class; the DSP pool per worker and per kind of
//! job; waterfall views; the skimmers per band; the uploaders, the GPS and
//! the log sinks; the system (CPU, temperature, memory, file systems) and
//! CPU per thread.

use crate::session::Shared;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::SystemTime;
use web888_core::leases::Class;
use web888_core::pool::JobKind;

/// Frames a protocol's sessions dropped (their client too slow).
#[derive(Default)]
pub struct Drops {
    pub audio: AtomicU64,
    pub wf: AtomicU64,
}

impl Drops {
    const fn new() -> Self {
        Drops {
            audio: AtomicU64::new(0),
            wf: AtomicU64::new(0),
        }
    }
}

pub static WEB: Drops = Drops::new();
pub static KIWI: Drops = Drops::new();

/// Kiwi sessions open (the rest of [`Shared::sessions`] are web ones).
pub static KIWI_SESSIONS: AtomicUsize = AtomicUsize::new(0);

static INFO: OnceLock<Vec<(String, String)>> = OnceLock::new();

/// More labels for `build_info` (what the radio's bitstream is), set once
/// at start.
pub fn set_info(labels: Vec<(String, String)>) {
    let _ = INFO.set(labels);
}

/// A label value in Prometheus' escaping.
fn esc(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// `{a="x",b="y"}` (nothing for no labels).
fn labels(l: &[(&str, &str)]) -> String {
    if l.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = l
        .iter()
        .map(|(k, v)| format!("{k}=\"{}\"", esc(v)))
        .collect();
    format!("{{{}}}", parts.join(","))
}

struct Out(String);

impl Out {
    fn put(&mut self, name: &str, kind: &str, help: &str, rows: &[(String, f64)]) {
        if rows.is_empty() {
            return;
        }
        let _ = writeln!(
            self.0,
            "# HELP web888d_{name} {help}\n# TYPE web888d_{name} {kind}"
        );
        for (l, v) in rows {
            let _ = writeln!(self.0, "web888d_{name}{l} {v}");
        }
    }

    fn one(&mut self, name: &str, kind: &str, help: &str, v: f64) {
        self.put(name, kind, help, &[(String::new(), v)]);
    }
}

fn n(a: &AtomicU64) -> f64 {
    a.load(Ordering::Relaxed) as f64
}

fn flag(b: bool) -> f64 {
    b as u8 as f64
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// The scrape.
pub fn render(sh: &Shared) -> String {
    let mut o = Out(String::new());
    build(&mut o, sh);
    clients(&mut o, sh);
    hardware(&mut o, sh);
    pool(&mut o, sh);
    waterfalls(&mut o, sh);
    skimmers(&mut o, sh);
    uploaders(&mut o, sh);
    timecode(&mut o);
    timesync(&mut o);
    system(&mut o);
    o.0
}

/// The time-code stations watched (`[timecode]`, `crate::tcmon`): the
/// last minute's report per station.
fn timecode(o: &mut Out) {
    let Some(st) = crate::tcmon::snapshot() else {
        return;
    };
    let l = |r: &crate::tcmon::Report| labels(&[("station", &r.station)]);
    let rows = |f: &dyn Fn(&crate::tcmon::Report) -> Option<f64>| -> Vec<(String, f64)> {
        st.reports
            .iter()
            .filter_map(|r| f(r).map(|v| (l(r), v)))
            .collect()
    };
    o.put(
        "timecode_carrier_dbfs",
        "gauge",
        "Time-code carrier level over the last minute (dBFS in ~1 Hz)",
        &rows(&|r| r.carrier_dbfs),
    );
    o.put(
        "timecode_snr_db_hz",
        "gauge",
        "Time-code carrier over the bin's noise floor (dB in 1 Hz)",
        &rows(&|r| r.snr_db_hz),
    );
    o.put(
        "timecode_keying_db",
        "gauge",
        "Time-code keying depth (dB)",
        &rows(&|r| Some(r.keying_db)),
    );
    o.put(
        "timecode_decoded",
        "gauge",
        "The last minute decoded and confirmed (1) or not (0)",
        &rows(&|r| Some(flag(r.confirmed))),
    );
    o.put(
        "timecode_late_seconds",
        "gauge",
        "The last confirmed minute's start, late by the receiver's clock (s)",
        &rows(&|r| r.late_ms.map(|v| v / 1e3)),
    );
    o.put(
        "timecode_offset_seconds",
        "gauge",
        "The system clock's error by the station's last confirmed minute (s, true minus system)",
        &rows(&|r| r.offset_ms.map(|v| v / 1e3)),
    );
    o.put(
        "timecode_offset_sigma_seconds",
        "gauge",
        "The station's offsets' scatter over its last minutes (s, a standard deviation)",
        &rows(&|r| r.sigma_ms.map(|v| v / 1e3)),
    );
    o.put(
        "timecode_shed",
        "gauge",
        "The station is shed for now (1): for the listeners, or the monitor short of CPU",
        &rows(&|r| Some(flag(r.shed))),
    );
    o.put(
        "timecode_adc_ppm",
        "gauge",
        "ADC clock error from the carrier's frequency over the last minute (ppm, + fast)",
        &rows(&|r| r.adc_ppm),
    );
    let counts: Vec<(String, f64)> = st
        .reports
        .iter()
        .zip(&st.counts)
        .flat_map(|(r, c)| {
            ["ok", "unconfirmed", "failed"]
                .into_iter()
                .zip(c)
                .map(|(res, &n)| {
                    (
                        labels(&[("station", &r.station), ("result", res)]),
                        n as f64,
                    )
                })
        })
        .collect();
    o.put(
        "timecode_minutes_total",
        "counter",
        "Time-code minutes: confirmed (ok), decoded but not confirmed, failed",
        &counts,
    );
    // the floor per bin
    let mut fl: Vec<(String, f64)> = Vec::new();
    let mut seen: Vec<f64> = Vec::new();
    for r in &st.reports {
        if seen.contains(&r.bin_khz) {
            continue;
        }
        seen.push(r.bin_khz);
        let b = format!("{:.0}", r.bin_khz);
        for (q, v) in [("median", r.floor_dbfs_hz), ("p90", r.floor_p90_dbfs_hz)] {
            if let Some(v) = v {
                fl.push((labels(&[("q", q), ("bin_khz", &b)]), v));
            }
        }
    }
    o.put(
        "timecode_floor_dbfs_hz",
        "gauge",
        "A time-code bin's noise floor over the last minute's seconds (dBFS/Hz)",
        &fl,
    );
    if let Some(r) = st.reports.first() {
        let ck: Vec<(String, f64)> = [("raw", r.raw_ppm), ("realtime", r.sys_ppm)]
            .into_iter()
            .filter_map(|(c, v)| v.map(|v| (labels(&[("clock", c)]), v)))
            .collect();
        o.put(
            "timecode_system_clock_ppm",
            "gauge",
            "The system's clocks against the ADC clock over the last minute (ppm, + fast)",
            &ck,
        );
        if let Some(v) = r.kernel_freq_ppm {
            o.put(
                "kernel_clock_freq_ppm",
                "gauge",
                "The kernel's frequency correction of the system clock (NTP's, ppm)",
                &[(String::new(), v)],
            );
        }
        if let Some(v) = r.cpu_pct {
            o.put(
                "timecode_cpu_percent",
                "gauge",
                "The time-code monitor's CPU over the last minute (% of a core)",
                &[(String::new(), v)],
            );
        }
    }
}

/// The time sources to chrony (`[timesync]`, `crate::timesync`).
fn timesync(o: &mut Out) {
    let Some(st) = crate::timesync::snapshot() else {
        return;
    };
    let per = |f: &dyn Fn(&crate::timesync::SourceState) -> Option<f64>| -> Vec<(String, f64)> {
        st.sources
            .iter()
            .filter_map(|(k, v)| f(v).map(|x| (labels(&[("source", k)]), x)))
            .collect()
    };
    o.put(
        "timesync_source_offset_seconds",
        "gauge",
        "A source's last offset of the system clock as combined (s, true minus system; trims applied)",
        &per(&|s| s.offset),
    );
    o.put(
        "timesync_source_sigma_seconds",
        "gauge",
        "A source's last standard error (s)",
        &per(&|s| s.sigma),
    );
    let res: Vec<(String, f64)> = st
        .sources
        .iter()
        .flat_map(|(k, v)| {
            [("used", v.used), ("rejected", v.rejected)]
                .into_iter()
                .map(move |(r, n)| (labels(&[("source", k), ("result", r)]), n as f64))
        })
        .collect();
    o.put(
        "timesync_source_minutes_total",
        "counter",
        "Minutes a source took part in the combined sample, or was left out of",
        &res,
    );
    if let (Some(off), Some(sg)) = (st.offset, st.sigma) {
        o.put(
            "timesync_offset_seconds",
            "gauge",
            "The last combined offset of the system clock (s, true minus system)",
            &[(String::new(), off)],
        );
        o.put(
            "timesync_sigma_seconds",
            "gauge",
            "The last combined sample's standard error (s)",
            &[(String::new(), sg)],
        );
        o.put(
            "timesync_sources",
            "gauge",
            "Sources in the last combined sample",
            &[(String::new(), st.n as f64)],
        );
    }
    o.put(
        "timesync_samples_total",
        "counter",
        "Combined samples: sent to chrony, failed to send (no chrony), none usable, too old to send, pools dropped as too unsure",
        &[
            (labels(&[("result", "sent")]), st.sent as f64),
            (labels(&[("result", "error")]), st.send_errors as f64),
            (labels(&[("result", "rejected")]), st.rejected as f64),
            (labels(&[("result", "stale")]), st.stale as f64),
            (labels(&[("result", "dropped")]), st.dropped as f64),
        ],
    );
    o.put(
        "timesync_pooled_minutes",
        "gauge",
        "Minutes waiting to be pooled into a sure enough sample ([timesync] max_sigma_ms)",
        &[(String::new(), st.pooled as f64)],
    );
}

fn build(o: &mut Out, sh: &Shared) {
    let r = &sh.radio;
    let mut l: Vec<(&str, &str)> = vec![
        ("version", env!("CARGO_PKG_VERSION")),
        ("backend", &r.backend),
        ("variant", &r.variant),
        (
            "rx",
            if sh.waterfalls.bins_mode() {
                "bins"
            } else {
                "ddc"
            },
        ),
    ];
    if let Some(info) = INFO.get() {
        l.extend(info.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    o.put(
        "build_info",
        "gauge",
        "The server's version, the radio's backend and variant (hf, vhf), and how its RX channels are made (ddc: the hardware's DDCs, bins: a channelizer's).",
        &[(labels(&l), 1.0)],
    );
    // whole seconds: the same at every scrape (changes() finds restarts)
    let started = (unix_now() - sh.kiwi.started.elapsed().as_secs_f64()).round();
    o.one(
        "start_time_seconds",
        "gauge",
        "When the server started (Unix time).",
        started,
    );
    o.one("adc_hz", "gauge", "The ADC's sample rate.", r.adc_hz);
}

fn clients(o: &mut Out, sh: &Shared) {
    let all = sh.sessions.load(Ordering::Relaxed);
    let kiwi = KIWI_SESSIONS.load(Ordering::Relaxed).min(all);
    o.put(
        "sessions",
        "gauge",
        "Listener sessions by protocol (web: this server's page; kiwi: Kiwi clients). HPSDR clients are in channels_in_use{class=\"protocol\"}.",
        &[
            (labels(&[("protocol", "web")]), (all - kiwi) as f64),
            (labels(&[("protocol", "kiwi")]), kiwi as f64),
        ],
    );
    o.one(
        "opus_relieved_sessions",
        "gauge",
        "Web sessions on mu-law instead of Opus now: the DSP workers were behind.",
        n(&crate::codec::RELIEVED),
    );
    o.one(
        "opus_reliefs_total",
        "counter",
        "Times a web session's Opus gave way to mu-law.",
        n(&crate::codec::RELIEFS),
    );
    let leases = sh.channels.leases();
    let by = |granted: bool| -> Vec<(String, f64)> {
        Class::ALL
            .iter()
            .map(|c| {
                let k = leases
                    .iter()
                    .filter(|l| l.class == *c && l.state.channel().is_some() == granted)
                    .count();
                (labels(&[("class", c.name())]), k as f64)
            })
            .collect()
    };
    o.one(
        "channels",
        "gauge",
        "RX channels.",
        sh.channels.channels() as f64,
    );
    o.put(
        "channels_in_use",
        "gauge",
        "RX channels leased, by class (web and kiwi listeners are web; HPSDR is protocol).",
        &by(true),
    );
    o.put(
        "lease_queue",
        "gauge",
        "Lease requests waiting for a channel, by class.",
        &by(false),
    );
    let drops = |f: &dyn Fn(&Drops) -> &AtomicU64| -> Vec<(String, f64)> {
        [("web", &WEB), ("kiwi", &KIWI)]
            .iter()
            .map(|(p, d)| (labels(&[("protocol", p)]), n(f(d))))
            .collect()
    };
    o.put(
        "audio_frames_dropped_total",
        "counter",
        "Audio frames dropped: the client didn't keep up.",
        &drops(&|d| &d.audio),
    );
    o.put(
        "wf_frames_dropped_total",
        "counter",
        "Waterfall lines dropped: the client didn't keep up.",
        &drops(&|d| &d.wf),
    );
}

fn hardware(o: &mut Out, sh: &Shared) {
    let s = &sh.status;
    o.one(
        "adc_overloads_total",
        "counter",
        "Blocks with an ADC overload.",
        n(&s.overload_blocks),
    );
    o.one(
        "adc_overflow_clocks_total",
        "counter",
        "ADC clocks with the overflow pin high.",
        n(&s.overflow_clocks),
    );
    o.one(
        "adc_pll_unlocks_total",
        "counter",
        "Times the ADC clock's PLL lost its lock since power-on.",
        n(&s.pll_unlocks),
    );
    let peak = s.adc_peak.load(Ordering::Relaxed);
    if peak > 0 {
        o.one(
            "adc_peak_dbfs",
            "gauge",
            "The largest ADC sample over the last 0.14 s (dBFS).",
            20.0 * (peak as f64 / 32768.0).log10(),
        );
    }
    o.one(
        "rx_frames_total",
        "counter",
        "RX frames read from the hardware.",
        n(&s.rx_frames),
    );
    o.one(
        "rx_lost_frames_total",
        "counter",
        "RX frames lost to ring overruns (the reader fell behind): a gap in every listener's audio.",
        n(&s.rx_lost_frames),
    );
    o.one(
        "clock_ppm",
        "gauge",
        "ADC clock error as corrected (by the GPS PPS, else the time-code stations if [timecode] correct_clock; 0: not corrected).",
        s.clock_ppb.load(Ordering::Relaxed) as f64 / 1e3,
    );
    o.one(
        "clock_source",
        "gauge",
        "What set clock_ppm: 0 nothing, 1 the GPS PPS, 2 the time-code stations.",
        s.clock_source.load(Ordering::Relaxed) as f64,
    );
    o.one(
        "hw_rate_ok",
        "gauge",
        "The hardware keeps up with the RX rate.",
        flag(s.rx_rate_ok.load(Ordering::Relaxed)),
    );
    o.one(
        "pps_periods_total",
        "counter",
        "PPS periods from the FPGA's counter (ADC clocks between edges).",
        n(&s.pps_periods),
    );
    o.one(
        "pps_rejected_total",
        "counter",
        "PPS periods the ADC clock loop rejected (missed or extra edges, no fix).",
        n(&s.pps_rejected),
    );
    o.one(
        "pps_stamps_total",
        "counter",
        "PPS stamps (the streams' positions at an edge) that timed the RX frames.",
        n(&s.pps_stamps),
    );
    o.one(
        "pps_stamps_skipped_total",
        "counter",
        "PPS stamps not used: no second named (no steady GPS), out of step with the frames, or refused by the timebase.",
        n(&s.pps_stamps_skipped),
    );
    if s.pps_periods.load(Ordering::Relaxed) > 0 {
        o.one(
            "pps_last_period_clocks",
            "gauge",
            "The last PPS period, ADC clocks.",
            s.pps_last_period.load(Ordering::Relaxed) as f64,
        );
    }
    o.one(
        "adc_steps_total",
        "counter",
        "Steps of the ADC clock's own frequency beyond 5 ppb ([gps] discipline_adc): each restarts the timebases' GPS lines.",
        n(&s.adc_steps),
    );
    let tb = s.timebase.lock().unwrap().info();
    o.one(
        "timebase_source",
        "gauge",
        "Where the RX frames' times come from: 0 none, 1 the host clock (NTP), 2 holdover, 3 GPS.",
        match tb.source {
            web888_radio::timebase::Source::None => 0.0,
            web888_radio::timebase::Source::Ntp => 1.0,
            web888_radio::timebase::Source::Holdover => 2.0,
            web888_radio::timebase::Source::Gps => 3.0,
        },
    );
    o.one(
        "timebase_uncertainty_seconds",
        "gauge",
        "One standard uncertainty of an RX frame's UTC (s).",
        tb.uncertainty,
    );
    if let Some(ppm) = tb.adc_ppm {
        o.one(
            "timebase_adc_ppm",
            "gauge",
            "The RX stream's rate against its time source, ppm from nominal: the ADC clock's error as it runs (near 0 once disciplined).",
            ppm,
        );
    }
    let late = |t: &web888_radio::timebase::Timebase| t.read_late(crate::tcmon::RECENT_S);
    let mut rows = Vec::new();
    if let Some(v) = late(&s.timebase.lock().unwrap_or_else(|e| e.into_inner())) {
        rows.push((labels(&[("stream", "rx")]), v));
    }
    if let Some(v) = sh.waterfalls.tap().and_then(|t| late(&t.timebase())) {
        rows.push((labels(&[("stream", "bins")]), v));
    }
    if !rows.is_empty() {
        o.put(
            "timebase_read_late_seconds",
            "gauge",
            "How much later the system clock saw a stream's last frames than GPS dates them (s): the reads' delay, with the system clock right.",
            &rows,
        );
    }
    if let Some(x) = crate::extclk::snapshot() {
        extclk_metrics(o, &x);
    }
}

/// The clock chip's trims (`[gps] discipline_adc`, `[ext_clk]`).
fn extclk_metrics(o: &mut Out, x: &crate::extclk::State) {
    if let Some(v) = x.oscillator_ppb {
        o.one(
            "clock_oscillator_ppb",
            "gauge",
            "The board oscillator's error (ppb, + fast) from the PPS periods; held without GPS.",
            v,
        );
    }
    let by = |b: &str| match b {
        "gps" => 1.0,
        "held" => 2.0,
        _ => 0.0,
    };
    if let Some(v) = x.adc_trim_ppb {
        o.one(
            "adc_trim_ppb",
            "gauge",
            "The ADC clock's PLL trim (ppb the ADC clock runs below the oscillator's rate; absent: not trimmed here).",
            v,
        );
        o.one(
            "adc_residual_ppb",
            "gauge",
            "What the ADC clock is still off by after the trim (ppb, + fast): the PLL's finest step, up to 16 ppb next to the integer ratio.",
            x.adc_residual_ppb.unwrap_or(0.0),
        );
        o.one(
            "adc_disciplined",
            "gauge",
            "The ADC clock's trim: 0 not updated (off, or no estimate yet), 1 by GPS now, 2 held (no GPS now).",
            by(x.adc_disciplined_by),
        );
    }
    if x.out_hz.is_some() {
        o.one(
            "ext_clk_correction_ppb",
            "gauge",
            "The clock out's correction for the oscillator (ppb).",
            x.correction_ppb,
        );
        o.one(
            "ext_clk_corrected",
            "gauge",
            "The clock out's correction: 0 none, 1 by GPS now, 2 held.",
            by(x.corrected_by),
        );
    }
    o.one(
        "clock_chip_error",
        "gauge",
        "1 while talking to the clock chip fails (the Clock tab says why).",
        flag(x.error.is_some()),
    );
}

fn pool(o: &mut Out, sh: &Shared) {
    let pool = sh.pool.stats();
    let per = |f: &dyn Fn(&web888_core::pool::WorkerStats) -> f64| -> Vec<(String, f64)> {
        pool.iter()
            .enumerate()
            .map(|(k, w)| (labels(&[("worker", &k.to_string())]), f(w)))
            .collect()
    };
    o.put(
        "pool_busy_seconds_total",
        "counter",
        "DSP worker busy time.",
        &per(&|w| w.busy.as_secs_f64()),
    );
    o.put(
        "pool_shed_level",
        "gauge",
        "DSP worker load shedding level.",
        &per(&|w| w.shed as f64),
    );
    o.put(
        "pool_backlog_blocks",
        "gauge",
        "Most RX blocks a DSP worker had waiting in the last second.",
        &per(&|w| w.backlog as f64),
    );
    o.put(
        "pool_rx_dropped_total",
        "counter",
        "RX blocks a DSP worker lost.",
        &per(&|w| w.rx_dropped as f64),
    );
    o.put(
        "pool_wf_dropped_total",
        "counter",
        "WF blocks a DSP worker lost.",
        &per(&|w| w.wf_dropped as f64),
    );
    let per_kind = |f: &dyn Fn(&(usize, std::time::Duration)) -> f64| -> Vec<(String, f64)> {
        let mut rows = vec![];
        for (k, w) in pool.iter().enumerate() {
            for (i, kind) in JobKind::ALL.iter().enumerate() {
                rows.push((
                    labels(&[("worker", &k.to_string()), ("kind", kind.name())]),
                    f(&w.kinds[i]),
                ));
            }
        }
        rows
    };
    o.put(
        "pool_jobs",
        "gauge",
        "Jobs on a DSP worker, by kind (audio: a listener's audio; waterfall, bins: a waterfall view from the WF FFT or the channelizer's bins; skimmer: a skimmer band's audio).",
        &per_kind(&|k| k.0 as f64),
    );
    o.put(
        "pool_job_seconds_total",
        "counter",
        "DSP worker time by kind of job (estimated from every 8th round; the sum is close to pool_busy_seconds_total).",
        &per_kind(&|k| k.1.as_secs_f64()),
    );
}

fn waterfalls(o: &mut Out, sh: &Shared) {
    let views = sh.waterfalls.views();
    // by span (the decimation), a handful of values
    let mut by: BTreeMap<u16, (f64, f64, f64)> = BTreeMap::new();
    for v in &views {
        let e = by.entry(v.decim).or_default();
        e.0 += 1.0;
        e.1 += v.sessions.len() as f64;
        e.2 += v.fps;
    }
    let rows = |f: &dyn Fn(&(f64, f64, f64)) -> f64| -> Vec<(String, f64)> {
        by.iter()
            .map(|(d, e)| (labels(&[("decim", &d.to_string())]), f(e)))
            .collect()
    };
    o.one(
        "wf_views_open",
        "gauge",
        "Waterfall views open (sessions with the same view share one).",
        views.len() as f64,
    );
    o.put(
        "wf_views",
        "gauge",
        "Waterfall views by span (decim: the ADC rate over the span's).",
        &rows(&|e| e.0),
    );
    o.put(
        "wf_view_sessions",
        "gauge",
        "Sessions watching waterfall views, by span.",
        &rows(&|e| e.1),
    );
    o.put(
        "wf_view_fps",
        "gauge",
        "Waterfall lines per second drawn, by span.",
        &rows(&|e| e.2),
    );
}

fn skimmers(o: &mut Out, sh: &Shared) {
    let Some(sk) = sh.skim.as_ref().and_then(|k| k.skimmers.as_ref()) else {
        return;
    };
    let bands = sk.bands();
    let per = |f: &dyn Fn(&web888_skim::BandStatus) -> f64| -> Vec<(String, f64)> {
        bands
            .iter()
            .map(|b| {
                let mode = format!("{:?}", b.cfg.mode).to_lowercase();
                let dial = format!("{:.0}", b.cfg.dial);
                let l = labels(&[
                    ("mode", &mode),
                    ("dial", &dial),
                    ("band", web888_skim::spot::band_name(b.cfg.dial)),
                ]);
                (l, f(&b.status))
            })
            .collect()
    };
    o.put(
        "skim_slots_total",
        "counter",
        "Slots a skimmer band decoded.",
        &per(&|s| n(&s.slots)),
    );
    o.put(
        "skim_spots_total",
        "counter",
        "Spots a skimmer band decoded.",
        &per(&|s| n(&s.spots)),
    );
    o.put(
        "skim_slots_dropped_total",
        "counter",
        "Slots dropped: the decoders were behind.",
        &per(&|s| n(&s.dropped)),
    );
    o.put(
        "skim_slots_cut_total",
        "counter",
        "Slots whose decoding the deadline cut short.",
        &per(&|s| n(&s.cut_short)),
    );
    o.put(
        "skim_slots_shed_total",
        "counter",
        "Slots not decoded: the band was shed (the decoders short of time).",
        &per(&|s| n(&s.shed_slots)),
    );
    o.put(
        "skim_slots_failed_total",
        "counter",
        "Slots lost to a failure (a panic) of the decoder.",
        &per(&|s| n(&s.failed)),
    );
    o.put(
        "skim_shed",
        "gauge",
        "The band is shed for now (1).",
        &per(&|s| flag(s.shed.load(Ordering::Relaxed))),
    );
    o.put(
        "skim_granted",
        "gauge",
        "The band has an RX channel (1; 0: waiting for one).",
        &per(&|s| flag(s.granted.load(Ordering::Relaxed))),
    );
    o.put(
        "skim_cpu_seconds_total",
        "counter",
        "Decoder CPU time of a skimmer band.",
        &per(&|s| n(&s.cpu_us) / 1e6),
    );
}

fn uploaders(o: &mut Out, sh: &Shared) {
    let skim = sh.skim.as_ref();
    if let Some(p) = skim.and_then(|k| k.pskreporter.as_ref()) {
        let p = p.lock().unwrap().clone();
        o.one(
            "pskreporter_enabled",
            "gauge",
            "Uploading to PSKReporter (on, with a callsign and a locator).",
            flag(p.enabled),
        );
        o.one(
            "pskreporter_reports_total",
            "counter",
            "Spots sent to PSKReporter.",
            p.reports as f64,
        );
        o.one(
            "pskreporter_datagrams_total",
            "counter",
            "Datagrams sent to PSKReporter.",
            p.datagrams as f64,
        );
        o.put(
            "pskreporter_skipped_total",
            "counter",
            "Spots not sent (not_live: the radio isn't on the air; recent: the station was reported on the band lately; unconfirmed: an uncertain decode whose call wasn't decoded again).",
            &[
                (
                    labels(&[("reason", "not_live")]),
                    p.skipped_not_live as f64,
                ),
                (labels(&[("reason", "recent")]), p.skipped_recent as f64),
                (
                    labels(&[("reason", "unconfirmed")]),
                    p.skipped_unconfirmed as f64,
                ),
            ],
        );
        o.one(
            "pskreporter_pending",
            "gauge",
            "Spots waiting for the next datagram.",
            p.pending as f64,
        );
        if let Some(t) = p.last_sent {
            o.one(
                "pskreporter_last_sent_seconds",
                "gauge",
                "When the last datagram went (Unix time).",
                t as f64,
            );
        }
    }
    if let Some(w) = skim.and_then(|k| k.wsprnet.as_ref()) {
        let w = w.lock().unwrap().clone();
        o.one(
            "wsprnet_enabled",
            "gauge",
            "Uploading to WSPRnet.",
            flag(w.enabled),
        );
        o.one(
            "wsprnet_spots_total",
            "counter",
            "WSPR spots sent to WSPRnet.",
            w.sent as f64,
        );
        o.one(
            "wsprnet_failed_total",
            "counter",
            "WSPR spots WSPRnet didn't take (given up on).",
            w.failed as f64,
        );
        o.one(
            "wsprnet_skipped_total",
            "counter",
            "WSPR spots not sent: the radio isn't on the air.",
            w.skipped_not_live as f64,
        );
        o.one(
            "wsprnet_pending",
            "gauge",
            "WSPR spots waiting to be sent.",
            w.pending as f64,
        );
        o.one(
            "wsprnet_error",
            "gauge",
            "The last upload failed (1).",
            flag(w.last_error.is_some()),
        );
        if let Some(t) = w.last_sent {
            o.one(
                "wsprnet_last_sent_seconds",
                "gauge",
                "When the last spot went (Unix time).",
                t as f64,
            );
        }
    }
    if let Some(g) = skim.and_then(|k| k.gps.as_ref()) {
        let g = g.lock().unwrap().clone();
        gps_metrics(o, &g);
    }
    let dx = crate::dxspots::global();
    o.one(
        "dxspots_enabled",
        "gauge",
        "Following live DX spots ([dxspots]).",
        flag(dx.enabled.load(Ordering::Relaxed)),
    );
    o.one(
        "dxspots_connected",
        "gauge",
        "The DX spot stream is open.",
        flag(dx.connected.load(Ordering::Relaxed)),
    );
    o.one(
        "dxspots_held",
        "gauge",
        "DX spots held (in the receiver's range, of the last max_age_minutes).",
        dx.len() as f64,
    );
    o.one(
        "dxspots_received_total",
        "counter",
        "DX spots taken in.",
        n(&dx.received),
    );
    o.one(
        "dxspots_errors_total",
        "counter",
        "Failed connections to the DX spot server.",
        n(&dx.errors),
    );
    let fd = crate::freedvrep::global();
    o.one(
        "freedv_reporter_connected",
        "gauge",
        "Following the FreeDV Reporter ([freedv]; only while a FreeDV panel is open).",
        flag(fd.connected.load(Ordering::Relaxed)),
    );
    o.one(
        "freedv_reporter_stations",
        "gauge",
        "Stations on the FreeDV Reporter.",
        fd.len() as f64,
    );
    o.one(
        "freedv_reporter_errors_total",
        "counter",
        "Failed connections to the FreeDV Reporter.",
        n(&fd.errors),
    );
    let sinks = [
        ("mqtt", &web888_skim::sink::MQTT),
        ("syslog", &web888_skim::sink::SYSLOG),
    ];
    let rows = |f: &dyn Fn(&web888_skim::sink::SinkStats) -> f64| -> Vec<(String, f64)> {
        sinks
            .iter()
            .map(|(name, s)| (labels(&[("sink", name)]), f(s)))
            .collect()
    };
    let b = |a: &std::sync::atomic::AtomicBool| flag(a.load(Ordering::Relaxed));
    o.put(
        "log_sink_configured",
        "gauge",
        "A log sink has a server set.",
        &rows(&|s| b(&s.configured)),
    );
    o.put(
        "log_sink_connected",
        "gauge",
        "A log sink is connected (syslog over UDP: its socket is open).",
        &rows(&|s| b(&s.connected)),
    );
    o.put(
        "log_sink_messages_total",
        "counter",
        "Messages a log sink sent.",
        &rows(&|s| n(&s.sent)),
    );
    o.put(
        "log_sink_dropped_total",
        "counter",
        "Messages a log sink dropped (not connected, or the send failed).",
        &rows(&|s| n(&s.dropped)),
    );
    o.put(
        "log_sink_errors_total",
        "counter",
        "A log sink's failed connects and sends.",
        &rows(&|s| n(&s.errors)),
    );
}

fn system(o: &mut Out) {
    let hz = crate::admin::clock_ticks();
    if let Some((busy, total)) = crate::sysstat::cpu_jiffies() {
        o.put(
            "system_cpu_seconds_total",
            "counter",
            "CPU time of all CPUs, busy or idle (with iowait).",
            &[
                (labels(&[("mode", "busy")]), busy as f64 / hz),
                (labels(&[("mode", "idle")]), (total - busy) as f64 / hz),
            ],
        );
    }
    if let Some(t) = crate::sysstat::temperature() {
        o.one(
            "temperature_celsius",
            "gauge",
            "The SoC's temperature.",
            t as f64,
        );
    }
    if let Ok(s) = std::fs::read_to_string("/proc/loadavg") {
        let v: Vec<f64> = s
            .split_whitespace()
            .take(3)
            .filter_map(|x| x.parse().ok())
            .collect();
        if v.len() == 3 {
            o.put(
                "load_average",
                "gauge",
                "The system's load average.",
                &[
                    (labels(&[("period", "1m")]), v[0]),
                    (labels(&[("period", "5m")]), v[1]),
                    (labels(&[("period", "15m")]), v[2]),
                ],
            );
        }
    }
    if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
        let rows: Vec<(String, f64)> = meminfo(&s)
            .into_iter()
            .map(|(k, v)| (labels(&[("kind", k)]), v))
            .collect();
        o.put(
            "memory_bytes",
            "gauge",
            "The system's memory: total, available (what can be had without swapping).",
            &rows,
        );
    }
    if let Some(rss) = resident() {
        o.one(
            "process_resident_bytes",
            "gauge",
            "The server's resident memory.",
            rss,
        );
    }
    let mut size = vec![];
    let mut avail = vec![];
    for p in ["/", "/tmp", "/data"] {
        if let Some((s, a)) = statvfs(p) {
            size.push((labels(&[("path", p)]), s));
            avail.push((labels(&[("path", p)]), a));
        }
    }
    o.put(
        "filesystem_size_bytes",
        "gauge",
        "Size of the file system at a path (/tmp is in RAM on the Web-888).",
        &size,
    );
    o.put(
        "filesystem_avail_bytes",
        "gauge",
        "Space free on the file system at a path.",
        &avail,
    );
    let mut by_name: BTreeMap<String, u64> = BTreeMap::new();
    for (_, name, ticks) in crate::admin::threads() {
        *by_name.entry(name).or_default() += ticks;
    }
    let rows: Vec<(String, f64)> = by_name
        .into_iter()
        .map(|(name, t)| (labels(&[("thread", &name)]), t as f64 / hz))
        .collect();
    o.put(
        "thread_cpu_seconds_total",
        "counter",
        "CPU time per thread name.",
        &rows,
    );
}

/// MemTotal and MemAvailable, bytes.
fn meminfo(s: &str) -> Vec<(&'static str, f64)> {
    let kb = |key: &str| {
        s.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
            .and_then(|r| r.split_whitespace().next()?.parse::<f64>().ok())
            .map(|v| v * 1024.0)
    };
    [("total", "MemTotal"), ("available", "MemAvailable")]
        .into_iter()
        .filter_map(|(k, key)| Some((k, kb(key)?)))
        .collect()
}

fn page_size() -> f64 {
    // SAFETY: sysconf has no preconditions
    let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if p > 0 { p as f64 } else { 4096.0 }
}

fn resident() -> Option<f64> {
    let s = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: f64 = s.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * page_size())
}

/// (size, available) bytes of the file system at `path`.
fn statvfs(path: &str) -> Option<(f64, f64)> {
    let c = std::ffi::CString::new(path).ok()?;
    // SAFETY: a zeroed statvfs is a valid out-buffer; `c` is a valid C
    // string for the call
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let f = st.f_frsize as f64;
    Some((st.f_blocks as f64 * f, st.f_bavail as f64 * f))
}

/// The board's GPS (`[gps]`); no position.
fn gps_metrics(o: &mut Out, g: &web888_gps::Status) {
    let flag = |b: bool| if b { 1.0 } else { 0.0 };
    o.one(
        "gps_open",
        "gauge",
        "The GPS receiver's serial port is open.",
        flag(g.open),
    );
    o.one(
        "gps_sentences_total",
        "counter",
        "NMEA sentences read from the GPS receiver.",
        g.sentences as f64,
    );
    o.one(
        "gps_bad_lines_total",
        "counter",
        "Lines from the GPS receiver that weren't NMEA (wrong checksum, the wrong speed).",
        g.bad as f64,
    );
    o.one(
        "gps_fix_mode",
        "gauge",
        "The GPS receiver's fix: 1 none, 2 2D, 3 3D (0: none reported).",
        if g.fix.valid { g.fix.mode as f64 } else { 0.0 },
    );
    o.one(
        "gps_satellites_used",
        "gauge",
        "Satellites the fix uses.",
        g.fix.used as f64,
    );
    o.one(
        "gps_satellites_tracked",
        "gauge",
        "Satellites in view with a signal (a C/N0).",
        g.satellites.iter().filter(|s| s.sat.snr.is_some()).count() as f64,
    );
    if let Some(a) = &g.antenna {
        o.one(
            "gps_antenna_ok",
            "gauge",
            "The GPS receiver reports its antenna OK (0: open or short).",
            flag(a == "OK"),
        );
    }
    o.one(
        "gps_pps_edges_total",
        "counter",
        "PPS edges the kernel stamped (pps-gpio) that web888d read.",
        g.pps.edges as f64,
    );
    o.one(
        "gps_pps_steady_seconds",
        "gauge",
        "Seconds in a row the PPS edges paired with the receiver's reports.",
        g.pps.steady as f64,
    );
    if let Some(x) = g.pps.offset_s {
        o.one(
            "gps_pps_offset_seconds",
            "gauge",
            "The system clock's error at the last PPS edge (UTC minus system).",
            x,
        );
    }
    o.one(
        "gps_chrony_samples_total",
        "counter",
        "PPS samples sent to chrony.",
        g.pps.sent as f64,
    );
    o.one(
        "gps_chrony_send_errors_total",
        "counter",
        "PPS samples chrony's socket didn't take (chronyd not running, no refclock SOCK).",
        g.pps.send_errors as f64,
    );
    o.one(
        "gps_chrony_noselect",
        "gauge",
        "1 while web888d keeps the GPS refclock out of chrony's choice (its samples stopped).",
        flag(g.pps.chrony_noselect),
    );
    let by_check = |v: &dyn Fn(&web888_gps::watch::Row) -> Option<f64>| -> Vec<(String, f64)> {
        g.watch
            .checks
            .iter()
            .filter(|r| r.state != web888_gps::watch::State::Off)
            .filter_map(|r| Some((labels(&[("check", r.check.name())]), v(r)?)))
            .collect()
    };
    o.put(
        "gps_check_warning",
        "gauge",
        "1 while what the GPS says fails this check (jamming, spoofing, a fault, a moved antenna).",
        &by_check(&|r| Some(flag(r.state == web888_gps::watch::State::Warn))),
    );
    o.put(
        "gps_check_warnings_total",
        "counter",
        "Warnings of each GPS check since the start.",
        &by_check(&|r| Some(r.warnings as f64)),
    );
    o.put(
        "gps_check_value",
        "gauge",
        "Each GPS check's latest figure (position, height: m from the station's place; speed: m/s; time: s, GPS ahead of the other clocks; oscillator: ppb in 5 minutes; signals: dB under the usual; strengths: dB spread).",
        &by_check(&|r| r.value),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(labels(&[]), "");
        assert_eq!(
            labels(&[("a", "x"), ("b", "q\"\\\n")]),
            "{a=\"x\",b=\"q\\\"\\\\\\n\"}"
        );
    }

    #[test]
    fn memory_from_meminfo() {
        let s = "MemTotal:        507000 kB\nMemFree:  1 kB\nMemAvailable:    300000 kB\n";
        assert_eq!(
            meminfo(s),
            vec![
                ("total", 507000.0 * 1024.0),
                ("available", 300000.0 * 1024.0)
            ]
        );
    }

    #[test]
    fn the_root_file_system_has_a_size() {
        let (size, avail) = statvfs("/").unwrap();
        assert!(size > 0.0 && avail <= size);
        assert!(statvfs("/no/such/path").is_none());
    }
}
