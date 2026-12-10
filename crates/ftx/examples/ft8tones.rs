// SPDX-License-Identifier: GPL-3.0-or-later
//! Decode FT8 WAV files (12 kHz, one slot each) and print one JSON line per
//! decode with its 79 tones, to rebuild the transmitted signal as a known
//! reference (TDoA, `doc/m9-tdoa.md`):
//!
//!   cargo run --release -p web888-ftx --example ft8tones -- FILES...

use web888_ftx::{ft8, msg::CallHashes, tones, wav};

fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn opt(s: &Option<String>) -> String {
    s.as_deref().map_or("null".into(), q)
}

fn main() {
    let mut dec = ft8::Decoder::new(ft8::Config::default());
    let mut hashes = CallHashes::default();
    for path in std::env::args().skip(1) {
        let p = std::path::Path::new(&path);
        let (x, rate) = wav::read(p).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert_eq!(rate, 12_000, "{path}: need 12 kHz");
        for d in dec.decode(&x, &mut hashes) {
            let t: String = tones::ft8(d.bits)
                .iter()
                .map(|t| (b'0' + t) as char)
                .collect();
            println!(
                "{{\"file\":{},\"freq\":{},\"dt\":{},\"snr\":{},\"text\":{},\"sender\":{},\"grid\":{},\"tones\":\"{t}\"}}",
                q(&path),
                d.freq,
                d.dt,
                d.snr,
                q(&d.message.text),
                opt(&d.message.sender),
                opt(&d.message.grid)
            );
        }
    }
}
