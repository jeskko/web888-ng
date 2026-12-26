// SPDX-License-Identifier: GPL-3.0-or-later
//! Decodes a recording, or compares the receiver with rade_c:
//!
//!   rade_wav IN.wav OUT.wav            12 kHz mono, as the receiver runs
//!   rade_wav --ref IN.wav OUT.wav PREFIX [WEIGHTS]
//!
//! With `--ref` the input is 8 kHz, the vocoder starts as `rade_rx_wav`
//! starts it, and PREFIX.{features,sync,snr,offset,timing}.f32 are written
//! as `rade_rx_wav --v2 -f … --write_…` does (20 features a frame, not
//! 36), to compare with tools/rade/compare.py.

use num_complex::Complex32;
use std::io::Write;
use web888_rade::{Between, Blob, FEATURES, FRAME, Fargan, MODEL, Modem, Receiver, VOCODER};

fn read(path: &str) -> (u32, Vec<f32>) {
    let b = std::fs::read(path).expect("the input");
    let rate = u32::from_le_bytes(b[24..28].try_into().unwrap());
    let at = b
        .windows(4)
        .position(|w| w == b"data")
        .expect("a data chunk")
        + 8;
    let x = b[at..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0);
    (rate, x.collect())
}

fn write(path: &str, x: &[f32]) {
    let n = x.len() as u32 * 2;
    let mut b = Vec::new();
    b.extend(b"RIFF");
    b.extend((36 + n).to_le_bytes());
    b.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    b.extend(16_000u32.to_le_bytes());
    b.extend(32_000u32.to_le_bytes());
    b.extend(b"\x02\0\x10\0data");
    b.extend(n.to_le_bytes());
    for v in x {
        b.extend(((v * 32768.0).clamp(-32767.0, 32767.0).round() as i16).to_le_bytes());
    }
    std::fs::write(path, b).expect("the output");
}

fn floats(path: String, x: &[f32]) {
    let mut f = std::fs::File::create(path).expect("the output");
    let b: Vec<u8> = x.iter().flat_map(|v| v.to_le_bytes()).collect();
    f.write_all(&b).unwrap();
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a[0] != "--ref" {
        let (rate, x) = read(&a[0]);
        assert_eq!(rate, 12_000, "12 kHz, please");
        let mut r = Receiver::new(Between::Nothing).unwrap();
        let (mut y, mut at, mut call) = (Vec::new(), 0, String::new());
        let t = std::time::Instant::now();
        for x in x.chunks(512) {
            r.push(x, &mut y);
            at += x.len();
            if r.call() != call {
                call = r.call().into();
                if !call.is_empty() {
                    println!("{:.1} s: {call}", at as f64 / 12e3);
                }
            }
        }
        let took = t.elapsed().as_secs_f64();
        write(&a[1], &y);
        println!(
            "{:.1} s in, {:.1} s of speech, {} overs, {:.0} times real time",
            x.len() as f64 / 12e3,
            y.len() as f64 / 16e3,
            r.overs(),
            x.len() as f64 / 12e3 / took
        );
        return;
    }
    let (rate, x) = read(&a[1]);
    assert_eq!(rate, 8000);
    let weights = a.get(4).map(|p| std::fs::read(p).expect("the weights"));
    let weights = weights.as_deref().unwrap_or(MODEL);
    let mut m = Modem::new(&Blob::parse(weights).unwrap()).unwrap();
    let mut v = Fargan::new(VOCODER).unwrap();
    let (mut first, mut y) = (Vec::new(), Vec::new());
    let mut log: [Vec<f32>; 5] = Default::default();
    let mut hints = Vec::new();
    let mut at = 0;
    while at < x.len() {
        let n = m.need();
        let mut b: Vec<Complex32> = (at..at + n)
            .map(|i| Complex32::new(2.0 * x.get(i).copied().unwrap_or(0.0), 0.0))
            .collect();
        at += n;
        let out = m.push(&mut b);
        let s = m.status();
        if s.mistuned != 0 {
            hints.push((at, s.offset));
        }
        for (l, v) in log[1..]
            .iter_mut()
            .zip([s.sync as u8 as f32, s.snr, s.offset, s.timing])
        {
            l.push(v);
        }
        for f in out.features.iter().flatten() {
            log[0].extend_from_slice(f);
            if first.len() < 5 {
                first.push(*f);
                if first.len() == 5 {
                    v.prime(first.as_slice().try_into().unwrap());
                }
                continue;
            }
            let mut pcm = [0f32; FRAME];
            v.synthesize(&mut pcm, f);
            y.extend_from_slice(&pcm);
        }
    }
    write(&a[2], &y);
    for (l, name) in log
        .iter()
        .zip(["features", "sync", "snr", "offset", "timing"])
    {
        floats(format!("{}.{name}.f32", a[3]), l);
    }
    print!(
        "{} frames, {} symbols called mistuned",
        log[0].len() / FEATURES,
        hints.len()
    );
    if let Some(&(first, _)) = hints.first() {
        hints.sort_by(|a, b| a.1.total_cmp(&b.1));
        print!(
            " from {:.1} s, by {:.0} Hz (median)",
            first as f32 / 8e3,
            hints[hints.len() / 2].1
        );
    }
    println!();
}
