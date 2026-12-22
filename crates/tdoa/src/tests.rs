// SPDX-License-Identifier: GPL-3.0-or-later
//! End to end on synthetic recordings: made-up positions, a band-limited
//! noise transmitter, receivers with their own clock errors, start times,
//! gaps and a constant stamp delay.

use super::*;
use crate::recording::{TAPS, kernel};
use num_complex::Complex32 as C32;

fn noise(n: usize, seed: u64) -> Vec<C32> {
    let mut s = seed;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 11) as f64 / (1u64 << 53) as f64 - 0.5
    };
    (0..n)
        .map(|_| C32::new(next() as f32, next() as f32))
        .collect()
}

/// The transmitted signal: a band-limited function of time, `x` at 12 kS/s
/// from `T0`.
struct Tx {
    x: Vec<C32>,
}
const T0: f64 = 1_800_000_000.0;
const FS: f64 = 12_000.0;

impl Tx {
    fn at(&self, t: f64) -> C32 {
        let p = (t - T0) * FS;
        let c = p.floor() as i64;
        let mut v = C32::new(0.0, 0.0);
        for m in c - TAPS as i64 + 1..=c + TAPS as i64 {
            if m >= 0 && (m as usize) < self.x.len() {
                v += self.x[m as usize] * kernel(p - m as f64, TAPS) as f32;
            }
        }
        v
    }
}

struct Rx {
    name: &'static str,
    lat: f64,
    lon: f64,
    ppm: f64,
    start: f64,
    secs: f64,
    /// Stamps late by this much (s); the recording says so.
    delay: f64,
    /// A gap (s from the start, length s).
    gap: Option<(f64, f64)>,
}

fn record(tx: &Tx, at: &Point, r: &Rx, v: f64, seed: u64) -> Recording {
    let rate = FS * (1.0 + r.ppm * 1e-6);
    let d = geo::distance(at, &Point::new(r.lat, r.lon)) / v;
    let n = (r.secs * rate) as usize;
    let e = noise(n, seed);
    let mut iq = Vec::new();
    let mut segments = Vec::new();
    // a new segment at the start and after the gap
    let mut skipped = true;
    for (i, &ei) in e.iter().enumerate() {
        let t = r.start + i as f64 / rate;
        if r.gap
            .is_some_and(|(g0, gl)| t >= r.start + g0 && t < r.start + g0 + gl)
        {
            skipped = true;
            continue;
        }
        if skipped {
            segments.push(Segment {
                start: iq.len(),
                t0: t + r.delay,
                rate,
            });
            skipped = false;
        }
        iq.push(tx.at(t - d) + ei * 0.7);
    }
    Recording {
        name: r.name.into(),
        at: Point::new(r.lat, r.lon),
        iq,
        segments,
        delay: r.delay,
    }
}

#[test]
fn locates_a_synthetic_transmitter() {
    let v = geo::C * 0.9997;
    let tx_at = Point::new(52.3, 14.6);
    let tx = Tx {
        x: crate::corr::tests::bandlimited(12_000 * 40, 1, 0.75),
    };
    let rxs = [
        Rx {
            name: "w",
            lat: 50.1,
            lon: 8.2,
            ppm: 0.0,
            start: T0 + 5.0,
            secs: 20.0,
            delay: 0.0,
            gap: None,
        },
        Rx {
            name: "n",
            lat: 54.2,
            lon: 10.1,
            ppm: -0.4,
            start: T0 + 4.37,
            secs: 21.0,
            delay: 0.0,
            gap: Some((7.2, 0.9)),
        },
        Rx {
            name: "e",
            lat: 51.0,
            lon: 19.3,
            ppm: 0.25,
            start: T0 + 5.8,
            secs: 19.0,
            delay: 2.09e-3,
            gap: None,
        },
        Rx {
            name: "ne",
            lat: 55.6,
            lon: 17.9,
            ppm: 1.1,
            start: T0 + 5.1,
            secs: 18.5,
            delay: 0.0,
            gap: None,
        },
    ];
    let recs: Vec<Recording> = rxs
        .iter()
        .enumerate()
        .map(|(k, r)| record(&tx, &tx_at, r, v, 100 + k as u64))
        .collect();
    assert_eq!(recs[1].segments.len(), 2);
    let p = Params {
        v_factor: 0.9997,
        ..Default::default()
    };
    let an = analyse(&recs, &p).unwrap();
    assert_eq!(an.pairs.len(), 6);
    for pc in &an.pairs {
        let (ra, rb) = (&recs[pc.a].at, &recs[pc.b].at);
        let want = (geo::distance(rb, &tx_at) - geo::distance(ra, &tx_at)) / v;
        assert!(
            (pc.peak_lag - want).abs() < 1e-6,
            "{}-{}: {:.2} µs, want {:.2}",
            recs[pc.a].name,
            recs[pc.b].name,
            pc.peak_lag * 1e6,
            want * 1e6
        );
        assert!(
            pc.quality() > 0.8,
            "{}-{} quality {}",
            pc.a,
            pc.b,
            pc.quality()
        );
    }
    let g = an.geometry();
    let area = an.area_around(300.0);
    let m = g.map(area, 120, 160);
    let fixes = g.fixes(&m, 0.5, 0.5);
    let f = fixes.first().expect("a fix");
    let km = geo::distance(&Point::new(f.lat, f.lon), &tx_at) / 1e3;
    assert!(km < 1.0, "fix {:.3} {:.3}, {km:.2} km off", f.lat, f.lon);
    assert!(f.score > 0.9, "score {}", f.score);
    // four receivers around it: a tight region, and no other region
    assert!(f.extent_km < 30.0, "extent {} km", f.extent_km);
    assert_eq!(fixes.len(), 1, "{fixes:?}");
}

#[test]
fn errors() {
    let r = Recording {
        name: "a".into(),
        at: Point::new(0.0, 0.0),
        iq: vec![C32::new(0.0, 0.0); 100],
        segments: vec![Segment {
            start: 0,
            t0: 0.0,
            rate: FS,
        }],
        delay: 0.0,
    };
    assert_eq!(
        analyse(std::slice::from_ref(&r), &Params::default()).unwrap_err(),
        Error::TooFewReceivers
    );
    let mut late = r.clone();
    late.segments[0].t0 = 5_000.0;
    assert!(matches!(
        analyse(&[r.clone(), late], &Params::default()),
        Err(Error::TooLong(_))
    ));
    let mut apart = r.clone();
    apart.segments[0].t0 = 10.0;
    assert_eq!(
        analyse(&[r, apart], &Params::default()).unwrap_err(),
        Error::NoOverlap
    );
}

/// Receivers on both sides of 180° (Auckland, Honolulu, and Tokyo): the
/// box goes across the Pacific, not round the other way.
#[test]
fn the_box_across_the_date_line() {
    assert_eq!(crate::lon_span(vec![174.8, -157.9, 139.7]), (139.7, 202.1));
    assert_eq!(crate::lon_span(vec![20.0, -10.0]), (-10.0, 20.0));
    assert_eq!(crate::lon_span(vec![5.0]), (5.0, 5.0));
}
