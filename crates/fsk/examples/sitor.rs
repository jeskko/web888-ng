// SPDX-License-Identifier: GPL-3.0-or-later
//! SITOR-B (NAVTEX) on synthetic signals, by SNR (2500 Hz) and fading:
//! of the characters sent, the share read right, read wrong and believed,
//! read weakly (right or wrong), and not read (`*` or nothing), with the
//! parameters known; and whether [`analyze`] finds the signal by itself.
//!
//!     cargo run --release -p web888-fsk --example sitor [SEEDS]

use web888_cw::dsp::Rng;
use web888_fsk::analyze::{FskDecoder, FskParams, Mode, analyze, is_valid};
use web888_fsk::charset::{Ccir476, ccir476_encode};
use web888_fsk::synth::{self, Cond};

const FS: f64 = 4000.0;
const PHASING: usize = 16;
const TEXT: &str = "ZCZC EA12\nGALE WARNING 231200 UTC DEC\nNORTHERN BALTIC: SW 18 M/S, LATER W 21.\nVISIBILITY 2-5 NM IN RAIN.\nWRECK IN 59-24.5N 024-11.2E, 0.5 NM BERTH REQUESTED\nNNNN\n";

fn params() -> FskParams {
    let mut p = FskParams::new(-85.0, 85.0, 100.0);
    p.mode = Mode::Sitor;
    p.charset = "CCIR476".into();
    p.ndata = 7;
    p.stop = 0.0;
    p
}

fn main() {
    let seeds: u64 = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let text = TEXT.repeat(2);
    let codes = ccir476_encode(&text);
    let mut cs = Ccir476::default();
    let want: Vec<Option<char>> = codes.iter().map(|&c| cs.char(c)).collect();
    let seg = synth::sitor_bits(&text, PHASING);
    let sent = want.iter().flatten().count() as f64;
    println!("channel          SNR    right  wrong  weak+  weak-  unread   found");
    // name, spread (Hz), each tone on its own, SNRs
    let sets: [(&str, f64, bool, &[f64]); 4] = [
        ("steady", 0.0, false, &[-4.0, -6.0, -7.0, -8.0, -9.0, -10.0]),
        ("fading 0.2 Hz", 0.2, false, &[8.0, 4.0, 0.0, -4.0]),
        ("fading 1 Hz", 1.0, false, &[8.0, 4.0, 0.0, -4.0]),
        ("selective 0.5 Hz", 0.5, true, &[8.0, 4.0, 0.0, -4.0]),
    ];
    for (name, spread_hz, selective, snrs) in sets {
        for &snr in snrs {
            let (mut right, mut wrong, mut wr, mut ww, mut found) = (0, 0, 0, 0, 0);
            for seed in 0..seeds {
                let c = Cond {
                    snr_db: Some(snr),
                    spread_hz,
                    selective,
                    ..Cond::new(0.0)
                };
                let x = synth::complex(&seg, 100.0, 170.0, FS, &c, &mut Rng::new(seed));
                let mut dec = FskDecoder::new(FS, params(), 0.0);
                let mut items = Vec::new();
                for b in x.chunks(1000) {
                    items.extend(dec.feed(b));
                }
                for it in &items {
                    // the slot pair the character's first bit is in
                    let j = ((it.0 * 100.0 - 0.5) / 14.0).round() as isize - PHASING as isize;
                    let Some(Some(w)) = usize::try_from(j).ok().and_then(|j| want.get(j)) else {
                        continue;
                    };
                    let ok = it.1.starts_with(*w);
                    match (it.1 == "*", FskDecoder::weak(it), ok) {
                        (true, _, _) => {}
                        (_, false, true) => right += 1,
                        (_, false, false) => wrong += 1,
                        (_, true, true) => wr += 1,
                        (_, true, false) => ww += 1,
                    }
                }
                let r = analyze(&x, FS, None, 0.0);
                found +=
                    u32::from(is_valid(&r, 12) && r.params.is_some_and(|p| p.mode == Mode::Sitor));
            }
            let n = sent * seeds as f64;
            let pc = |v: i32| 100.0 * f64::from(v) / n;
            println!(
                "{name:16} {snr:>4.0}  {:>6.1} {:>6.2} {:>6.1} {:>6.2} {:>7.1}  {found:>3}/{seeds}",
                pc(right),
                pc(wrong),
                pc(wr),
                pc(ww),
                pc(n as i32 - right - wrong - wr - ww),
            );
        }
    }
}
