// SPDX-License-Identifier: GPL-3.0-or-later
//! Bit errors and lost multiplex frames of the receiver on the standard's
//! channels (annex B.1), next to what table A.1 gives for a perfect
//! receiver (64-QAM, rate 0.6: 14.9, 16.5, 23.2, 22.3, 20.4 dB).
//!
//!   cargo run --release -p web888-drm --example drmbench -- [SECONDS]

use web888_drm::code::Qam;
use web888_drm::phy::Mode;
use web888_drm::rx::{Block, Demodulator, Protection};
use web888_drm::synth::*;

fn run(setup: Setup, paths: &[Path], snr: f32, seconds: usize, seed: u64) -> String {
    let mut rng = Rng(seed);
    let mut tx = Transmitter::new(setup, "Test");
    let n = tx.stream_len();
    let mut sent: Vec<Vec<u8>> = Vec::new();
    let mut x = Vec::new();
    for _ in 0..seconds * 10 / 12 {
        let f: Vec<Vec<u8>> = (0..3)
            .map(|_| (0..n).map(|_| rng.bits() as u8).collect())
            .collect();
        x.extend(tx.super_frame([&f[0], &f[1], &f[2]]));
        sent.extend(f);
    }
    let x = channel(&x, paths, 23.0, snr, 10_000.0, &mut rng);
    let mut d = Demodulator::new();
    let (mut fac, mut sdc) = (0, 0);
    let mut got: Vec<Vec<u8>> = Vec::new();
    for c in x.chunks(4800) {
        d.push(c, &mut |p: &mut Option<Protection>, b: Block| match b {
            Block::Fac(..) => fac += 1,
            Block::Sdc(_) => {
                sdc += 1;
                *p = Some(Protection {
                    higher: 0,
                    levels: [0, setup.protection],
                });
            }
            Block::Msc(b) => got.push(
                b.as_chunks::<8>()
                    .0
                    .iter()
                    .map(|c| c.iter().fold(0, |a, b| a << 1 | b))
                    .collect(),
            ),
        });
    }
    // the first ones have holes from before the start
    let (mut bits, mut lost, mut m) = (0u64, 0, 0);
    let offset = |g: &Vec<u8>| sent.iter().position(|s| s == g);
    let shift = got
        .iter()
        .enumerate()
        .find_map(|(i, g)| offset(g).map(|o| o as i64 - i as i64));
    if let Some(shift) = shift {
        for (i, g) in got.iter().enumerate().skip(4) {
            let Some(s) = sent.get((i as i64 + shift) as usize) else {
                continue;
            };
            let e: u32 = g.iter().zip(s).map(|(a, b)| (a ^ b).count_ones()).sum();
            bits += e as u64;
            lost += (e > 0) as u32;
            m += 1;
        }
    }
    let ber = bits as f64 / (m as f64 * n as f64 * 8.0);
    let q = d.quality;
    format!(
        "snr {snr:5.1}: FAC {:3.0} % SDC {:3.0} % MSC ber {ber:.1e} lost {:3.0} % of {m} (est. {:.1} dB, {:.1} ms, {:.1} Hz)",
        fac as f32 * 250.0 / 6.0 / seconds as f32 * 0.96,
        sdc as f32 * 125.0 / seconds as f32 * 0.96,
        lost as f32 * 100.0 / m.max(1) as f32,
        q.snr,
        q.delay_spread,
        q.doppler,
    )
}

fn main() {
    let seconds = std::env::args().nth(1).map_or(60, |s| s.parse().unwrap());
    let channels: [(Mode, &[Path], f32); 6] = [
        (Mode::A, &[Path(0.0, 1.0, 0.0, 0.0)], 14.9),
        (
            Mode::A,
            &[Path(0.0, 1.0, 0.0, 0.0), Path(1.0, 0.5, 0.1, 0.0)],
            16.5,
        ),
        (
            Mode::B,
            &[
                Path(0.0, 1.0, 0.1, 0.1),
                Path(0.7, 0.7, 0.5, 0.2),
                Path(1.5, 0.5, 1.0, 0.5),
                Path(2.2, 0.25, 2.0, 1.0),
            ],
            23.2,
        ),
        (
            Mode::B,
            &[Path(0.0, 1.0, 1.0, 0.0), Path(2.0, 1.0, 1.0, 0.0)],
            22.3,
        ),
        (
            Mode::B,
            &[Path(0.0, 1.0, 2.0, 0.0), Path(4.0, 1.0, 2.0, 0.0)],
            20.4,
        ),
        (
            Mode::D,
            &[
                Path(0.0, 0.5, 0.1, 0.0),
                Path(2.0, 1.0, 2.4, 1.2),
                Path(4.0, 0.25, 4.8, 2.4),
                Path(6.0, 0.0625, 7.2, 3.6),
            ],
            21.0,
        ),
    ];
    std::thread::scope(|s| {
        let jobs: Vec<_> = channels
            .iter()
            .enumerate()
            .map(|(i, (mode, paths, limit))| {
                s.spawn(move || {
                    let setup = Setup {
                        mode: *mode,
                        occupancy: 3,
                        msc: Qam::Q64,
                        sdc: Qam::Q16,
                        long: true,
                        protection: 1,
                    };
                    let mut t =
                        format!("channel {} (mode {}), limit {limit}\n", i + 1, mode.name());
                    for d in [-2.0, 0.0, 2.0] {
                        t += &format!(
                            "  {}\n",
                            run(setup, paths, limit + d, seconds, 11 + i as u64)
                        );
                    }
                    t
                })
            })
            .collect();
        for j in jobs {
            print!("{}", j.join().unwrap());
        }
    });
}
