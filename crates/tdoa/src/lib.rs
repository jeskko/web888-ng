// SPDX-License-Identifier: GPL-3.0-or-later
//! Locating a transmitter by the time differences of arrival (TDoA) of its
//! signal at several receivers whose samples carry GPS time.
//!
//! 1. Each receiver's IQ (same centre frequency, its own rate, gaps and
//!    clock correction, [`Recording`]) is resampled onto one time grid.
//! 2. Every pair of receivers is cross-correlated over the lags their
//!    distance allows ([`corr`]): a peak at lag τ says the signal reached
//!    one receiver τ later than the other.
//! 3. Every point of a map is scored by how well its geometry explains all
//!    pairs' correlations at once ([`map`]); the best points are the
//!    candidate positions.
//!
//! The time differences are those of the paths the signal took: along the
//! ground (LF, VLF, short HF distances) they match the geometry to
//! microseconds; by the ionosphere (HF sky wave) each path is longer by an
//! amount that depends on its length and the layer's height, so fixes are
//! uncertain by tens to hundreds of kilometres. The analysis doesn't hide
//! that: it shows the correlation, and the map shows how sharp the fix is.
//!
//! Plain Rust without threads or I/O, for the browser (WebAssembly) and
//! for programs alike.

pub mod corr;
pub mod geo;
pub mod map;
pub mod recording;

pub use corr::{CorrParams, PairCorr};
pub use geo::Point;
pub use map::{Area, Fix, Geometry, Map};
pub use recording::{Recording, Segment};

/// Settings of an analysis.
#[derive(Clone, Debug)]
pub struct Params {
    /// The common grid's rate (S/s): the receivers' rate, usually.
    pub fs: f64,
    /// Propagation speed as a fraction of c: ground wave over land is a
    /// little slower than light (about 0.9997 at LF).
    pub v_factor: f64,
    /// Lags searched beyond the pair's distance / v (s): room for longer
    /// paths (sky wave) and for receiver delays not yet known.
    pub margin: f64,
    pub corr: CorrParams,
    /// Only this UTC span (s), else wherever the receivers have data.
    pub span: Option<(f64, f64)>,
    /// Each pair's floor from the lags beyond its distance over the speed
    /// ([`corr::correlate_beyond`]); wants a margin about as large as the
    /// widest pair's distance over the speed.
    pub floor_beyond: bool,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            fs: 12_000.0,
            v_factor: 1.0,
            margin: 200e-6,
            corr: CorrParams::default(),
            span: None,
            floor_beyond: false,
        }
    }
}

impl Params {
    pub fn v(&self) -> f64 {
        geo::C * self.v_factor
    }
}

/// The result of correlating the receivers.
#[derive(Clone, Debug)]
pub struct Analysis {
    pub receivers: Vec<Point>,
    pub names: Vec<String>,
    /// The common grid: first sample's time (UTC s) and length.
    pub t0: f64,
    pub n: usize,
    /// Every pair (a < b).
    pub pairs: Vec<PairCorr>,
    pub v: f64,
}

/// Why an analysis can't run.
#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    TooFewReceivers,
    /// A recording has no samples or segments.
    Empty(String),
    /// The recordings don't overlap in time (or the span holds none).
    NoOverlap,
    /// The span is longer than this many seconds (a clock far off?).
    TooLong(f64),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::TooFewReceivers => write!(f, "at least two receivers are needed"),
            Error::Empty(n) => write!(f, "{n}: no samples"),
            Error::NoOverlap => write!(f, "the recordings don't overlap in time"),
            Error::TooLong(s) => write!(f, "the recordings span {s:.0} s: is a clock wrong?"),
        }
    }
}

impl std::error::Error for Error {}

/// The longest grid accepted (s).
const MAX_SPAN: f64 = 900.0;

