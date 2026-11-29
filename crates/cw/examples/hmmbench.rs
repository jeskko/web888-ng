// SPDX-License-Identifier: GPL-3.0-or-later
//! The offline HMM decoder ([`web888_cw::hmm`]) against the classical
//! ([`web888_cw::decode`]) and the neural ([`web888_cw::net`]) decoder on
//! the same synthetic channels (`synth.rs`):
//!
//! - four SNR bands (in 2500 Hz): 10..20, 0..10, −6..0, −12..−6 dB; each
//!   message at a random speed (12-40 WPM, some with Farnsworth spacing),
//!   hand-keying jitter (0-12 %), and on 40 % of them QSB (Rayleigh, a
//!   Gaussian Doppler spectrum of 0.05-0.5 Hz);
//! - pile-ups: the wanted signal (0-15 dB) and 1-3 others 25-250 Hz away
//!   (within ±6 dB of it, 18-35 WPM), every one fading on its own;
//! - auroral flutter: Doppler spreads of 3-30 Hz, 0-20 dB, 20 or 30 WPM;
//! - noise alone, and neighbours alone (no wanted signal): characters
//!   printed with confidence ≥ 0.9 per minute.
//!
//! Text: QSO words, random callsigns, numbers and random five-character
//! groups (no language model could help). The character error rate is the
//! edit distance without spaces over the reference length, summed over a
//! set. Every decoder is told the carrier is within ±20 Hz of 0 (decode:
//! `f0: Some(0.0), span: 20`; net: `decode_near(.., 0.0, 20.0)`).
//! Calibration: the HMM's characters aligned to the reference, the share
//! kept at each confidence threshold and the share of those right.
//! Speed: CPU time of each decoder (this thread's, from
//! /proc/thread-self/schedstat) over the channel time.
//!
//!     cargo run --release -p web888-cw --example hmmbench [messages per set] [threads]

use num_complex::Complex32;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use web888_cw::dsp::Rng;
use web888_cw::synth::{self, Channel, Keying};
use web888_cw::{DecodeOpts, ENV_FS, decode, hmm, morse, net};

const QSO: &[&str] = &[
    "CQ", "DE", "TEST", "UR", "RST", "5NN", "599", "579", "NAME", "QTH", "TNX", "FER", "QSO", "73",
    "ES", "GL", "PSE", "K", "KN", "BK", "R", "TU", "WX", "HR", "RIG", "ANT", "PWR", "FB", "OM",
    "GM", "HW", "CPY", "AGN", "QRZ", "QSL", "?", "=", "DR", "SRI", "QRM", "QSB",
];

fn callsign(r: &mut Rng) -> String {
    let l = |r: &mut Rng| (b'A' + (r.uniform() * 26.0) as u8) as char;
    let d = |r: &mut Rng| (b'0' + (r.uniform() * 10.0) as u8) as char;
    let mut s = String::new();
    match (r.uniform() * 3.0) as u32 {
        0 => s.push(l(r)),
        1 => {
            s.push(l(r));
            s.push(l(r));
        }
        _ => {
            s.push(l(r));
            s.push(d(r));
        }
    }
    s.push(d(r));
    for _ in 0..1 + (r.uniform() * 3.0) as usize {
        s.push(l(r));
    }
    if r.uniform() < 0.1 {
        s.push('/');
        s.push(if r.uniform() < 0.5 { 'P' } else { 'M' });
    }
    s
}

/// `lo` to `lo + span − 1` words.
fn text(r: &mut Rng, lo: usize, span: usize) -> String {
    let words = lo + (r.uniform() * span as f64) as usize;
    const GROUP: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.,?/=";
    let mut w = Vec::new();
    for _ in 0..words {
        let u = r.uniform();
        w.push(if u < 0.4 {
            QSO[(r.uniform() * QSO.len() as f64) as usize].to_string()
        } else if u < 0.7 {
            callsign(r)
        } else if u < 0.85 {
            (0..5)
                .map(|_| GROUP[(r.uniform() * GROUP.len() as f64) as usize] as char)
                .collect()
        } else {
            format!("{}", (r.uniform() * 1000.0) as u32)
        });
    }
    w.join(" ")
}

