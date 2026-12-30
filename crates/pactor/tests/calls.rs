// SPDX-License-Identifier: GPL-3.0-or-later
//! Made calls through the receiver.

use web888_pactor::synth::{self, Bits};
use web888_pactor::text::Robust;
use web888_pactor::{Decoder, Heard, Kind, RATE};

/// `parts`: what is sent, one after the other a cycle apart from 2 s on, each
/// upside down against the one before.
fn hear(parts: &[Bits], cycle: f64, centre: f64, snr: f64, seed: u64) -> Vec<Heard> {
    let mut x = vec![0.0; ((4.0 + cycle * parts.len() as f64) * RATE) as usize];
    for (i, b) in parts.iter().enumerate() {
        synth::add(&mut x, 2.0 + i as f64 * cycle, b, centre, i % 2 == 1, 0.1);
    }
    synth::add_noise(&mut x, 0.1, snr, seed);
    let mut d = Decoder::hf();
    let mut out: Vec<Heard> = x.chunks(1000).flat_map(|c| d.push(c)).collect();
    out.extend(d.finish());
    out
}

fn times(b: Bits, n: usize) -> Vec<Bits> {
    vec![b; n]
}

#[test]
fn a_call_and_its_caller() {
    for (i, centre) in [500.0, 1212.0, 1700.0, 2488.0].into_iter().enumerate() {
        for fast in [false, true] {
            let mut p = times(synth::call("N0CALL", false), 3);
            p.push(synth::packet("1k1abc\r", 1, fast));
            let h = hear(&p, 1.25, centre, 6.0, i as u64);
            assert_eq!(h.len(), 2, "{h:?}");
            assert_eq!(
                (h[0].kind, h[0].to.as_deref(), &h[0].from),
                (Kind::Call, Some("N0CALL"), &None)
            );
            assert_eq!(
                (h[1].to.as_deref(), h[1].from.as_deref()),
                (Some("N0CALL"), Some("K1ABC"))
            );
            assert_eq!((h[0].start, h[0].freq), (h[1].start, h[1].freq));
            assert!((h[0].start - 2.0).abs() < 0.01, "{}", h[0].start);
            assert!((h[1].end - 6.71).abs() < 0.01, "{}", h[1].end);
            assert!((h[0].freq - centre).abs() <= 25.0, "{} {centre}", h[0].freq);
            assert!((h[0].snr - 6.0).abs() < 4.0, "{}", h[0].snr);
        }
    }
}

/// Weak ones are read from their repeats.
#[test]
fn repeats_add_up() {
    let (mut calls, mut callers) = (0, 0);
    for seed in 0..10 {
        let mut p = times(synth::call("N0CALL", false), 12);
        p.extend(times(synth::packet("1k1abc\r", 1, false), 8));
        let h = hear(&p, 1.25, 1500.0, -3.0, seed);
        assert!(h.iter().all(|h| h.to.as_deref() == Some("N0CALL")), "{h:?}");
        assert!(
            h.iter()
                .all(|h| h.from.as_deref().is_none_or(|f| f == "K1ABC")),
            "{h:?}"
        );
        calls += h.iter().any(|h| h.to.is_some()) as usize;
        callers += h.iter().any(|h| h.from.is_some()) as usize;
    }
    assert!(calls >= 9 && callers >= 8, "{calls} {callers}");
}

#[test]
fn on_the_long_path() {
    let mut p = times(synth::call("N0CALL", true), 2);
    p.push(synth::packet("3W9XYZ-2\r", 1, true));
    let h = hear(&p, 1.4, 1500.0, 10.0, 3);
    assert_eq!(h.last().unwrap().from.as_deref(), Some("W9XYZ-2"), "{h:?}");
}

#[test]
fn robust_calls_and_free_stations() {
    let h = hear(
        &times(synth::robust(Robust::Call, "N0CALL"), 4),
        1.25,
        1500.0,
        0.0,
        1,
    );
    assert_eq!(
        (h.len(), h[0].kind, h[0].to.as_deref()),
        (1, Kind::Robust, Some("N0CALL"))
    );
    let h = hear(
        &times(synth::robust(Robust::Free, "K1ABC-1"), 4),
        1.25,
        1500.0,
        0.0,
        2,
    );
    assert_eq!(
        (h.len(), h[0].kind, h[0].from.as_deref()),
        (1, Kind::Free, Some("K1ABC-1"))
    );
}

