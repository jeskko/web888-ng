// SPDX-License-Identifier: GPL-3.0-or-later
//! The ionosphere's F2 layer as it is now, from NOAA SWPC's GloTEC (a
//! model fed with GNSS measurements, worldwide every ten minutes), and the
//! highest frequency it reflects along a path: what a forecast for the
//! month's median day can't tell, and what the K index doesn't either (the
//! layer stays thin for days after a storm).
//!
//! Only places that were measured count: elsewhere the model shows its
//! climatology, which says nothing about today.

use crate::space::{Way, utc};
use serde::{Deserialize, Serialize};

/// The model's grid: cells' middles, by latitude, then longitude.
const LAT0: f64 = -88.75;
const DLAT: f64 = 2.5;
const NLAT: usize = 72;
const LON0: f64 = -177.5;
const DLON: f64 = 5.0;
const NLON: usize = 72;

/// Cells averaged around a place (it and its neighbours; one cell alone
/// is noisy at night), and of them measured, at least.
const NEAR: isize = 1;
const MEASURED: usize = 4;
/// Some files have a patch of absurd cells (over Scandinavia on winter
/// nights most), and the cells beside it are dragged along: a place with
/// one this near isn't used.
const CLEAR: isize = 2;

/// The longest hop by the F2 layer (km). As in VOACAP's MUF, a longer
/// path's figure is that of such hops at its two ends, reflected half of
/// this from them: what is between isn't asked, so that the figure
/// compares with the forecast's.
const HOP_KM: f64 = 4000.0;
/// The rays turn as from a mirror this much above the layer's peak: with
/// it the MUF for 3000 km is that of the ionosondes (the median of 20
/// within 1 %, 2026-12-27), and M(3000) = 1490 / (hmF2 + 176).
const MIRROR: f64 = 1.09;
const EARTH_KM: f64 = 6371.0;

/// A cell that was measured.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cell {
    /// Electrons per m³ at the layer's peak, and its height (km).
    nmf2: f32,
    hmf2: f32,
    /// Electrons above a place (TECU), and the median of 30 days.
    tec: f32,
    usual: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Iono {
    pub time: String,
    cells: Vec<Option<Cell>>,
    /// The absurd ones.
    bad: Vec<bool>,
}

/// The highest frequency the F2 layer carries on a path now.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct PathMuf {
    pub mhz: f64,
    /// All of it was measured; else the end that wasn't may allow less.
    pub whole: bool,
    /// The electrons where the path is weakest, % of their usual number.
    pub usual_pct: f64,
}

/// A cell's values in the file.
#[derive(Deserialize)]
#[allow(non_snake_case)]
struct Values {
    tec: Option<f32>,
    anomaly: Option<f32>,
    hmF2: Option<f32>,
    NmF2: Option<f32>,
    quality_flag: Option<f32>,
}

impl Values {
    /// The layer's peak can't be so (-999: no value).
    fn absurd(&self) -> bool {
        let is = |v: Option<f32>, lo: f32, hi: f32| v.is_some_and(|v| (lo..=hi).contains(&v));
        !is(self.hmF2, 150.0, 600.0) || !is(self.NmF2, 1e10, 1e13)
    }

    /// The cell, if it was measured (quality 0: nothing was).
    fn cell(&self) -> Option<Cell> {
        let (tec, anomaly) = (self.tec?, self.anomaly?);
        let c = Cell {
            nmf2: self.NmF2?,
            hmf2: self.hmF2?,
            tec,
            usual: tec - anomaly,
        };
        (!self.absurd()
            && self.quality_flag? >= 1.0
            && anomaly > -900.0
            && c.tec > 0.0
            && c.usual > 0.0)
            .then_some(c)
    }
}

