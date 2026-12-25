// SPDX-License-Identifier: GPL-3.0-or-later
//! Decode WSPR-2 WAV files (12 kHz, one 2-minute slot each) and print
//! wsprd-style lines: `HHMM snr dt freq drift message`.
//!
//!   cargo run --release -p web888-wspr --example wsprwav -- DIAL_MHZ FILES...
//!
//! With `WSPR_TIMES` set, each file's CPU and wall time too (stderr).

use std::time::Instant;
use web888_ftx::wav;
use web888_wspr::{Config, Decoder};

/// This process's CPU time so far (s, Linux; NaN elsewhere).
fn cpu() -> f64 {
    std::fs::read_to_string("/proc/self/sched")
        .ok()
        .and_then(|s| {
            let l = s.lines().find(|l| l.starts_with("se.sum_exec_runtime"))?;
            l.split(':').nth(1)?.trim().parse::<f64>().ok()
        })
        .map_or(f64::NAN, |ms| ms / 1e3)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dial: f64 = args.next().expect("dial MHz").parse().expect("dial MHz");
    let mut cfg = Config::default();
    if let Some(c) = std::env::var("WSPR_CYCLES")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        cfg.maxcycles = c;
    }
    if let Some(v) = std::env::var("WSPR_ODDS").ok().and_then(|v| v.parse().ok()) {
        cfg.odds = v;
    }
    let mut dec = Decoder::new(cfg);
    let mut secs = 0.0;
    let times = std::env::var_os("WSPR_TIMES").is_some();
    for path in args {
        let path = std::path::Path::new(&path);
        let (x, rate) = wav::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(rate, 12_000, "{}: need 12 kHz", path.display());
        let stem = path.file_stem().unwrap().to_string_lossy();
        let hhmm = &stem.rsplit('_').next().unwrap_or("000000")[..4];
        let (t, c) = (Instant::now(), cpu());
        let ds = dec.decode(&x);
        let wall = t.elapsed().as_secs_f64();
        secs += wall;
        if times {
            let c = cpu() - c;
            eprintln!("{stem}: {} decodes, {c:.2} s CPU, {wall:.2} s", ds.len());
        }
        for d in ds {
            println!(
                "{hhmm} {:3.0} {:4.1} {:10.6} {:2}  {} ",
                d.snr,
                d.dt,
                dial + d.freq / 1e6,
                d.drift as i32,
                d.message.text
            );
        }
    }
    eprintln!("{secs:.2} s decoding");
}
