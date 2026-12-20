// SPDX-License-Identifier: GPL-3.0-or-later
//! The TDoA engine (web888-tdoa) for the web UI: built for
//! wasm32-unknown-unknown (`scripts/build-wasm.sh`) and run in a Web
//! Worker (`ui/src/tdoa/worker.ts`). A plain C ABI; one analysis at a
//! time:
//!
//! * `td_reset()`: no receivers
//! * `td_add(lat, lon, delay)`: a receiver (its constant delay in s);
//!   returns its index
//! * `td_buffer(n)`: room for n complex samples (I, Q interleaved f32)
//! * `td_segment(rx, t0, rate, n)`: the n samples in the buffer appended
//!   to receiver `rx` as a segment whose first sample arrived at UTC `t0`
//!   (s), `rate` samples per second
//! * `td_notch(lo, hi)`: a frequency range left out (Hz from the
//!   centre): steady carriers have no timing in them but most of the
//!   power; `td_reset` clears them
//! * `td_run(fs, block, margin, band_lo, band_hi, phat, lat0, lon0, lat1,
//!   lon1, nlat, nlon)`: correlates every pair (band in Hz from the
//!   centre; lo >= hi: the whole band; the floors from the lags beyond the
//!   pairs' distances: `Params::floor_beyond`), scores the map over the box and
//!   finds the fixes. Returns the length of the JSON at `td_output()`
//!   (0: nothing to report), the map's nlat × nlon scores (row 0 at lat0)
//!   at `td_map()`:
//!   `{"t0","n","error"?,"pairs":[{"a","b","lag0","step","blocks","peak_lag","peak","floor","q","peaks":[{"lag","power","width","sig"}],"power":[..]}],"fixes":[{"lat","lon","score","extent_km"}]}`
//!   (`power`: at most `MAX_POWER` points, `step` scaled to match)

use num_complex::Complex32 as C32;
use std::cell::RefCell;
use std::fmt::Write;
use web888_tdoa::{Area, CorrParams, Params, Point, Recording, Segment, analyse};

/// The longest correlation curve sent to the page.
const MAX_POWER: usize = 600;

struct State {
    recs: Vec<Recording>,
    notches: Vec<(f64, f64)>,
    input: Vec<f32>,
    output: String,
    map: Vec<f32>,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State { recs: Vec::new(), notches: Vec::new(), input: Vec::new(), output: String::new(), map: Vec::new() }) };
}

fn num(s: &mut String, v: f64) {
    if v.is_finite() {
        let _ = write!(s, "{v}");
    } else {
        s.push_str("null");
    }
}

/// The page's analysis settings: `band` in Hz from the centre (lo >= hi:
/// the whole band), the floors from the lags beyond the pairs' distances.
/// Shared with the desktop app's native engine, so both analyse alike.
pub fn params(
    fs: f64,
    block: f64,
    margin: f64,
    band: (f64, f64),
    notches: Vec<(f64, f64)>,
    phat: bool,
) -> Params {
    Params {
        fs,
        margin,
        floor_beyond: true,
        corr: CorrParams {
            block,
            band: (band.0 < band.1).then_some(band),
            notches,
            phat,
            ..CorrParams::default()
        },
        ..Params::default()
    }
}

/// Writes one analysis as JSON (and fills `map`).
pub fn run(
    recs: &[Recording],
    p: &Params,
    area: Area,
    nlat: usize,
    nlon: usize,
    map: &mut Vec<f32>,
) -> String {
    let mut s = String::new();
    map.clear();
    let a = match analyse(recs, p) {
        Ok(a) => a,
        Err(e) => {
            s.push_str("{\"error\":\"");
            for c in e.to_string().chars() {
                match c {
                    '"' | '\\' => {
                        s.push('\\');
                        s.push(c)
                    }
                    c if (c as u32) < 0x20 => s.push(' '),
                    c => s.push(c),
                }
            }
            s.push_str("\"}");
            return s;
        }
    };
    let g = a.geometry();
    let m = g.map(area, nlat.max(2), nlon.max(2));
    let fixes = g.fixes(&m, 0.5, 0.6);
    map.extend_from_slice(&m.score);
    s.push_str("{\"t0\":");
    num(&mut s, a.t0);
    let _ = write!(s, ",\"n\":{},\"pairs\":[", a.n);
    for (i, pc) in a.pairs.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let every = pc.power.len().div_ceil(MAX_POWER).max(1);
        let _ = write!(s, "{{\"a\":{},\"b\":{},\"lag0\":", pc.a, pc.b);
        num(&mut s, pc.lag0);
        s.push_str(",\"step\":");
        num(&mut s, pc.step * every as f64);
        let _ = write!(s, ",\"blocks\":{},\"peak_lag\":", pc.blocks);
        num(&mut s, pc.peak_lag);
        s.push_str(",\"peak\":");
        num(&mut s, pc.peak as f64);
        s.push_str(",\"floor\":");
        num(&mut s, pc.floor as f64);
        s.push_str(",\"q\":");
        num(&mut s, pc.quality() as f64);
        s.push_str(",\"peaks\":[");
        for (j, k) in pc.peaks.iter().enumerate() {
            if j > 0 {
                s.push(',');
            }
            s.push_str("{\"lag\":");
            num(&mut s, k.lag);
            s.push_str(",\"power\":");
            num(&mut s, k.power as f64);
            s.push_str(",\"width\":");
            num(&mut s, k.width);
            s.push_str(",\"sig\":");
            num(&mut s, k.sig as f64);
            s.push('}');
        }
        s.push_str("],\"power\":[");
        // the maximum of each run, so a narrow peak isn't stepped over
        for (j, c) in pc.power.chunks(every).enumerate() {
            if j > 0 {
                s.push(',');
            }
            let v = c.iter().copied().fold(0.0f32, f32::max);
            let _ = write!(s, "{:.5}", v);
        }
        s.push_str("]}");
    }
    s.push_str("],\"fixes\":[");
    for (i, f) in fixes.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push_str("{\"lat\":");
        num(&mut s, f.lat);
        s.push_str(",\"lon\":");
        num(&mut s, f.lon);
        s.push_str(",\"score\":");
        num(&mut s, f.score as f64);
        s.push_str(",\"extent_km\":");
        num(&mut s, f.extent_km);
        s.push('}');
    }
    s.push_str("]}");
    s
}