/// A `glotec_icao_*.geojson`.
pub fn parse_glotec(body: &[u8]) -> Result<Iono, String> {
    #[derive(Deserialize)]
    struct File {
        time_tag: String,
        features: Vec<Feature>,
    }
    #[derive(Deserialize)]
    struct Feature {
        geometry: Point,
        properties: Values,
    }
    #[derive(Deserialize)]
    struct Point {
        coordinates: (f64, f64),
    }
    let f: File = serde_json::from_slice(body).map_err(|e| format!("ionosphere: {e}"))?;
    let mut cells = vec![None; NLAT * NLON];
    let mut bad = vec![false; NLAT * NLON];
    for x in &f.features {
        let (lon, lat) = x.geometry.coordinates;
        let (r, c) = ((lat - LAT0) / DLAT, (lon - LON0) / DLON);
        let on = |v: f64, n: usize| (v - v.round()).abs() < 1e-3 && (0.0..n as f64).contains(&v);
        if !on(r, NLAT) || !on(c, NLON) {
            return Err("ionosphere: another grid".into());
        }
        let i = r.round() as usize * NLON + c.round() as usize;
        (cells[i], bad[i]) = (x.properties.cell(), x.properties.absurd());
    }
    if f.features.len() < NLAT * NLON / 2 {
        return Err("ionosphere: not the whole Earth".into());
    }
    Ok(Iono {
        time: utc(&f.time_tag).ok_or("ionosphere: no time")?,
        cells,
        bad,
    })
}

/// What the layer is like around a place.
struct Layer {
    /// The critical frequency (MHz).
    fof2: f64,
    hmf2: f64,
    /// Electrons, of their usual number.
    usual: f64,
}

impl Iono {
    /// The cells at most `n` from a place, as indices.
    fn near((lat, lon): (f64, f64), n: isize) -> impl Iterator<Item = usize> {
        let r = ((lat - LAT0) / DLAT).round() as isize;
        let c = ((lon - LON0) / DLON).round() as isize;
        (-n..=n)
            .filter_map(move |i| usize::try_from(r + i).ok().filter(|r| *r < NLAT))
            .flat_map(move |r| {
                (-n..=n).map(move |j| r * NLON + (c + j).rem_euclid(NLON as isize) as usize)
            })
    }

    /// Around a place; none where too little was measured, or near an
    /// absurd cell.
    fn around(&self, at: (f64, f64)) -> Option<Layer> {
        if Self::near(at, CLEAR).any(|i| self.bad[i]) {
            return None;
        }
        let near: Vec<Cell> = Self::near(at, NEAR).filter_map(|i| self.cells[i]).collect();
        let mean = |f: fn(&Cell) -> f32| {
            near.iter().map(|c| f64::from(f(c))).sum::<f64>() / near.len() as f64
        };
        (near.len() >= MEASURED).then(|| Layer {
            fof2: 8.98e-6 * mean(|c| c.nmf2).sqrt(),
            hmf2: mean(|c| c.hmf2),
            usual: mean(|c| c.tec) / mean(|c| c.usual),
        })
    }

    /// The highest frequency on the way between two places: of a long
    /// path's ends the weaker decides. None when neither was measured.
    pub fn path(&self, a: (f64, f64), b: (f64, f64)) -> Option<PathMuf> {
        let way = Way::new(a, b);
        let km = way.angle() * EARTH_KM;
        let turns = if km <= HOP_KM {
            vec![0.5]
        } else {
            let t = HOP_KM / 2.0 / km;
            vec![t, 1.0 - t]
        };
        let known: Vec<Layer> = turns
            .iter()
            .filter_map(|t| self.around(way.at(*t)))
            .collect();
        known
            .iter()
            .map(|l| PathMuf {
                mhz: l.fof2 * factor(km.min(HOP_KM), l.hmf2),
                whole: known.len() == turns.len(),
                usual_pct: l.usual * 100.0,
            })
            .min_by(|x, y| x.mhz.total_cmp(&y.mhz))
    }
}

