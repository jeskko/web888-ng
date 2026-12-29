// SPDX-License-Identifier: GPL-3.0-or-later
//! Decodes 12 kHz mono audio (raw f32) to a line per transmission:
//! `ale FILE.f32 [HH:MM:SS]`. With `-w`, its words too.

use web888_ale::{Decoder, RATE, frame};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let words = args.iter().position(|a| a == "-w").map(|i| args.remove(i));
    let raw = std::fs::read(&args[0]).expect("file");
    let t0 = args.get(1).map_or(0.0, |t| {
        t.split(':')
            .fold(0.0, |s, p| s * 60.0 + p.parse::<f64>().unwrap())
    });
    let x: Vec<f32> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let mut d = Decoder::new();
    let began = std::time::Instant::now();
    let mut out = vec![];
    for c in x.chunks(4096) {
        out.extend(d.push(c));
    }
    out.extend(d.finish());
    for t in out.iter().filter(|t| t.done) {
        let f = frame::read(&t.words);
        let s = t0 + t.start;
        println!(
            "{:02}:{:02}:{:04.1} {:5.1} s {:4.0} Hz {:3.0} dB {:?} to {:?} from {:?} open {:?} msg {:?} cmd {:?}{}{}",
            (s / 3600.0) as u32 % 24,
            (s / 60.0) as u32 % 60,
            s % 60.0,
            t.end - t.start,
            t.hz,
            t.snr,
            f.kind,
            f.to,
            f.from,
            f.open,
            f.messages,
            f.commands,
            if f.checked { " CRC ok" } else { "" },
            if f.gaps { " gaps" } else { "" },
        );
        if words.is_some() {
            for w in &t.words {
                match w {
                    Some(h) => print!(
                        " {} {:?} {:.2};",
                        h.word.preamble().name(),
                        String::from_utf8_lossy(&h.word.chars()),
                        h.fit
                    ),
                    None => print!(" -;"),
                }
            }
            println!();
        }
    }
    eprintln!(
        "{:.0} s of audio in {:.1} s",
        x.len() as f64 / RATE,
        began.elapsed().as_secs_f64()
    );
}
