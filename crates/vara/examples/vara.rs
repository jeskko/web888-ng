// SPDX-License-Identifier: GPL-3.0-or-later
//! Stations in 12 kHz mono audio (raw f32, USB, VARA's middle at 1500 Hz):
//! `vara FILE.f32`. Traffic frames are counted only; `-d` lists them.
//! `-5`: 500 Hz only, as the skimmer.

use web888_vara::{Decoder, Frame, RATE};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let all = args.iter().position(|a| a == "-d").map(|i| args.remove(i));
    let narrow = args.iter().position(|a| a == "-5").map(|i| args.remove(i));
    let raw = std::fs::read(&args[0]).expect("file");
    let x: Vec<f32> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let mut d = match narrow {
        Some(_) => Decoder::calling(),
        None => Decoder::default(),
    };
    let began = std::time::Instant::now();
    let mut out = vec![];
    for c in x.chunks(4096) {
        out.extend(d.push(c));
    }
    out.extend(d.finish());
    let mut data = 0;
    for h in &out {
        data += u32::from(h.frame == Frame::Data);
        if all.is_none() && h.frame == Frame::Data {
            continue;
        }
        println!(
            "{:8.2} {:4} level {:2} {:+5.1} Hz {:3.0} dB {:2}/24 {:3} B{} {:?}",
            h.start,
            h.bandwidth,
            h.level,
            h.offset,
            h.snr,
            h.pilots,
            h.bytes,
            if h.compressed { " compressed" } else { "" },
            h.frame
        );
    }
    println!(
        "{} frames with stations, {data} of traffic; {:.1} s of audio in {:.2} s",
        out.len() as u32 - data,
        x.len() as f64 / RATE,
        began.elapsed().as_secs_f64()
    );
}
