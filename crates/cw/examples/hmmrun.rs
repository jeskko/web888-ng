// SPDX-License-Identifier: GPL-3.0-or-later
//! The offline HMM decoder ([`web888_cw::hmm`]) on channel files: each a
//! raw cf32_le file (interleaved I/Q, little-endian f32) at 500 S/s, the
//! carrier within about ±15 Hz of 0. Prints one JSON line per word:
//!
//!     {"file": "...", "word": "CQ", "t0": 12.34, "t1": 12.80, "conf": 0.97, "cc": [0.99, 0.97]}
//!
//! `t0`/`t1` are the start of the word's first mark and the end of its
//! last (s from the file's start), `cc` the characters' confidences
//! (posterior probabilities) and `conf` their minimum. Files decode in
//! parallel (`HMM_THREADS`, default: all cores); each one's lines come
//! out together, in the order of the arguments.
//!
//!     cargo run --release -p web888-cw --example hmmrun FILE [more files…]

use num_complex::Complex32;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use web888_cw::hmm;

fn read_cf32(path: &str) -> std::io::Result<Vec<Complex32>> {
    let b = std::fs::read(path)?;
    Ok(b.as_chunks::<8>()
        .0
        .iter()
        .map(|c| {
            Complex32::new(
                f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
            )
        })
        .collect())
}

/// A JSON string literal.
fn js(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn lines(path: &str) -> String {
    let x = match read_cf32(path) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{path}: {e}");
            return String::new();
        }
    };
    let r = hmm::decode(&x, &hmm::HmmOpts::default());
    let mut out = String::new();
    for w in r.words() {
        let conf = w.cc.iter().copied().fold(1.0f64, f64::min);
        let cc: Vec<String> = w.cc.iter().map(|c| format!("{c:.3}")).collect();
        out.push_str(&format!(
            "{{\"file\": {}, \"word\": {}, \"t0\": {:.3}, \"t1\": {:.3}, \"conf\": {conf:.3}, \"cc\": [{}]}}\n",
            js(path),
            js(&w.text),
            w.t0,
            w.t1,
            cc.join(", ")
        ));
    }
    out
}

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        eprintln!("usage: hmmrun FILE [more files…]  (cf32_le I/Q at 500 S/s)");
        std::process::exit(2);
    }
    let threads = std::env::var("HMM_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
        .clamp(1, files.len());
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<Option<String>>> = Mutex::new(vec![None; files.len()]);
    let printed = Mutex::new(0usize);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= files.len() {
                        break;
                    }
                    let l = lines(&files[i]);
                    done.lock().unwrap()[i] = Some(l);
                    // print what is ready, in order
                    let mut p = printed.lock().unwrap();
                    let mut d = done.lock().unwrap();
                    let mut so = std::io::stdout().lock();
                    while *p < files.len() {
                        match d[*p].take() {
                            Some(l) => {
                                let _ = so.write_all(l.as_bytes());
                                *p += 1;
                            }
                            None => break,
                        }
                    }
                    let _ = so.flush();
                }
            });
        }
    });
}