#[unsafe(no_mangle)]
pub extern "C" fn td_reset() {
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        st.recs.clear();
        st.notches.clear();
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn td_notch(lo: f64, hi: f64) {
    if lo < hi {
        STATE.with(|st| st.borrow_mut().notches.push((lo, hi)));
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn td_add(lat: f64, lon: f64, delay: f64) -> u32 {
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        let k = st.recs.len();
        st.recs.push(Recording {
            name: format!("rx{k}"),
            at: Point::new(lat, lon),
            iq: Vec::new(),
            segments: Vec::new(),
            delay,
        });
        k as u32
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn td_buffer(n: u32) -> *mut f32 {
    STATE.with(|st| {
        let mut st = st.borrow_mut();
        st.input.resize(2 * n as usize, 0.0);
        st.input.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn td_segment(rx: u32, t0: f64, rate: f64, n: u32) {
    STATE.with(|st| {
        let st = &mut *st.borrow_mut();
        let n = (n as usize).min(st.input.len() / 2);
        let Some(r) = st.recs.get_mut(rx as usize) else {
            return;
        };
        if n == 0 || !rate.is_finite() || rate <= 0.0 || !t0.is_finite() {
            return;
        }
        r.segments.push(Segment {
            start: r.iq.len(),
            t0,
            rate,
        });
        let (pairs, _) = st.input[..2 * n].as_chunks::<2>();
        r.iq.extend(pairs.iter().map(|&[i, q]| C32::new(i, q)));
    })
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn td_run(
    fs: f64,
    block: f64,
    margin: f64,
    band_lo: f64,
    band_hi: f64,
    phat: u32,
    lat0: f64,
    lon0: f64,
    lat1: f64,
    lon1: f64,
    nlat: u32,
    nlon: u32,
) -> u32 {
    STATE.with(|st| {
        let st = &mut *st.borrow_mut();
        let p = params(
            fs,
            block,
            margin,
            (band_lo, band_hi),
            st.notches.clone(),
            phat != 0,
        );
        let area = Area {
            lat0,
            lon0,
            lat1,
            lon1,
        };
        let mut map = std::mem::take(&mut st.map);
        st.output = run(&st.recs, &p, area, nlat as usize, nlon as usize, &mut map);
        st.map = map;
        st.output.len() as u32
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn td_output() -> *const u8 {
    STATE.with(|st| st.borrow().output.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn td_map() -> *const f32 {
    STATE.with(|st| st.borrow().map.as_ptr())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two receivers hearing the same noise, the second 50 µs later: the
    /// JSON has the pair's peak there and a map of the right size.
    #[test]
    fn delayed_noise() {
        let fs = 60_000.0;
        let n = 3 * fs as usize;
        let mut seed = 1u64;
        let mut rnd = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 33) as f64 / (1u64 << 31) as f64 - 0.5) as f32
        };
        let x: Vec<C32> = (0..n).map(|_| C32::new(rnd(), rnd())).collect();
        let d = 3; // samples: 50 µs
        let rec = |name: &str, lat: f64, iq: Vec<C32>, t0: f64| Recording {
            name: name.into(),
            at: Point::new(lat, 25.0),
            iq,
            segments: vec![Segment {
                start: 0,
                t0,
                rate: fs,
            }],
            delay: 0.0,
        };
        let a = rec("a", 65.0, x[d..].to_vec(), 1000.0);
        let b = rec("b", 65.2, x[..n - d].to_vec(), 1000.0);
        let p = Params {
            fs,
            ..Params::default()
        };
        let area = Area {
            lat0: 60.0,
            lon0: 20.0,
            lat1: 70.0,
            lon1: 30.0,
        };
        let mut map = Vec::new();
        let s = run(&[a, b], &p, area, 20, 30, &mut map);
        assert_eq!(map.len(), 600);
        assert!(s.starts_with("{\"t0\":1000"), "{s}");
        let i = s.find("\"peak_lag\":").unwrap() + 11;
        let lag: f64 = s[i..].split(',').next().unwrap().parse().unwrap();
        assert!((lag - 50e-6).abs() < 2e-6, "lag {lag}");
    }
}
