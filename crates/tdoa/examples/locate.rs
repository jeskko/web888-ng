// SPDX-License-Identifier: GPL-3.0-or-later
//! TDoA from SigMF recordings, one per receiver, as web888-client writes
//! them (each capture's `core:datetime`, `web888:timebase.adc_ppm`):
//!
//!   cargo run --release -p web888-tdoa --example locate -- \
//!       [--v 0.9997] [--margin-us 200] [--block 1] [--band LO,HI] [--notch LO,HI]... [--phat] \
//!       [--fs 12000] [--shift HZ] \
//!       [--area LAT0,LON0,LAT1,LON1] [--grid ROWSxCOLS] [--map OUT] \
//!       NAME=BASE@LAT,LON[,DELAY_US] ...
//!
//! BASE.sigmf-meta and BASE.sigmf-data (ci16_le or cf32_le); DELAY_US: the
//! receiver's stamps run late by that much (another kind of receiver).
//! Prints each pair's lag and the fixes; `--map OUT` writes the score
//! grid as OUT.f32 (rows south first, little-endian f32) and OUT.json.
//! `--shift HZ` moves HZ (from the recording's centre) to 0 Hz before the
//! recordings are resampled to `--fs`, so a signal off the centre of a
//! 60 kS/s wide-IQ bin can be analysed at 12 kS/s; `--band` is then
//! relative to the shifted centre.

use num_complex::Complex32 as C32;
use std::fs;
use web888_tdoa::{Area, CorrParams, Params, Point, Recording, Segment, analyse};

/// Seconds since 1970 of an RFC 3339 UTC time ("2026-12-05T01:30:25.41Z").
fn utc(s: &str) -> Option<f64> {
    let s = s.trim_end_matches('Z');
    let (date, time) = s.split_once('T')?;
    let d: Vec<i64> = date
        .split('-')
        .map(|x| x.parse().ok())
        .collect::<Option<_>>()?;
    let (hm, sec) = time.rsplit_once(':')?;
    let (h, m) = hm.split_once(':')?;
    let (y, mo, da) = (d[0], d[1], d[2]);
    // days from civil (Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(
        days as f64 * 86_400.0
            + h.parse::<f64>().ok()? * 3600.0
            + m.parse::<f64>().ok()? * 60.0
            + sec.parse::<f64>().ok()?,
    )
}

fn load(name: &str, base: &str, at: Point, delay: f64, shift: f64) -> Result<Recording, String> {
    let meta: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(format!("{base}.sigmf-meta")).map_err(|e| format!("{base}: {e}"))?,
    )
    .map_err(|e| format!("{base}: {e}"))?;
    let g = &meta["global"];
    let fs_ = g["core:sample_rate"].as_f64().ok_or("no sample rate")?;
    let ppm = g["web888:timebase"]["adc_ppm"].as_f64().unwrap_or(0.0);
    let raw = fs::read(format!("{base}.sigmf-data")).map_err(|e| format!("{base}: {e}"))?;
    let iq: Vec<C32> = match g["core:datatype"].as_str() {
        Some("ci16_le") => raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                C32::new(
                    i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0,
                    i16::from_le_bytes([c[2], c[3]]) as f32 / 32768.0,
                )
            })
            .collect(),
        Some("cf32_le") => raw
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| {
                C32::new(
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                )
            })
            .collect(),
        other => return Err(format!("{base}: datatype {other:?} not handled")),
    };
    let mut iq = iq;
    // A wide-IQ bin is a fixed fraction of the ADC clock: when that runs
    // adc_ppm off, a signal shows up centre × ppm too high (1.5 Hz at 6
    // MHz for -0.25 ppm, measured on carriers; a 1 s block cannot stand
    // that). Mixed back here, unless the recording's centre is already
    // the true one (web888-client since it writes
    // `web888:nominal_frequency`; the server's ADC clock locked to GPS
    // leaves next to nothing either way).
    let c0 = &meta["captures"][0];
    let shift = if c0.get("web888:nominal_frequency").is_some() {
        shift
    } else {
        shift - c0["core:frequency"].as_f64().unwrap_or(0.0) * ppm * 1e-6
    };
    if shift != 0.0 {
        // The mixer's phase is per sample index: between receivers it only
        // differs by a constant, which the correlation's power ignores.
        let w = -std::f64::consts::TAU * shift / fs_;
        for (k, x) in iq.iter_mut().enumerate() {
            let ph = (w * k as f64) % std::f64::consts::TAU;
            *x *= C32::new(ph.cos() as f32, ph.sin() as f32);
        }
    }
    let rate = fs_ * (1.0 + ppm * 1e-6);
    let mut segments = Vec::new();
    for c in meta["captures"].as_array().ok_or("no captures")? {
        let start = c["core:sample_start"].as_u64().ok_or("sample_start")? as usize;
        let t0 = c["core:datetime"]
            .as_str()
            .and_then(utc)
            .ok_or_else(|| format!("{base}: a capture without core:datetime"))?;
        segments.push(Segment { start, t0, rate });
    }
    Ok(Recording {
        name: name.into(),
        at,
        iq,
        segments,
        delay,
    })
}