/// Only the first packet of a link is an address, and only right after a call.
#[test]
fn nothing_else_of_a_link() {
    let mut p = times(synth::call("N0CALL", false), 2);
    p.push(synth::packet("1k1abc\r", 2, false));
    p.push(synth::packet("hello\r", 1, false));
    let h = hear(&p, 1.25, 1500.0, 20.0, 5);
    assert!(h.iter().all(|h| h.from.is_none()), "{h:?}");
    assert!(
        hear(
            &[synth::packet("1k1abc\r", 1, false)],
            1.25,
            1500.0,
            20.0,
            6
        )
        .is_empty()
    );
}

/// A call nobody answers has no caller, whatever the noise after it.
#[test]
fn no_caller_from_noise() {
    let mut x = vec![0.0; 420 * RATE as usize];
    for i in 0..10 {
        for j in 0..3 {
            let at = 2.0 + 40.0 * i as f64 + 1.25 * j as f64;
            synth::add(
                &mut x,
                at,
                &synth::call("N0CALL", false),
                1500.0,
                j % 2 == 1,
                0.1,
            );
        }
    }
    synth::add_noise(&mut x, 0.1, 3.0, 21);
    let h = Decoder::hf().push(&x);
    assert_eq!(h.len(), 10);
    assert!(h.iter().all(|h| h.from.is_none()), "{h:?}");
}

#[test]
fn another_station_is_another_call() {
    let mut p = times(synth::call("N0CALL", false), 3);
    p.extend(times(synth::call("W9XYZ", false), 3));
    let h = hear(&p, 1.25, 1500.0, 15.0, 8);
    let to: Vec<_> = h.iter().map(|h| h.to.as_deref().unwrap()).collect();
    assert_eq!(to, ["N0CALL", "W9XYZ"]);
}

/// Regular signals aren't calls: reversals, and an address on no beat.
#[test]
fn nor_do_regular_signals() {
    let mut x = vec![0.0; 60 * RATE as usize];
    let mut t = 1.0;
    for i in 0..45 {
        let word = [[0x57; 12], [0x36; 12], [0x55; 12]][i % 3];
        let bits: Bits = (0..96)
            .map(|k| (word[k / 8] >> (k % 8) & 1 != 0, 100))
            .collect();
        synth::add(&mut x, t, &bits, 1000.0, false, 0.1);
        synth::add(
            &mut x,
            t,
            &synth::call("AB1CDEFG", false),
            2000.0,
            false,
            0.1,
        );
        t += 1.1;
    }
    synth::add_noise(&mut x, 0.1, 20.0, 12);
    let h = Decoder::hf().push(&x);
    assert!(h.is_empty(), "{h:?}");
}

#[test]
fn noise_calls_nobody() {
    let mut x = vec![0.0; 120 * RATE as usize];
    synth::add_noise(&mut x, 0.1, 0.0, 11);
    assert!(Decoder::hf().push(&x).is_empty());
}

/// How many of 40 calls (as many as go out in half a minute) and of their
/// callers (answered after that, acknowledged at once or after 8) are read:
/// `cargo test --release -p web888-pactor sensitivity -- --ignored --nocapture`
#[test]
#[ignore]
fn sensitivity() {
    for snr in [-9.0, -7.5, -6.0, -4.5, -3.0, -1.5, 0.0, 1.5, 3.0, 4.5] {
        let count = |calls: usize, packets: usize| {
            let (mut a, mut b) = (0, 0);
            for seed in 0..40 {
                let mut p = times(synth::call("N0CALL", false), calls);
                p.extend(times(synth::packet("1k1abc\r", 1, false), packets));
                let h = hear(&p, 1.25, 1510.0, snr, seed);
                a += h.iter().any(|h| h.to.as_deref() == Some("N0CALL")) as usize;
                b += h.iter().any(|h| h.from.as_deref() == Some("K1ABC")) as usize;
            }
            (a, b)
        };
        println!(
            "{snr:5.1} dB: {:?} {:?} {:?}",
            count(1, 1),
            count(24, 1),
            count(24, 8)
        );
    }
}
