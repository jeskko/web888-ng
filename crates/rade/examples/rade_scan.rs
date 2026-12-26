// SPDX-License-Identifier: GPL-3.0-or-later
//! Looks for RADE V2 signals in wideband I/Q (`web888_client.py wide`:
//! 60 kS/s cf32):
//!
//!   rade_scan IQ.sigmf-data CENTRE_HZ OUT_PREFIX [STEP_HZ]
//!
//! Tries each dial of a grid (500 Hz) within ±20 kHz, in both sidebands,
//! and again nearer where a signal says it is mistuned. A line for each
//! find: dial, sideband, seconds in sync, SNR, offset; its speech to
//! OUT_PREFIX-DIAL-SIDEBAND.wav. A signal is found in the wrong sideband
//! too (as garble), and strong voice or noise can give a few short finds
//! at −4 dB and less: only the speech tells.

use num_complex::Complex32;
use web888_rade::{Between, Receiver};

const FS: f32 = 60_000.0;

/// USB audio at 12 kHz: 300 to 2700 Hz above `dial` (Hz from the centre).
fn usb(iq: &[Complex32], dial: f32, taps: &[f32]) -> Vec<f32> {
    let w = -std::f64::consts::TAU * (dial + 1500.0) as f64 / FS as f64;
    let x: Vec<Complex32> = iq
        .iter()
        .enumerate()
        .map(|(i, v)| v * Complex32::from_polar(1.0, (w * i as f64 % std::f64::consts::TAU) as f32))
        .collect();
    x.windows(taps.len())
        .step_by(5)
        .enumerate()
        .map(|(k, x)| {
            let y: Complex32 = x.iter().zip(taps).map(|(x, h)| x * h).sum();
            // back up by 1500 Hz: an eighth of the rate
            (y * Complex32::cis(std::f32::consts::TAU * (k % 8) as f32 / 8.0)).re
        })
        .collect()
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let b = std::fs::read(&a[0]).expect("the input");
    let f = |c: &[u8; 4]| f32::from_le_bytes(*c);
    let iq: Vec<Complex32> = b
        .as_chunks::<8>()
        .0
        .iter()
        .map(|c| Complex32::new(f(c[..4].try_into().unwrap()), f(c[4..].try_into().unwrap())))
        .collect();
    let centre: f64 = a[1].parse().expect("the centre in Hz");
    let step: f64 = a
        .get(3)
        .map_or(500.0, |s| s.parse().expect("the step in Hz"));
    // a low-pass to 1200 Hz
    let taps: Vec<f32> = (0..161)
        .map(|i| {
            let t = std::f32::consts::PI * (i as f32 - 80.0);
            let b = 2400.0 / FS;
            let s = if t == 0.0 { b } else { (t * b).sin() / t };
            s * (0.5 + 0.5 * (t / 80.5).cos())
        })
        .collect();
    for (sideband, iq, centre) in [
        ("USB", iq.clone(), centre),
        // LSB: the spectrum turned round, frequencies negative
        ("LSB", iq.iter().map(|v| v.conj()).collect(), -centre),
    ] {
        scan(&iq, centre, sideband, step, &taps, &a[2]);
    }
}

fn scan(iq: &[Complex32], centre: f64, sideband: &str, step: f64, taps: &[f32], out: &str) {
    let first = ((centre - 20_000.0) / step).ceil() as i64;
    let last = ((centre + 17_000.0) / step).floor() as i64;
    let mut dials: Vec<(f64, bool)> = (first..=last).map(|k| (k as f64 * step, true)).collect();
    let mut found: Vec<f64> = Vec::new();
    while let Some((dial, again)) = dials.pop() {
        if found.iter().any(|f| (f - dial).abs() < 100.0) {
            continue;
        }
        let audio = usb(iq, (dial - centre) as f32, taps);
        let mut r = Receiver::new(Between::Nothing).unwrap();
        let mut speech = Vec::new();
        let (mut n, mut snr, mut off, mut wrong, mut to) = (0, 0.0, 0.0, 0, 0.0);
        for x in audio.chunks(480) {
            r.push(x, &mut speech);
            let s = r.status();
            if s.sync {
                n += 1;
                snr += s.snr;
                off += s.offset;
            } else if s.mistuned != 0 {
                wrong += 1;
                to = s.offset;
            }
        }
        let secs = n as f32 * 0.04;
        if secs >= 2.0 {
            found.push(dial);
            println!(
                "{:.0} Hz {sideband}: {secs:.1} s, {} overs, SNR {:.1} dB, {:+.1} Hz",
                dial.abs(),
                r.overs(),
                snr / n as f32,
                off / n as f32
            );
            let mut w =
                b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data"
                    .to_vec();
            w.extend((speech.len() as u32 * 2).to_le_bytes());
            w.extend(
                speech
                    .iter()
                    .flat_map(|v| ((v * 32767.0) as i16).to_le_bytes()),
            );
            let size = (w.len() as u32 - 8).to_le_bytes();
            w[4..8].copy_from_slice(&size);
            std::fs::write(format!("{out}-{:.0}-{sideband}.wav", dial.abs()), w)
                .expect("the output");
        } else if again && wrong > 25 {
            dials.push((dial + to as f64, false));
        }
    }
}
