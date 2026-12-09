// SPDX-License-Identifier: GPL-3.0-or-later
//! Distances on the WGS84 ellipsoid.

/// WGS84 equatorial radius (m) and flattening.
const A: f64 = 6_378_137.0;
const F: f64 = 1.0 / 298.257_223_563;

/// Speed of light in vacuum (m/s).
pub const C: f64 = 299_792_458.0;

/// A point given by geodetic latitude and longitude in degrees, with the
/// trigonometry the distance formula needs precomputed (the map evaluates
/// distances from a few receivers to a million points).
#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub lat: f64,
    pub lon: f64,
    /// Reduced latitude's sine and cosine.
    sb: f64,
    cb: f64,
    lon_r: f64,
}

impl Point {
    pub fn new(lat: f64, lon: f64) -> Self {
        let b = ((1.0 - F) * lat.to_radians().tan()).atan();
        Point {
            lat,
            lon,
            sb: b.sin(),
            cb: b.cos(),
            lon_r: lon.to_radians(),
        }
    }
}

/// Geodesic distance (m) by Lambert's formula: the great circle between
/// the reduced latitudes with a first-order flattening correction. Within
/// about 10 m of Vincenty's result up to several thousand km, which is
/// 0.03 µs of radio path: far below what propagation contributes.
pub fn distance(p: &Point, q: &Point) -> f64 {
    let dl = q.lon_r - p.lon_r;
    let cs = (p.sb * q.sb + p.cb * q.cb * dl.cos()).clamp(-1.0, 1.0);
    let s = cs.acos();
    if s < 1e-12 {
        return 0.0;
    }
    let ss = s.sin();
    // P = (b1 + b2) / 2, Q = (b2 - b1) / 2 of the reduced latitudes
    let (b1, b2) = (p.sb.atan2(p.cb), q.sb.atan2(q.cb));
    let (pp, qq) = ((b1 + b2) / 2.0, (b2 - b1) / 2.0);
    let x = (s - ss) * (pp.sin() * qq.cos()).powi(2) / ((s / 2.0).cos().powi(2));
    let y = (s + ss) * (pp.cos() * qq.sin()).powi(2) / ((s / 2.0).sin().powi(2));
    A * (s - F / 2.0 * (x + y))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference values from Vincenty's inverse formula.
    #[test]
    fn lambert_close_to_vincenty() {
        let cases = [
            // (lat1, lon1, lat2, lon2, metres)
            (60.0, 25.0, 61.0, 26.0, 124_233.1),
            (50.0, 8.0, 60.0, 25.0, 1_547_759.2),
            (40.0, -3.0, 65.0, 30.0, 3_490_609.9),
            (-33.9, 18.4, 51.5, -0.1, 9_631_973.2),
            (10.0, 0.0, 10.0, 1.0, 109_639.3),
        ];
        for (a, b, c, d, m) in cases {
            let got = distance(&Point::new(a, b), &Point::new(c, d));
            assert!((got - m).abs() < 30.0, "{a},{b} -> {c},{d}: {got} vs {m}");
        }
    }

    #[test]
    fn zero_and_symmetry() {
        let p = Point::new(45.0, 10.0);
        let q = Point::new(46.5, 12.25);
        assert_eq!(distance(&p, &p), 0.0);
        assert!((distance(&p, &q) - distance(&q, &p)).abs() < 1e-6);
    }
}
