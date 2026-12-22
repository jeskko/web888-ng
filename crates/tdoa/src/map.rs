// SPDX-License-Identifier: GPL-3.0-or-later
//! Where the transmitter can be: a score for every point of a latitude /
//! longitude grid, and the best points refined.
//!
//! A point's score is the weighted mean, over the receiver pairs, of each
//! pair's peaks ([`PairCorr::norm`]: a bump per detected peak, height its
//! significance) at the lag that point's geometry predicts. On one pair's
//! hyperbola a point gets that pair's share; where all pairs' hyperbolas
//! meet, close to 1. Several transmitters on one frequency (a chain's
//! stations) each make their own meeting point. Pairs weigh by how far
//! their highest peak stands out of their floor.

use crate::corr::PairCorr;
use crate::geo::{Point, distance};

/// A latitude / longitude box (degrees), south-west to north-east.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub lat0: f64,
    pub lon0: f64,
    pub lat1: f64,
    pub lon1: f64,
}

/// The score on a grid of `nlat` rows (south first) and `nlon` columns
/// (west first) spanning `area` corner to corner.
#[derive(Clone, Debug)]
pub struct Map {
    pub area: Area,
    pub nlat: usize,
    pub nlon: usize,
    pub score: Vec<f32>,
}

impl Map {
    pub fn lat(&self, row: usize) -> f64 {
        let a = self.area;
        a.lat0 + (a.lat1 - a.lat0) * row as f64 / (self.nlat - 1).max(1) as f64
    }
    pub fn lon(&self, col: usize) -> f64 {
        let a = self.area;
        a.lon0 + (a.lon1 - a.lon0) * col as f64 / (self.nlon - 1).max(1) as f64
    }
}

/// A candidate transmitter position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    pub score: f32,
    /// How far (km) the region scoring at least 90 % of `score` reaches
    /// from the fix: the uncertainty along the direction the geometry
    /// can't resolve (a station far beyond a short baseline gives a long
    /// ridge).
    pub extent_km: f64,
}

/// What the map needs of the analysis.
pub struct Geometry<'a> {
    pub receivers: &'a [Point],
    pub pairs: &'a [PairCorr],
    /// Propagation speed (m/s).
    pub v: f64,
}

