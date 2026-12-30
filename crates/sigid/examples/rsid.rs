// SPDX-License-Identifier: GPL-3.0-or-later
//! Reed-Solomon identifiers in 12 kHz mono audio (raw f32, USB):
//! `rsid FILE.f32 [TOP_HZ]`.

use web888_sigid::rsid::Finder;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let raw = std::fs::read(&args[0]).expect("file");
    let x: Vec<f32> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect();
    let mut f = Finder::new(
        args.get(1).map_or(3000.0, |t| t.parse().expect("Hz")),
        false,
    );
    for i in x.chunks(4096).flat_map(|c| f.push(c)) {
        println!("{:8.1} {:6.0} Hz {:2}/15 {}", i.end, i.hz, i.right, i.mode);
    }
}
