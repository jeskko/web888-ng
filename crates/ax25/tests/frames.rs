// SPDX-License-Identifier: GPL-3.0-or-later
//! Made frames through the receiver.

use web888_ax25::{Decoder, Heard, Kind, Modem, synth};

fn hear(m: Modem, d: &mut Decoder, frame: &[u8], centre: f64, snr: f64, seed: u64) -> Vec<Heard> {
    let mut x = vec![0.0; 24_000];
    x.extend(synth::audio(m, frame, centre, 0.1));
    x.resize(x.len() + 6_000, 0.0);
    synth::add_noise(&mut x, 0.1, snr, seed);
    let mut out: Vec<Heard> = x.chunks(1000).flat_map(|c| d.push(c)).collect();
    out.extend(d.finish());
    out
}

fn report() -> Vec<u8> {
    let info = b"\xf0!4221.00N/07159.00W-somewhere";
    synth::frame("N0CALL-7", "APRS", &[("WIDE1-1", false)], 3, info)
}

#[test]
fn a_position_anywhere_in_the_passband() {
    for (i, centre) in [500.0, 1210.0, 1700.0, 2488.0].into_iter().enumerate() {
        let h = hear(
            Modem::Hf,
            &mut Decoder::hf(),
            &report(),
            centre,
            8.0,
            i as u64,
        );
        assert_eq!(h.len(), 1, "{centre}: {h:?}");
        let h = &h[0];
        assert_eq!(h.frame.from, "N0CALL-7");
        assert_eq!(h.frame.kind, Kind::Beacon);
        let (lat, lon) = h.frame.position.unwrap();
        assert!((lat - 42.35).abs() < 1e-6 && (lon + 71.9833).abs() < 1e-3);
        assert!((h.freq - centre).abs() <= 25.0, "{} {centre}", h.freq);
        assert!((h.snr - 8.0).abs() < 4.0, "{}", h.snr);
        assert!((h.start - 2.5).abs() < 0.1, "{}", h.start);
    }
}

/// A strong one is read far from its place too: it is listed once, where it is.
#[test]
fn a_strong_one_is_where_it_is() {
    for seed in 0..6 {
        let c = 1000.0 + 210.0 * seed as f64;
        let h = hear(Modem::Hf, &mut Decoder::hf(), &report(), c, 40.0, seed);
        assert_eq!(h.len(), 1);
        assert!((h[0].freq - c).abs() <= 25.0, "{} {c}", h[0].freq);
    }
}

#[test]
fn a_call_and_what_follows() {
    let mut d = Decoder::hf();
    let call = synth::frame("K1ABC", "W9XYZ-3", &[], 0x3f, b"");
    let h = hear(Modem::Hf, &mut d, &call, 1700.0, 10.0, 7);
    assert_eq!((h.len(), h[0].frame.kind), (1, Kind::Connect));
    let text = synth::frame("K1ABC", "W9XYZ-3", &[], 0, b"\xf0see you at eight");
    let h = hear(Modem::Hf, &mut d, &text, 1700.0, 10.0, 8);
    assert_eq!((h.len(), h[0].frame.kind), (1, Kind::Traffic));
}

#[test]
fn vhf() {
    let mut d = Decoder::new(Modem::Bell202, 1700.0, 1700.0);
    let h = hear(Modem::Bell202, &mut d, &report(), 1700.0, 20.0, 3);
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].frame.from, "N0CALL-7");
}

#[test]
fn noise_is_silent() {
    let mut x = vec![0.0; 12_000 * 60];
    synth::add_noise(&mut x, 0.1, 0.0, 5);
    assert!(Decoder::hf().push(&x).is_empty());
}

/// `cargo test --release -p web888-ax25 --test frames -- --ignored --nocapture`
#[test]
#[ignore]
fn sensitivity() {
    for m in [Modem::Hf, Modem::Bell202] {
        print!("{m:?}:");
        for snr in (-4..=20).step_by(2) {
            let n = (0..40)
                .filter(|&i| {
                    let mut d = Decoder::new(m, 1600.0, 1800.0);
                    let c = 1700.0
                        + if m == Modem::Hf {
                            (i * 13 % 160) as f64 - 80.0
                        } else {
                            0.0
                        };
                    let h = hear(m, &mut d, &report(), c, snr as f64, 100 + i);
                    h.len() == 1
                })
                .count();
            print!(" {snr}:{n}/40");
        }
        println!();
    }
    let began = std::time::Instant::now();
    let (mut d, mut n) = (Decoder::hf(), 0);
    for i in 0..60 {
        let mut x = vec![0.0; 12_000 * 60];
        synth::add_noise(&mut x, 0.1, 0.0, 1000 + i);
        n += d.push(&x).len();
    }
    println!(
        "noise, 1 h: {n} frames, {:.0} s",
        began.elapsed().as_secs_f64()
    );
}