/// Resamples and correlates every pair.
pub fn analyse(recs: &[Recording], p: &Params) -> Result<Analysis, Error> {
    if recs.len() < 2 {
        return Err(Error::TooFewReceivers);
    }
    let mut spans = Vec::new();
    for r in recs {
        spans.push(r.span().ok_or_else(|| Error::Empty(r.name.clone()))?);
    }
    // the union of the spans (gaps and missing parts are masked), clipped
    let mut t0 = spans.iter().map(|s| s.0).fold(f64::INFINITY, f64::min);
    let mut t1 = spans.iter().map(|s| s.1).fold(f64::NEG_INFINITY, f64::max);
    if let Some((a, b)) = p.span {
        t0 = t0.max(a);
        t1 = t1.min(b);
    }
    if t1 - t0 > MAX_SPAN {
        return Err(Error::TooLong(t1 - t0));
    }
    // overlap of at least two receivers somewhere
    let overlap = spans.iter().enumerate().any(|(i, a)| {
        spans[i + 1..]
            .iter()
            .any(|b| a.1.min(b.1).min(t1) - a.0.max(b.0).max(t0) > p.corr.block)
    });
    if !overlap {
        return Err(Error::NoOverlap);
    }
    let n = ((t1 - t0) * p.fs).floor() as usize + 1;
    let grid: Vec<_> = recs.iter().map(|r| r.resample(t0, p.fs, n)).collect();
    let v = p.v();
    let mut pairs = Vec::new();
    for a in 0..recs.len() {
        for b in a + 1..recs.len() {
            let inner = geo::distance(&recs[a].at, &recs[b].at) / v;
            pairs.push(corr::correlate_beyond(
                (a, b),
                &grid[a].0,
                &grid[a].1,
                &grid[b].0,
                &grid[b].1,
                p.fs,
                inner + p.margin,
                p.floor_beyond.then_some(inner),
                &p.corr,
            ));
        }
    }
    Ok(Analysis {
        receivers: recs.iter().map(|r| r.at).collect(),
        names: recs.iter().map(|r| r.name.clone()).collect(),
        t0,
        n,
        pairs,
        v,
    })
}

impl Analysis {
    pub fn geometry(&self) -> Geometry<'_> {
        Geometry {
            receivers: &self.receivers,
            pairs: &self.pairs,
            v: self.v,
        }
    }

    /// A box around the receivers, `km` beyond them on every side; across
    /// 180° when that is the shorter way round (`lon1` over 180 then).
    pub fn area_around(&self, km: f64) -> Area {
        let lat0 = self.receivers.iter().map(|r| r.lat).fold(90.0, f64::min);
        let lat1 = self.receivers.iter().map(|r| r.lat).fold(-90.0, f64::max);
        let (lon0, lon1) = lon_span(self.receivers.iter().map(|r| r.lon).collect());
        let dlat = km / 111.2;
        let mid = ((lat0 + lat1) / 2.0).to_radians().cos().max(0.2);
        // (at most once round)
        let dlon = (km / (111.3 * mid)).min((360.0 - (lon1 - lon0)) / 2.0);
        Area {
            lat0: (lat0 - dlat).max(-89.0),
            lon0: lon0 - dlon,
            lat1: (lat1 + dlat).min(89.0),
            lon1: lon1 + dlon,
        }
    }
}

/// The shortest stretch of longitude holding all of `lons` (-180..180):
/// from its west end, the east end over 180 when it crosses there.
fn lon_span(mut lons: Vec<f64>) -> (f64, f64) {
    lons.sort_by(f64::total_cmp);
    let (Some(&first), Some(&last)) = (lons.first(), lons.last()) else {
        return (-180.0, 180.0);
    };
    let (mut gap, mut span) = (first + 360.0 - last, (first, last));
    for w in lons.windows(2) {
        if w[1] - w[0] > gap {
            gap = w[1] - w[0];
            span = (w[1], w[0] + 360.0);
        }
    }
    span
}

#[cfg(test)]
mod tests;
