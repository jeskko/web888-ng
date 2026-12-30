// SPDX-License-Identifier: GPL-3.0-or-later
//! PACTOR calls in 12 kHz mono audio (raw f32): `pactor FILE.f32 [LO HI]`
//! (their middles, Hz).

use web888_pactor::{Decoder, RATE};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let raw = std::fs::read(&args[0]).expect("file");
    let (raw, _) = raw.as_chunks::<4>();
    let x: Vec<f32> = raw.iter().map(|b| f32::from_le_bytes(*b)).collect();
    let at = |i: usize, or: f64| args.get(i).map_or(or, |v| v.parse().expect("Hz"));
    let mut d = Decoder::new(at(1, 400.0), at(2, 2600.0));
    let began = std::time::Instant::now();
    let mut out: Vec<_> = x.chunks(4096).flat_map(|c| d.push(c)).collect();
    out.extend(d.finish());
    for h in &out {
        println!(
            "{:8.2} {:8.2} {:6.0} Hz {:3.0} dB {:?} {} DE {}",
            h.start,
            h.end,
            h.freq,
            h.snr,
            h.kind,
            h.to.as_deref().unwrap_or("-"),
            h.from.as_deref().unwrap_or("?")
        );
    }
    println!(
        "{} lines; {:.1} s of audio in {:.2} s",
        out.len(),
        x.len() as f64 / RATE,
        began.elapsed().as_secs_f64()
    );
}
