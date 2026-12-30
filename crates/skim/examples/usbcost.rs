// SPDX-License-Identifier: GPL-3.0-or-later
//! What the skimmers' channel filters cost: `usbcost [CHANNELS] [SECONDS]`
//! filters that many channels of 12 kS/s blocks of 40, as the DSP pool
//! does, a block of 64 frames after the other for all of them.

use std::time::Instant;
use web888_radio::{Iq32, RxBlock};
use web888_skim::usb::UsbAudio;

fn main() {
    let mut args = std::env::args().skip(1).map(|a| a.parse().unwrap());
    let (n, secs) = (args.next().unwrap_or(16), args.next().unwrap_or(20));
    let (nch, frames) = (40, 64);
    let mut v = 1i32;
    let blocks: Vec<RxBlock> = (0..32)
        .map(|_| RxBlock {
            nch,
            iq: (0..nch * frames)
                .map(|_| {
                    v = v.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    Iq32 {
                        i: v >> 12,
                        q: v.rotate_left(9) >> 12,
                    }
                })
                .collect(),
            ..Default::default()
        })
        .collect();
    let mut chans: Vec<(UsbAudio, Vec<f32>)> =
        (0..n).map(|_| (UsbAudio::new(12_000.0), vec![])).collect();
    let (mut sum, mut count) = (0f64, 0);
    let rounds = secs * 12_000 / frames;
    let t = Instant::now();
    for k in 0..rounds {
        for (ch, (usb, audio)) in chans.iter_mut().enumerate() {
            audio.clear();
            usb.block(&blocks[k % blocks.len()], ch % nch, audio);
            count += audio.len();
            sum += audio.iter().map(|&a| (a * a) as f64).sum::<f64>();
        }
    }
    println!(
        "{:.3} % of a core a channel ({count} samples, power {:.6e})",
        100.0 * t.elapsed().as_secs_f64() / (n * secs) as f64,
        sum / count as f64
    );
}