fn nums(s: &str) -> Vec<f64> {
    s.split(',').filter_map(|x| x.trim().parse().ok()).collect()
}

fn main() {
    let mut p = Params::default();
    let mut corr = CorrParams::default();
    let mut area: Option<Area> = None;
    let (mut rows, mut cols) = (300usize, 400usize);
    let mut map_out: Option<String> = None;
    let mut shift = 0.0;
    let mut recs = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().expect("a value");
        match a.as_str() {
            "--v" => p.v_factor = val().parse().expect("--v"),
            "--margin-us" => p.margin = val().parse::<f64>().expect("--margin-us") * 1e-6,
            "--block" => corr.block = val().parse().expect("--block"),
            "--band" => {
                let v = nums(&val());
                corr.band = Some((v[0], v[1]));
            }
            "--phat" => corr.phat = true,
            "--fs" => p.fs = val().parse().expect("--fs"),
            "--shift" => shift = val().parse().expect("--shift"),
            "--notch" => {
                let v = nums(&val());
                corr.notches.push((v[0], v[1]));
            }
            "--area" => {
                let v = nums(&val());
                area = Some(Area {
                    lat0: v[0],
                    lon0: v[1],
                    lat1: v[2],
                    lon1: v[3],
                });
            }
            "--grid" => {
                let v = val();
                let (r, c) = v.split_once('x').expect("ROWSxCOLS");
                (rows, cols) = (r.parse().unwrap(), c.parse().unwrap());
            }
            "--map" => map_out = Some(val()),
            spec => {
                let (name, rest) = spec.split_once('=').expect("NAME=BASE@LAT,LON");
                let (base, pos) = rest.rsplit_once('@').expect("NAME=BASE@LAT,LON");
                let v = nums(pos);
                let delay = v.get(2).copied().unwrap_or(0.0) * 1e-6;
                match load(name, base, Point::new(v[0], v[1]), delay, shift) {
                    Ok(r) => recs.push(r),
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
            }
        }
    }
    p.corr = corr;
    let t = std::time::Instant::now();
    let an = match analyse(&recs, &p) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    println!(
        "grid {:.1} s from {:.3}; correlated in {:.2} s",
        an.n as f64 / p.fs,
        an.t0,
        t.elapsed().as_secs_f64()
    );
    for pc in &an.pairs {
        println!(
            "{:>6}-{:<6} lag {:+9.2} µs  peak {:.3}  floor {:.4}  quality {:.2}  blocks {}",
            an.names[pc.a],
            an.names[pc.b],
            pc.peak_lag * 1e6,
            pc.peak,
            pc.floor,
            pc.quality(),
            pc.blocks
        );
    }
    for pc in &an.pairs {
        let pk: Vec<String> = pc
            .peaks
            .iter()
            .map(|p| format!("{:+.1}:{:.0}", p.lag * 1e6, p.power / pc.floor))
            .collect();
        println!(
            "{:>6}-{:<6} peaks (µs:x floor) {}",
            an.names[pc.a],
            an.names[pc.b],
            pk.join(" ")
        );
    }
    let g = an.geometry();
    let area = area.unwrap_or_else(|| an.area_around(1500.0));
    let t = std::time::Instant::now();
    let m = g.map(area, rows, cols);
    let fixes = g.fixes(&m, 0.5, 0.6);
    println!(
        "map {rows}x{cols} and fixes in {:.2} s",
        t.elapsed().as_secs_f64()
    );
    for f in &fixes {
        println!(
            "fix {:8.4} {:9.4}  score {:.3}  extent {:.0} km",
            f.lat, f.lon, f.score, f.extent_km
        );
    }
    if let Some(out) = map_out {
        let bytes: Vec<u8> = m.score.iter().flat_map(|v| v.to_le_bytes()).collect();
        fs::write(format!("{out}.f32"), bytes).expect("write map");
        let rx: Vec<String> = an
            .receivers
            .iter()
            .zip(&an.names)
            .map(|(r, n)| format!("{{\"name\":\"{n}\",\"lat\":{},\"lon\":{}}}", r.lat, r.lon))
            .collect();
        let fx: Vec<String> = fixes
            .iter()
            .map(|f| {
                format!(
                    "{{\"lat\":{},\"lon\":{},\"score\":{},\"extent_km\":{}}}",
                    f.lat, f.lon, f.score, f.extent_km
                )
            })
            .collect();
        fs::write(
            format!("{out}.json"),
            format!(
                "{{\"area\":[{},{},{},{}],\"rows\":{rows},\"cols\":{cols},\"receivers\":[{}],\"fixes\":[{}]}}",
                area.lat0, area.lon0, area.lat1, area.lon1, rx.join(","), fx.join(",")
            ),
        )
        .expect("write map json");
    }
}
