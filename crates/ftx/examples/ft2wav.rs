// SPDX-License-Identifier: GPL-3.0-or-later
//! Decode FT2 in 12 kHz WAV files of any length, 7.5 s at a time as the
//! skimmer does: `FILE t snr freq  message  how sync`, t the
//! transmission's start in the file (s).
//!
//!   cargo run --release -p web888-ftx --example ft2wav -- FILES...

use std::time::Instant;
use web888_ftx::{ft2, msg::CallHashes, wav};

fn main() {
    let stats = std::env::var_os("FTX_STATS").is_some();
    let (mut total, mut slots, mut secs) = (0, 0, 0.0);
    for path in std::env::args().skip(1).map(std::path::PathBuf::from) {
        let mut dec = ft2::Decoder::new(Default::default());
        let mut hashes = CallHashes::default();
        let (x, rate) = wav::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(rate, 12_000, "{}: need 12 kHz", path.display());
        let name = path.file_stem().unwrap().to_string_lossy();
        let step = (ft2::SLOT * ft2::RATE) as usize;
        for at in (0..x.len()).step_by(step) {
            let t = Instant::now();
            let end = (at + ft2::SLOT_AUDIO).min(x.len());
            let ds = dec.decode_until(&x[at..end], &mut hashes, None);
            secs += t.elapsed().as_secs_f64();
            slots += 1;
            for d in ds.iter().filter(|d| (0.0..ft2::SLOT).contains(&d.dt)) {
                total += 1;
                println!(
                    "{name} {:8.2} {:3.0} {:6.1}  {:<37} {:2} {:.1}",
                    at as f32 / ft2::RATE + d.dt,
                    d.snr,
                    d.freq,
                    d.message.text,
                    d.how,
                    d.sync
                );
            }
        }
        if stats {
            eprintln!("{:#?}", dec.stats());
        }
    }
    let ms = 1e3 * secs / slots.max(1) as f64;
    eprintln!("{total} decodes, {slots} times 7.5 s, {ms:.1} ms each");
}
