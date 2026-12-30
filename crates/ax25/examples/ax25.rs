// SPDX-License-Identifier: GPL-3.0-or-later
//! Packet stations in 12 kHz mono audio (raw f32): `ax25 FILE.f32 [LO HI]`
//! (their middles, Hz; 300 Bd), or `ax25 -v FILE.f32` for 1200 Bd.

use web888_ax25::{Decoder, Modem, RATE};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let vhf = args.iter().position(|a| a == "-v").map(|i| args.remove(i));
    let raw = std::fs::read(&args[0]).expect("file");
    let x: Vec<f32> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let at = |i: usize, or: f64| args.get(i).map_or(or, |v| v.parse().expect("Hz"));
    let mut d = match vhf {
        Some(_) => Decoder::new(Modem::Bell202, 1700.0, 1700.0),
        None => Decoder::new(Modem::Hf, at(1, 400.0), at(2, 2600.0)),
    };
    let began = std::time::Instant::now();
    let mut out = vec![];
    for c in x.chunks(4096) {
        out.extend(d.push(c));
    }
    out.extend(d.finish());
    for h in &out {
        let f = &h.frame;
        println!(
            "{:8.2} {:6.0} Hz {:3.0} dB {:3} B {} {}>{} {:?} {:?}",
            h.start,
            h.freq,
            h.snr,
            h.bytes,
            f.what(),
            f.from,
            f.to,
            f.via,
            f.position
        );
    }
    println!(
        "{} frames; {:.1} s of audio in {:.2} s",
        out.len(),
        x.len() as f64 / RATE,
        began.elapsed().as_secs_f64()
    );
}
