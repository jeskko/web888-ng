// SPDX-License-Identifier: GPL-3.0-or-later
//! Load tool (`doc/m3-multi-user.md` §8): N WebSocket sessions against a
//! web888d, each with its own dial and waterfall view; prints per session
//! the audio rate, gaps, waterfall lines per second and how many of them
//! had new samples (the achieved rate of a time-shared view), and the
//! bytes received for each (WebSocket payloads, kB/s).
//!
//!   cargo run --release -p web888-web --example webload -- \
//!       ws://HOST:8073/ws [--sessions 13] [--secs 10] \
//!       [--views mixed|same|distinct] [--base 7000000] [--bins 1024] \
//!       [--zoom 256] [--warmup 1.5] \
//!       [--browser | --codec pcm16 --pack]
//!
//! Views: `same`: everyone on the default full view (one shared capture);
//! `distinct`: everyone 480 kHz around their own dial (as many captures
//! as sessions: time-shared slots); `mixed`: in turn the full view, 30 kHz
//! around the dial (drawn from the RX channel), 480 kHz around the dial,
//! and a 1.92 MHz view shared by all who have it.
//! `--bins`: waterfall bins the views ask for (not the default full view).
//! `--zoom`: the distinct views' decimation (256: 480 kHz, 512: 240 kHz).
//! `--warmup`: seconds not counted after the sessions start (with many
//! sessions at once, the start has its own gaps: setups, queueing).
//! `--browser`: Opus audio and packed waterfall lines, as the web UI asks
//! for by default (else PCM and plain lines: less CPU, more network); the
//! two apart: `--codec` (pcm16, mulaw, opus) and `--pack`.
//! The server must allow the sessions from one address (`limits.per_ip`).
//! With `WEBLOAD_DUMP=FILE`, session 0's fresh waterfall lines, averaged
//! (power), go to FILE as `Hz dB sd` lines (sd: the bin's standard
//! deviation over the lines, dB).

use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

const KIND_AUDIO: u8 = 1;
const KIND_WF: u8 = 2;
const FLAG_GAP: u8 = 2;
const FLAG_STALE: u8 = 4;

#[derive(Clone, Copy, PartialEq)]
enum Views {
    Same,
    Distinct,
    Mixed,
}

#[derive(Default)]
struct Stats {
    label: String,
    audio: usize,
    gaps: usize,
    lines: usize,
    fresh: usize,
    drops: (u64, u64),
    /// Bytes received (WebSocket payloads), audio and waterfall.
    bytes: (usize, usize),
    error: Option<String>,
    /// Fresh lines summed (power per bin), their count, the first bin's
    /// frequency and the spacing.
    spec: (Vec<f64>, usize, f64, f64),
    /// Each bin's sum of dB and of dB squared over those lines.
    spec_db: Vec<(f64, f64)>,
}

/// Session k's dial and view request (none: the default full view).
fn plan(k: usize, views: Views, base: f64, zoom: u16) -> (f64, Option<(f64, u16)>, &'static str) {
    let dial = base + 25_000.0 * k as f64;
    let mode = match views {
        Views::Same => 0,
        Views::Distinct => 2,
        Views::Mixed => k % 4,
    };
    match mode {
        0 => (dial, None, "full"),
        1 => (dial, Some((dial, 4096)), "30k@dial (channel)"),
        2 if views == Views::Distinct => (dial, Some((dial, zoom)), "own view@dial"),
        2 => (dial, Some((dial, 256)), "480k@dial"),
        _ => (dial, Some((base + 1e6, 64)), "1.92M shared"),
    }
}

/// The run's options, as every session uses them.
#[derive(Clone, Copy)]
struct Opts {
    views: Views,
    base: f64,
    secs: f64,
    bins: u32,
    zoom: u16,
    warmup: f64,
    codec: &'static str,
    pack: bool,
}