impl Geometry<'_> {
    fn weights(&self) -> Vec<f32> {
        self.pairs.iter().map(|p| p.quality()).collect()
    }

    /// The score at one point.
    pub fn score(&self, at: &Point) -> f32 {
        let d: Vec<f64> = self.receivers.iter().map(|r| distance(r, at)).collect();
        let w = self.weights();
        let mut sum = 0.0f32;
        let mut wsum = 0.0f32;
        for (p, &wp) in self.pairs.iter().zip(&w) {
            if p.peak <= 0.0 {
                continue;
            }
            let tau = (d[p.b] - d[p.a]) / self.v;
            sum += wp * p.norm_at(tau);
            wsum += wp;
        }
        if wsum > 0.0 { sum / wsum } else { 0.0 }
    }

    /// The score over a grid.
    pub fn map(&self, area: Area, nlat: usize, nlon: usize) -> Map {
        let mut m = Map {
            area,
            nlat,
            nlon,
            score: vec![0.0; nlat * nlon],
        };
        let w = self.weights();
        let wsum: f32 = self
            .pairs
            .iter()
            .zip(&w)
            .filter(|(p, _)| p.peak > 0.0)
            .map(|(_, &x)| x)
            .sum();
        if wsum <= 0.0 {
            return m;
        }
        let mut d = vec![0.0f64; self.receivers.len()];
        for row in 0..nlat {
            let lat = m.lat(row);
            for col in 0..nlon {
                let at = Point::new(lat, m.lon(col));
                for (k, r) in self.receivers.iter().enumerate() {
                    d[k] = distance(r, &at);
                }
                let mut s = 0.0f32;
                for (p, &wp) in self.pairs.iter().zip(&w) {
                    if p.peak > 0.0 {
                        s += wp * p.norm_at((d[p.b] - d[p.a]) / self.v);
                    }
                }
                m.score[row * nlon + col] = s / wsum;
            }
        }
        m
    }

    /// The map's regions scoring at least `min` and within `rel` of the
    /// best, best first: each region's highest point refined on finer
    /// local grids, and how far the region reaches. A region is the cells
    /// connected to its maximum that score at least 90 % of it, so a ridge
    /// of near-equal maxima is one fix with a large extent. Maxima closer
    /// to a better fix than twice what the timing resolves (the speed
    /// times the pairs' median peak width) are the same fix.
    pub fn fixes(&self, m: &Map, min: f32, rel: f32) -> Vec<Fix> {
        let best = m.score.iter().copied().fold(0.0f32, f32::max);
        let thr = min.max(best * rel);
        let (nr, nc) = (m.nlat, m.nlon);
        // local maxima (3x3), best first
        let mut cand = Vec::new();
        for row in 0..nr {
            for col in 0..nc {
                let v = m.score[row * nc + col];
                if v < thr {
                    continue;
                }
                let mut top = true;
                for rr in row.saturating_sub(1)..=(row + 1).min(nr - 1) {
                    for cc in col.saturating_sub(1)..=(col + 1).min(nc - 1) {
                        let u = m.score[rr * nc + cc];
                        if u > v || (u == v && (rr, cc) < (row, col)) {
                            top = false;
                        }
                    }
                }
                if top {
                    cand.push((row, col, v));
                }
            }
        }
        cand.sort_by(|x, y| y.2.total_cmp(&x.2));
        let dlat = (m.area.lat1 - m.area.lat0) / (nr - 1).max(1) as f64;
        let dlon = (m.area.lon1 - m.area.lon0) / (nc - 1).max(1) as f64;
        let mut widths: Vec<f64> = self
            .pairs
            .iter()
            .flat_map(|p| p.peaks.iter().map(|k| k.width))
            .collect();
        widths.sort_by(|x, y| x.total_cmp(y));
        let res_m = 2.0 * widths.get(widths.len() / 2).copied().unwrap_or(0.0) * self.v;
        let mut taken = vec![false; nr * nc];
        let mut out: Vec<Fix> = Vec::new();
        for (row, col, v) in cand {
            if taken[row * nc + col] || out.len() >= 16 {
                continue;
            }
            // the region: flood fill at 90 % of this maximum
            let lim = 0.9 * v;
            let mut region = vec![(row, col)];
            let mut stack = vec![(row, col)];
            taken[row * nc + col] = true;
            while let Some((r, c)) = stack.pop() {
                for (dr, dc) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)] {
                    let (rr, cc) = (r as i64 + dr, c as i64 + dc);
                    if rr < 0 || cc < 0 || rr >= nr as i64 || cc >= nc as i64 {
                        continue;
                    }
                    let k = rr as usize * nc + cc as usize;
                    if !taken[k] && m.score[k] >= lim {
                        taken[k] = true;
                        stack.push((rr as usize, cc as usize));
                        region.push((rr as usize, cc as usize));
                    }
                }
            }
            // refine the maximum
            let (mut lat, mut lon) = (m.lat(row), m.lon(col));
            let (mut hl, mut ho) = (dlat * 1.5, dlon * 1.5);
            let mut score = v;
            for _ in 0..3 {
                let a = Area {
                    lat0: lat - hl,
                    lon0: lon - ho,
                    lat1: lat + hl,
                    lon1: lon + ho,
                };
                let fine = self.map(a, 31, 31);
                let (k, s) = fine
                    .score
                    .iter()
                    .copied()
                    .enumerate()
                    .fold((0, f32::MIN), |b, (i, s)| if s > b.1 { (i, s) } else { b });
                if s >= score {
                    lat = fine.lat(k / 31);
                    lon = fine.lon(k % 31);
                    score = s;
                }
                hl /= 8.0;
                ho /= 8.0;
            }
            let here = Point::new(lat, lon);
            if out
                .iter()
                .any(|f| distance(&Point::new(f.lat, f.lon), &here) < res_m)
            {
                continue;
            }
            let extent_km = region
                .iter()
                .map(|&(r, c)| distance(&here, &Point::new(m.lat(r), m.lon(c))))
                .fold(0.0f64, f64::max)
                / 1e3;
            out.push(Fix {
                lat,
                // (an area across 180° runs past it)
                lon: (lon + 180.0).rem_euclid(360.0) - 180.0,
                score,
                extent_km,
            });
        }
        out.sort_by(|x, y| y.score.total_cmp(&x.score));
        out
    }
}