/// A hop's highest frequency over the critical one: the slanting ray's
/// (secant law), by the hop's length and the layer's height (km).
fn factor(km: f64, hmf2: f64) -> f64 {
    let half = km / 2.0 / EARTH_KM;
    let up = 1.0 + MIRROR * hmf2 / EARTH_KM - half.cos();
    1.0 / half.sin().atan2(up).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file: per place electrons, height, TEC, anomaly and quality.
    fn file(f: impl Fn(f64, f64) -> (f64, f64, f64, f64, u8)) -> String {
        let mut o = Vec::new();
        for r in 0..NLAT {
            for c in 0..NLON {
                let (lat, lon) = (LAT0 + DLAT * r as f64, LON0 + DLON * c as f64);
                let (n, h, t, a, q) = f(lat, lon);
                o.push(format!(
                    r#"{{"type":"Feature","geometry":{{"type":"Point","coordinates":[{lon},{lat}]}},"properties":{{"tec":{t},"anomaly":{a},"hmF2":{h},"NmF2":{n:e},"quality_flag":{q}}}}}"#
                ));
            }
        }
        format!(
            r#"{{"type":"FeatureCollection","features":[{}],"time_tag":"2026-12-27T01:25:00Z"}}"#,
            o.join(",")
        )
    }
    fn iono(f: impl Fn(f64, f64) -> (f64, f64, f64, f64, u8)) -> Iono {
        parse_glotec(file(f).as_bytes()).unwrap()
    }
    // foF2 3 MHz
    const N: f64 = 1.116e11;

    #[test]
    fn the_factor_is_the_ionosondes() {
        for h in [230.0, 300.0, 400.0] {
            let m = 1490.0 / (h + 176.0);
            assert!((factor(3000.0, h) / m - 1.0).abs() < 0.02, "{h}");
        }
        // straight up: the critical frequency
        assert!((factor(0.0, 300.0) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_path_through_an_even_layer() {
        let g = iono(|_, _| (N, 300.0, 8.0, -2.0, 5));
        assert_eq!(g.time, "2026-12-27T01:25:00Z");
        let near = g.path((50.0, 10.0), (50.0, 10.1)).unwrap();
        assert!((near.mhz - 3.0).abs() < 0.02 && near.whole, "{near:?}");
        // about 3000 km: one hop
        let p = g.path((40.0, 0.0), (67.0, 0.0)).unwrap();
        assert!((p.mhz - 9.4).abs() < 0.2, "{p:?}");
        assert_eq!(p.usual_pct.round(), 80.0);
        // across the date line and over the pole
        assert!(g.path((60.0, 170.0), (60.0, -170.0)).unwrap().whole);
        assert!(g.path((80.0, 0.0), (80.0, 180.0)).unwrap().whole);
    }

    #[test]
    fn the_weaker_end_decides() {
        // the north is thin
        let g = iono(|lat, _| (if lat > 50.0 { N / 4.0 } else { N }, 300.0, 8.0, 0.0, 5));
        let p = g.path((0.0, 20.0), (75.0, 20.0)).unwrap();
        let south = g.path((-37.0, 20.0), (38.0, 20.0)).unwrap();
        assert!(p.mhz < 0.6 * south.mhz, "{p:?} {south:?}");
    }

    #[test]
    fn only_what_was_measured_counts() {
        let g = iono(|lat, _| (N, 300.0, 8.0, 0.0, u8::from(lat > 30.0)));
        // the north end only: a limit
        let p = g.path((-30.0, 20.0), (60.0, 20.0)).unwrap();
        assert!(!p.whole);
        assert_eq!(g.path((-60.0, 20.0), (-20.0, 20.0)), None);
        // no values
        let g = iono(|_, _| (-999.0, -999.0, -999.0, -999.0, 5));
        assert_eq!(g.path((50.0, 10.0), (60.0, 20.0)), None);
    }

    #[test]
    fn no_figure_beside_an_absurd_cell() {
        // a hole at 61 N 18 E, too low to be so
        let hole = |lat: f64, lon: f64| (lat - 61.25).abs() < 1.0 && (lon - 17.5).abs() < 1.0;
        let g = iono(|lat, lon| {
            let h = if hole(lat, lon) { -832.0 } else { 300.0 };
            (N, h, 8.0, 0.0, 5)
        });
        assert_eq!(g.path((56.0, 18.0), (57.0, 18.0)), None);
        assert!(g.path((50.0, 18.0), (51.0, 18.0)).is_some());
    }

    #[test]
    fn bad_files() {
        for bad in [
            "",
            "{}",
            r#"{"time_tag":"2026-12-27T01:25:00Z","features":[]}"#,
        ] {
            assert!(parse_glotec(bad.as_bytes()).is_err(), "{bad}");
        }
        let body = file(|_, _| (N, 300.0, 8.0, 0.0, 5));
        assert!(parse_glotec(body.replace("[-177.5,", "[-176,").as_bytes()).is_err());
        assert!(parse_glotec(body.replace("2026-12-27T", "today ").as_bytes()).is_err());
    }
}
