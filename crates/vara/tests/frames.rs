// SPDX-License-Identifier: GPL-3.0-or-later
//! Made frames through the receiver.

use web888_vara::level::{CALL, Level, levels};
use web888_vara::{Decoder, Frame, Heard, synth};

fn level(bandwidth: u16, number: usize) -> Level {
    levels(bandwidth)
        .into_iter()
        .find(|l| l.number == number)
        .unwrap()
}

fn hear(l: &Level, body: &[u8], offset: f64, snr: f32, seed: u64) -> Vec<Heard> {
    let mut x = vec![0.0; 7_777];
    x.extend(synth::audio(l, &synth::tones(l, body), offset, 0.1));
    x.resize(x.len() + 6_000, 0.0);
    synth::add_noise(&mut x, synth::sigma(0.1, snr), seed);
    let mut d = Decoder::new(&[l.bandwidth]);
    let mut out: Vec<Heard> = x.chunks(1000).flat_map(|c| d.push(c)).collect();
    out.extend(d.finish());
    out
}

fn beacon() -> Vec<u8> {
    synth::chat(2, "N0CALL", "FN42aa", 23)
}

#[test]
fn beacon_with_locator() {
    let l = level(500, 2);
    let h = hear(&l, &beacon(), 17.0, 0.0, 1);
    assert_eq!(h.len(), 1);
    let grid = "FN42aa".to_string();
    let from = "N0CALL".to_string();
    assert_eq!(h[0].frame, Frame::Beacon { from, grid });
    assert!(
        (h[0].start - 7_777.0 / 12_000.0).abs() < 0.01,
        "{}",
        h[0].start
    );
    assert!((h[0].offset - 17.0).abs() < 7.0, "{}", h[0].offset);
    assert!((h[0].snr - 0.0).abs() < 2.0, "{}", h[0].snr);
}

#[test]
fn call_after_cq() {
    let l = level(500, CALL);
    let h = hear(&l, &synth::packed("W9XYZ", 1 << 4 | 5), -40.0, -5.0, 2);
    let from = "W9XYZ-5".to_string();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].frame, Frame::Cq { from, grid: None });
}

#[test]
fn link_header() {
    for (bandwidth, n) in [(2300, 90), (2750, 90)] {
        let mut body = synth::packed("K1ABC", 17);
        body.extend([0, 0x81, 0x14]);
        body.resize(n - 2, 0);
        body.extend([4, 0x82]);
        let h = hear(&level(bandwidth, 4), &body, 5.0, 3.0, 3);
        let from = "K1ABC-R".to_string();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].frame, Frame::Open { from });
    }
}

/// At 500 Hz it comes at one of the first levels; it just fills the first.
#[test]
fn link_header_500() {
    for (n, control) in [(1, 0x4b), (2, 0x42)] {
        let l = level(500, n);
        let mut body = synth::packed("K1ABC", 0);
        body.extend([0, 0x83]);
        if n == 2 {
            body.push(0x14);
        }
        body.resize(l.bytes() - 4, 0);
        body.extend([3, control]);
        let h = hear(&l, &body, 5.0, 0.0, 6);
        let from = "K1ABC".to_string();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].frame, Frame::Open { from });
    }
}

#[test]
fn traffic_names_nobody() {
    let l = level(500, 2);
    let mut body = b"\x01see you at eight, 73 ".to_vec();
    body.resize(22, b' ');
    body.push(1);
    let h = hear(&l, &body, 0.0, 5.0, 4);
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].frame, Frame::Data);
}

#[test]
fn noise_is_silent() {
    let mut x = vec![0.0; 12_000 * 60];
    synth::add_noise(&mut x, 0.1, 5);
    assert!(Decoder::default().push(&x).is_empty());
}

/// `cargo test --release -p web888-vara --test frames -- --ignored --nocapture`
#[test]
#[ignore]
fn sensitivity() {
    let mut open = synth::packed("K1ABC", 0);
    open.extend([0, 0x81, 0x14]);
    open.resize(88, 0);
    open.extend([4, 0x82]);
    let one = synth::chat(2, "N0CALL", "FN42aa", 23);
    for (name, l, body) in [
        ("500 level 2, beacon", level(500, 2), one),
        (
            "500, call after CQ",
            level(500, CALL),
            synth::packed("W9XYZ", 16),
        ),
        ("2300 level 4, link", level(2300, 4), open),
    ] {
        print!("{name}:");
        for snr in (-18..=0).step_by(2) {
            let n = (0..40)
                .filter(|&i| {
                    let off = (i * 13 % 100) as f64 - 50.0;
                    let h = hear(&l, &body, off, snr as f32, 100 + i);
                    h.iter().any(|h| h.frame.from().is_some())
                })
                .count();
            print!(" {snr}:{n}/40");
        }
        println!();
    }
    let began = std::time::Instant::now();
    let mut d = Decoder::default();
    let mut n = 0;
    for i in 0..120 {
        let mut x = vec![0.0; 12_000 * 60];
        synth::add_noise(&mut x, 0.1, 1000 + i);
        n += d.push(&x).len();
    }
    println!(
        "noise, 2 h: {n} frames, {:.0} s",
        began.elapsed().as_secs_f64()
    );
}