async fn session(url: String, k: usize, o: Opts) -> Stats {
    let Opts {
        views,
        base,
        secs,
        bins,
        zoom,
        warmup,
        codec,
        pack,
    } = o;
    let (dial, view, what) = plan(k, views, base, zoom);
    let mut st = Stats {
        label: format!("{:>10.3} kHz  {what}", dial / 1e3),
        ..Default::default()
    };
    let mut ws = match tokio_tungstenite::connect_async(&url).await {
        Ok((ws, _)) => ws,
        Err(e) => {
            st.error = Some(e.to_string());
            return st;
        }
    };
    let mut msgs = vec![
        r#"{"type":"hello","proto":3,"codecs":["opus","mulaw","pcm16"]}"#.into(),
        format!(r#"{{"type":"tune","hz":{dial}}}"#),
    ];
    if codec != "pcm16" {
        msgs.push(format!(r#"{{"type":"audio","codec":"{codec}"}}"#));
    }
    // the default full view is there without asking, but not packed
    let view = view.or(pack.then_some((30.72e6, 2)));
    if let Some((c, d)) = view {
        msgs.push(format!(
            r#"{{"type":"wf","center_hz":{c},"decim":{d},"bins":{bins},"fps":20,"pack":{pack}}}"#
        ));
    }
    for m in msgs {
        if let Err(e) = ws.send(Message::Text(m.into())).await {
            st.error = Some(e.to_string());
            return st;
        }
    }
    let t0 = Instant::now();
    let start = t0 + Duration::from_secs_f64(warmup);
    let end = start + Duration::from_secs_f64(secs);
    while let Ok(Some(m)) = tokio::time::timeout_at(end, ws.next()).await {
        let m = match m {
            Ok(m) => m,
            Err(e) => {
                st.error = Some(e.to_string());
                break;
            }
        };
        let counting = Instant::now() >= start;
        match m {
            Message::Binary(b) if b.len() > 4 && counting => match b[0] {
                KIND_AUDIO => {
                    st.bytes.0 += b.len();
                    st.audio += u16::from_le_bytes([b[2], b[3]]) as usize;
                    st.gaps += (b[1] & FLAG_GAP != 0) as usize;
                }
                KIND_WF => {
                    st.bytes.1 += b.len();
                    st.lines += 1;
                    st.fresh += (b[1] & FLAG_STALE == 0) as usize;
                    if k == 0 && b[1] & FLAG_STALE == 0 && b.len() >= 40 {
                        let f64at = |i: usize| f64::from_le_bytes(b[i..i + 8].try_into().unwrap());
                        let f32at = |i: usize| f32::from_le_bytes(b[i..i + 4].try_into().unwrap());
                        let (db0, step) = (f32at(24) as f64, f32at(28) as f64);
                        let lv = &b[40..];
                        if st.spec.0.len() != lv.len() {
                            st.spec = (vec![0.0; lv.len()], 0, f64at(8), f64at(16));
                            st.spec_db = vec![(0.0, 0.0); lv.len()];
                        }
                        for ((a, d), &v) in st.spec.0.iter_mut().zip(&mut st.spec_db).zip(lv) {
                            let db = db0 + v as f64 * step;
                            *a += 10f64.powf(db / 10.0);
                            d.0 += db;
                            d.1 += db * db;
                        }
                        st.spec.1 += 1;
                    }
                }
                _ => {}
            },
            Message::Text(t) => {
                if t.contains(r#""type":"busy""#) || t.contains(r#""type":"error""#) {
                    st.error = Some(t.to_string());
                    break;
                }
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t)
                    && v["type"] == "status"
                {
                    st.drops = (
                        v["audio_drops"].as_u64().unwrap_or(0),
                        v["wf_drops"].as_u64().unwrap_or(0),
                    );
                }
            }
            _ => {}
        }
    }
    let _ = ws.close(None).await;
    st
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let mut url = None;
    let (mut n, mut secs, mut views, mut base) = (13usize, 10.0f64, Views::Mixed, 7e6f64);
    let mut bins = 1024u32;
    let mut zoom = 256u16;
    let mut warmup = 1.5f64;
    let (mut codec, mut pack) = ("pcm16", false);
    while let Some(a) = args.next() {
        let mut val = || args.next().expect("option value");
        match a.as_str() {
            "--sessions" => n = val().parse().expect("--sessions N"),
            "--secs" => secs = val().parse().expect("--secs S"),
            "--base" => base = val().parse().expect("--base HZ"),
            "--bins" => bins = val().parse().expect("--bins N"),
            "--zoom" => zoom = val().parse().expect("--zoom DECIM"),
            "--warmup" => warmup = val().parse().expect("--warmup SECS"),
            "--browser" => (codec, pack) = ("opus", true),
            "--codec" => codec = val().leak(),
            "--pack" => pack = true,
            "--views" => {
                views = match val().as_str() {
                    "same" => Views::Same,
                    "distinct" => Views::Distinct,
                    "mixed" => Views::Mixed,
                    v => panic!("--views {v}: same, distinct or mixed"),
                }
            }
            _ if url.is_none() => url = Some(a),
            _ => panic!("unexpected argument {a}"),
        }
    }
    let url = url.expect("usage: webload ws://HOST:PORT/ws [options]");
    let o = Opts {
        views,
        base,
        secs,
        bins,
        zoom,
        warmup,
        codec,
        pack,
    };
    let tasks: Vec<_> = (0..n)
        .map(|k| tokio::spawn(session(url.clone(), k, o)))
        .collect();
    println!(
        "{:>3}  {:<34} {:>9} {:>5} {:>7} {:>9} {:>11} {:>13}",
        "#", "dial / view", "audio S/s", "gaps", "wf fps", "fresh fps", "drops a/wf", "kB/s a/wf"
    );
    let mut fresh = Vec::new();
    for (k, t) in tasks.into_iter().enumerate() {
        let s = t.await.expect("session task");
        if let Some(e) = &s.error {
            println!("{k:>3}  {:<34} error: {e}", s.label);
            continue;
        }
        if k == 0
            && s.spec.1 > 0
            && let Some(path) = std::env::var_os("WEBLOAD_DUMP")
        {
            let (sum, n, f0, df) = &s.spec;
            let nf = *n as f64;
            let text: String = sum
                .iter()
                .zip(&s.spec_db)
                .enumerate()
                .map(|(i, (p, d))| {
                    format!(
                        "{:.1} {:.2} {:.2}\n",
                        f0 + i as f64 * df,
                        10.0 * (p / nf).log10(),
                        (d.1 / nf - (d.0 / nf).powi(2)).max(0.0).sqrt()
                    )
                })
                .collect();
            std::fs::write(path, text).expect("WEBLOAD_DUMP");
        }
        let f = s.fresh as f64 / secs;
        fresh.push(f);
        println!(
            "{k:>3}  {:<34} {:>9.0} {:>5} {:>7.1} {:>9.1} {:>5}/{:<5} {:>6.1}/{:<6.1}",
            s.label,
            s.audio as f64 / secs,
            s.gaps,
            s.lines as f64 / secs,
            f,
            s.drops.0,
            s.drops.1,
            s.bytes.0 as f64 / secs / 1e3,
            s.bytes.1 as f64 / secs / 1e3
        );
    }
    if !fresh.is_empty() {
        let min = fresh.iter().copied().fold(f64::MAX, f64::min);
        let max = fresh.iter().copied().fold(0.0, f64::max);
        println!("fresh lines/s: min {min:.1}, max {max:.1}");
    }
}