fn tokens(s: &str) -> Vec<String> {
    morse::chars(&s.replace(' ', ""))
}

/// Edit distance and, per hypothesis token, whether it matched.
fn align(r: &[String], h: &[String]) -> (usize, Vec<bool>) {
    let (n, m) = (r.len(), h.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, v) in d[0].iter_mut().enumerate() {
        *v = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + usize::from(r[i - 1] != h[j - 1]));
        }
    }
    let mut ok = vec![false; m];
    let (mut i, mut j) = (n, m);
    while i > 0 && j > 0 {
        let sub = d[i - 1][j - 1] + usize::from(r[i - 1] != h[j - 1]);
        if d[i][j] == sub {
            ok[j - 1] = r[i - 1] == h[j - 1];
            i -= 1;
            j -= 1;
        } else if d[i][j] == d[i - 1][j] + 1 {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    (d[n][m], ok)
}

fn cpu_ns() -> u64 {
    std::fs::read_to_string("/proc/thread-self/schedstat")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

/// A channel: the wanted text ("" for none) and the samples.
struct Case {
    want: String,
    x: Vec<Complex32>,
    wpm: Option<f64>,
}

fn noise(n: usize, snr_ref: f64, r: &mut Rng) -> Vec<Complex32> {
    // the noise synth.rs adds for unit mark power at snr_ref
    let sd = (ENV_FS / 2500.0 / 10f64.powf(snr_ref / 10.0) / 2.0).sqrt() as f32;
    (0..n)
        .map(|_| Complex32::new(sd * r.normal() as f32, sd * r.normal() as f32))
        .collect()
}

fn band_case(lo: f64, hi: f64, seed: u64) -> Case {
    let mut r = Rng::new(seed);
    let want = text(&mut r, 4, 5);
    let snr = lo + (hi - lo) * r.uniform();
    let wpm = 12.0 * (40.0f64 / 12.0).powf(r.uniform());
    let mut k = Keying {
        jitter: 0.12 * r.uniform(),
        lead: 1.0,
        tail: 1.0,
        ..Keying::new(wpm)
    };
    if wpm > 15.0 && r.uniform() < 0.15 {
        k.farnsworth = Some(wpm * (0.5 + 0.3 * r.uniform()));
    }
    let ch = Channel {
        snr_db: Some(snr),
        spread_hz: if r.uniform() < 0.4 {
            0.05 + 0.45 * r.uniform()
        } else {
            0.0
        },
        ..Channel::new(24.0 * r.uniform() - 12.0)
    };
    let x = synth::complex(&want, &k, &ch, ENV_FS, &mut r);
    Case {
        want,
        x,
        wpm: Some(k.wpm),
    }
}

fn add_neighbours(x: &mut [Complex32], r: &mut Rng, snr: f64, count: usize) {
    for _ in 0..count {
        let off = (25.0 + 225.0 * r.uniform()) * if r.uniform() < 0.5 { -1.0 } else { 1.0 };
        let snr_i = snr + 12.0 * r.uniform() - 6.0;
        let k = Keying {
            jitter: 0.05,
            lead: 0.0,
            tail: 0.0,
            ..Keying::new(18.0 + 17.0 * r.uniform())
        };
        let ch = Channel {
            spread_hz: 0.07 + 0.63 * r.uniform(),
            ..Channel::new(off)
        };
        let t = text(r, 6, 6);
        let s = synth::complex(&t, &k, &ch, ENV_FS, r);
        let a = 10f64.powf((snr_i - snr) / 20.0) as f32;
        let start = (r.uniform() * x.len() as f64 * 0.5) as usize;
        for (i, v) in s.iter().enumerate() {
            if start + i < x.len() {
                x[start + i] += v * a;
            }
        }
    }
}

fn pileup_case(seed: u64) -> Case {
    let mut r = Rng::new(seed);
    let want = text(&mut r, 4, 4);
    let snr = 15.0 * r.uniform();
    let k = Keying {
        jitter: 0.05,
        lead: 1.0,
        tail: 1.0,
        ..Keying::new(18.0 + 17.0 * r.uniform())
    };
    let ch = Channel {
        snr_db: Some(snr),
        spread_hz: 0.07 + 0.63 * r.uniform(),
        ..Channel::new(20.0 * r.uniform() - 10.0)
    };
    let mut x = synth::complex(&want, &k, &ch, ENV_FS, &mut r);
    let n = 1 + (r.uniform() * 3.0) as usize;
    add_neighbours(&mut x, &mut r, snr, n);
    Case {
        want,
        x,
        wpm: Some(k.wpm),
    }
}

fn flutter_case(seed: u64) -> Case {
    let mut r = Rng::new(seed);
    let want = text(&mut r, 4, 4);
    let spreads = [3.0, 10.0, 20.0, 30.0];
    let k = Keying {
        jitter: 0.05,
        lead: 1.0,
        tail: 1.0,
        ..Keying::new(if r.uniform() < 0.5 { 20.0 } else { 30.0 })
    };
    let ch = Channel {
        snr_db: Some(20.0 * r.uniform()),
        spread_hz: spreads[(r.uniform() * 4.0) as usize],
        ..Channel::new(10.0 * r.uniform() - 5.0)
    };
    let x = synth::complex(&want, &k, &ch, ENV_FS, &mut r);
    Case {
        want,
        x,
        wpm: Some(k.wpm),
    }
}

/// A long channel (~5 min): overs of 20-50 words at their own speeds
/// (12-35 WPM), 0-10 dB, some with QSB, with 3-15 s of silence between.
fn long_case(seed: u64) -> Case {
    let mut r = Rng::new(seed);
    let snr_ref = 0.0;
    let mut x: Vec<Complex32> = Vec::new();
    let mut want = Vec::new();
    while (x.len() as f64) < 300.0 * ENV_FS {
        let gap = (3.0 + 12.0 * r.uniform()) * ENV_FS;
        x.extend(noise(gap as usize, snr_ref, &mut r));
        let t = text(&mut r, 20, 30);
        let snr = 10.0 * r.uniform();
        let k = Keying {
            jitter: 0.08 * r.uniform(),
            lead: 0.0,
            tail: 0.0,
            ..Keying::new(12.0 + 23.0 * r.uniform())
        };
        let ch = Channel {
            snr_db: None,
            spread_hz: if r.uniform() < 0.4 {
                0.05 + 0.45 * r.uniform()
            } else {
                0.0
            },
            ..Channel::new(16.0 * r.uniform() - 8.0)
        };
        let sgl = synth::complex(&t, &k, &ch, ENV_FS, &mut r);
        // the signal at its SNR over the channel's noise (snr_ref)
        let a = 10f64.powf((snr - snr_ref) / 20.0) as f32;
        let nz = noise(sgl.len(), snr_ref, &mut r);
        x.extend(sgl.iter().zip(&nz).map(|(s, n)| s * a + n));
        want.push(t);
    }
    x.extend(noise((5.0 * ENV_FS) as usize, snr_ref, &mut r));
    Case {
        want: want.join(" "),
        x,
        wpm: None,
    }
}

/// 60 s of noise alone, or with neighbours.
fn empty_case(seed: u64, neighbours: bool) -> Case {
    let mut r = Rng::new(seed);
    let snr_ref = 5.0 + 10.0 * r.uniform();
    let mut x = noise((60.0 * ENV_FS) as usize, snr_ref, &mut r);
    if neighbours {
        add_neighbours(&mut x, &mut r, snr_ref, 3);
        add_neighbours(&mut x, &mut r, snr_ref, 3);
    }
    Case {
        want: String::new(),
        x,
        wpm: None,
    }
}

#[derive(Default, Clone)]
struct Tally {
    refs: usize,
    errs: [usize; 3],
    cpu: [f64; 3],
    secs: f64,
    sure_per_min: f64,
    /// Overs whose speed the HMM found within 20 %, of those with a known speed.
    speed_ok: usize,
    speed_n: usize,
    /// (confidence, right) of the HMM's characters.
    conf: Vec<(f64, bool)>,
}

fn run(case: &Case) -> Tally {
    let rt = tokens(&case.want);
    let mut t = Tally {
        refs: rt.len(),
        secs: case.x.len() as f64 / ENV_FS,
        ..Default::default()
    };
    let c0 = cpu_ns();
    let ho = hmm::HmmOpts {
        wpm: case.wpm.filter(|_| std::env::var("ORACLE").is_ok()),
        ..Default::default()
    };
    let h = hmm::decode(&case.x, &ho);
    let c1 = cpu_ns();
    let opts = DecodeOpts {
        f0: Some(0.0),
        span: 20.0,
        ..Default::default()
    };
    let d = decode(&case.x, &opts).text;
    let c2 = cpu_ns();
    let n: String = net::decode_near(&case.x, 0.0, 0.0, 20.0)
        .into_iter()
        .map(|c| c.1)
        .collect();
    let c3 = cpu_ns();
    t.cpu = [
        (c1 - c0) as f64 * 1e-9,
        (c2 - c1) as f64 * 1e-9,
        (c3 - c2) as f64 * 1e-9,
    ];
    let hc: Vec<&hmm::HmmChar> = h.chars.iter().filter(|c| c.ch != " ").collect();
    let ht: Vec<String> = hc.iter().map(|c| c.ch.clone()).collect();
    let (e, ok) = align(&rt, &ht);
    t.errs[0] = e;
    t.errs[1] = align(&rt, &tokens(&d)).0;
    t.errs[2] = align(&rt, &tokens(&n)).0;
    t.conf = hc.iter().zip(&ok).map(|(c, &o)| (c.conf, o)).collect();
    if let Some(w) = case.wpm {
        t.speed_n += 1;
        if h.overs
            .iter()
            .any(|o| (o.wpm / w).ln().abs() < 0.2f64.ln_1p())
        {
            t.speed_ok += 1;
        }
    }
    t.sure_per_min = hc.iter().filter(|c| c.conf >= 0.9).count() as f64 / (t.secs / 60.0);
    if std::env::var("VERBOSE").is_ok() {
        println!(
            "  want {:?} ({:?} WPM; found {:?})\n   hmm {:?}\n   dec {:?}\n   net {:?}",
            case.want,
            case.wpm.map(|w| w.round()),
            h.overs.iter().map(|o| o.wpm.round()).collect::<Vec<_>>(),
            h.text(),
            d,
            n
        );
    }
    t
}

fn merge(a: &mut Tally, b: Tally) {
    a.refs += b.refs;
    for i in 0..3 {
        a.errs[i] += b.errs[i];
        a.cpu[i] += b.cpu[i];
    }
    a.secs += b.secs;
    a.sure_per_min += b.sure_per_min;
    a.speed_ok += b.speed_ok;
    a.speed_n += b.speed_n;
    a.conf.extend(b.conf);
}

fn run_set(name: &str, n: usize, threads: usize, make: &(dyn Fn(u64) -> Case + Sync)) -> Tally {
    let next = AtomicUsize::new(0);
    let total = Mutex::new(Tally::default());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    if std::env::var("CASE").is_ok_and(|c| c != i.to_string()) {
                        continue;
                    }
                    let t = run(&make(i as u64));
                    merge(&mut total.lock().unwrap(), t);
                }
            });
        }
    });
    let t = total.into_inner().unwrap();
    let pct = |e: usize| 100.0 * e as f64 / t.refs.max(1) as f64;
    if t.refs > 0 {
        println!(
            "| {name:<22} | {n:>4} | {:>5} | {:>6.1} | {:>6.1} | {:>6.1} | {:>5.0} |",
            t.refs,
            pct(t.errs[0]),
            pct(t.errs[1]),
            pct(t.errs[2]),
            100.0 * t.speed_ok as f64 / t.speed_n.max(1) as f64
        );
    } else {
        println!(
            "| {name:<22} | {n:>4} | {:>5.0} s | conf ≥ 0.9 per minute: {:.2} | characters printed: {} |",
            t.secs,
            t.sure_per_min / n as f64,
            t.conf.len()
        );
    }
    t
}

fn calibration(name: &str, conf: &[(f64, bool)]) {
    let total = conf.len().max(1);
    print!("| {name:<22} |");
    for th in [0.0, 0.5, 0.8, 0.9, 0.95, 0.99] {
        let kept: Vec<&(f64, bool)> = conf.iter().filter(|c| c.0 >= th).collect();
        let right = kept.iter().filter(|c| c.1).count();
        print!(
            " {:>5.1} / {:>5.1} |",
            100.0 * kept.len() as f64 / total as f64,
            100.0 * right as f64 / kept.len().max(1) as f64
        );
    }
    println!();
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n: usize = a.get(1).and_then(|v| v.parse().ok()).unwrap_or(100);
    let threads: usize = a.get(2).and_then(|v| v.parse().ok()).unwrap_or(1);
    let only = std::env::var("SETS").ok();
    let want = |s: &str| only.as_ref().is_none_or(|o| o.split(',').any(|v| v == s));
    println!("character error rate (%), {n} messages per set");
    println!(
        "| set                    | msgs | chars |    hmm | decode |    net | hmm speed ±20 % |"
    );
    println!("|---|---|---|---|---|---|---|");
    let mut sets: Vec<(String, Tally)> = Vec::new();
    for (i, (lo, hi)) in [(10.0, 20.0), (0.0, 10.0), (-6.0, 0.0), (-12.0, -6.0)]
        .into_iter()
        .enumerate()
    {
        let name = format!("SNR {lo:+.0}..{hi:+.0} dB");
        if want(&format!("snr{i}")) {
            let t = run_set(&name, n, threads, &|s| {
                band_case(lo, hi, 1000 * (i as u64 + 1) + s)
            });
            sets.push((name, t));
        }
    }
    if want("pileup") {
        let t = run_set("pile-up", n, threads, &|s| pileup_case(50_000 + s));
        sets.push(("pile-up".into(), t));
    }
    if want("flutter") {
        let t = run_set("flutter 3-30 Hz", n, threads, &|s| flutter_case(60_000 + s));
        sets.push(("flutter 3-30 Hz".into(), t));
    }
    if want("long") {
        let t = run_set("long channels (5 min)", (n / 10).max(4), threads, &|s| {
            long_case(90_000 + s)
        });
        sets.push(("long channels (5 min)".into(), t));
    }
    let ne = (n / 5).max(4);
    if want("empty") {
        run_set("noise alone", ne, threads, &|s| {
            empty_case(70_000 + s, false)
        });
        run_set("neighbours alone", ne, threads, &|s| {
            empty_case(80_000 + s, true)
        });
    }
    println!();
    println!("calibration: share of the HMM's characters kept / share of those right (%)");
    println!(
        "| set                    | all           | ≥ 0.5         | ≥ 0.8         | ≥ 0.9         | ≥ 0.95        | ≥ 0.99        |"
    );
    println!("|---|---|---|---|---|---|---|");
    let mut all = Vec::new();
    let mut tot = Tally::default();
    for (name, t) in &sets {
        calibration(name, &t.conf);
        all.extend(t.conf.iter().copied());
        merge(&mut tot, t.clone());
    }
    calibration("all", &all);
    println!();
    println!(
        "CPU time: {:.0} s of channel; hmm {:.1} s ({:.0}x real time), decode {:.1} s ({:.0}x), net {:.1} s ({:.0}x)",
        tot.secs,
        tot.cpu[0],
        tot.secs / tot.cpu[0],
        tot.cpu[1],
        tot.secs / tot.cpu[1],
        tot.cpu[2],
        tot.secs / tot.cpu[2]
    );
}
