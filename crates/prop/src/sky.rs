// SPDX-License-Identifier: GPL-3.0-or-later
//! The sky-wave modes of one path (`doc/m9-tdoa.md` §3.5): VOACAP's
//! every mode (its method 25), hour by hour, from the CCIR maps of the
//! month and a sunspot number. The TDoA page weighs them by each
//! receiver's antenna and the path's loss to tell where a time station's
//! marks arrive.

use hfcast::api::{FoF2Model, Ionosphere, Model, Report, Request, Site, Task, predict};
use hfcast::voacap::fastmath::Numerics;
use serde::Serialize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

/// One mode of a path at an hour.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SkyMode {
    pub hops: u32,
    /// "E", "F1", "F2" or "Es".
    pub layer: &'static str,
    /// The elevation angle (degrees) at either end.
    pub elev_deg: f64,
    /// The group delay (ms) and the reflection's virtual height (km).
    pub delay_ms: f64,
    pub vheight_km: f64,
    /// The path's median loss (dB), antennas apart (isotropes).
    pub loss_db: f64,
}

/// Losses beyond this (dB) are VOACAP's way of saying a mode isn't there.
const NO_MODE_DB: f64 = 250.0;

fn layer(code: i32) -> Option<&'static str> {
    match code {
        1 => Some("E"),
        2 => Some("F1"),
        3 => Some("F2"),
        4 => Some("Es"),
        _ => None,
    }
}

/// The modes from `from` to `to` (lat, lon °) on `mhz`, for each UTC hour
/// 0 to 23 of `year`-`month` at sunspot number `ssn`, the least lossy
/// first. Never panics: an engine failure is the error.
pub fn sky_modes(
    from: (f64, f64),
    to: (f64, f64),
    mhz: f64,
    year: u32,
    month: u32,
    ssn: f64,
) -> Result<Vec<Vec<SkyMode>>, String> {
    if !(2.0..=30.0).contains(&mhz) {
        return Err(format!("{mhz} MHz: the sky-wave maps cover 2 to 30 MHz"));
    }
    let req = Request {
        tx: Site {
            name: String::new(),
            lat_deg: from.0,
            lon_deg: from.1,
        },
        rx: Site {
            name: String::new(),
            lat_deg: to.0,
            lon_deg: to.1,
        },
        month,
        year,
        ssn: ssn.clamp(0.0, 300.0),
        power_watts: 1000.0,
        freqs_mhz: vec![mhz],
        required_snr_db: 10.0,
        noise_dbw: 145.0,
        fof2: FoF2Model::Ccir,
        layer_multipliers: [1.0, 1.0, 1.0, 0.0],
        tx_antennas: Vec::new(),
        rx_antennas: Vec::new(),
        ionosphere: Ionosphere::default(),
        model: Model::Compatible,
        numerics: Numerics::reference(),
    };
    let report = catch_unwind(AssertUnwindSafe(|| {
        predict(
            Path::new(hfcast::voacap::data::EMBEDDED),
            &req,
            Task::AllModes,
        )
    }))
    .map_err(|_| "the engine failed".to_string())??;
    let Report::Systems(p) = report else {
        return Err("the engine answered another task".into());
    };
    let mut hours = vec![Vec::new(); 24];
    for h in &p.hours {
        // hours come 1 to 24 (24 is 0 UTC)
        let at = (h.gmt.round() as usize) % 24;
        let Some(Some(m)) = h.allmodes.first() else {
            continue;
        };
        let a = &m.all;
        let mut v: Vec<SkyMode> = (0..a.nmmod.min(20))
            .filter_map(|k| {
                let loss = f64::from(a.tloss[k]);
                let layer = layer(a.nmode[k])?;
                (loss.is_finite() && loss < NO_MODE_DB && a.hn[k] >= 1.0).then(|| SkyMode {
                    hops: a.hn[k].round() as u32,
                    layer,
                    elev_deg: f64::from(a.b[k]),
                    delay_ms: f64::from(a.timed[k]),
                    vheight_km: f64::from(a.hp[k]),
                    loss_db: loss,
                })
            })
            .collect();
        v.sort_by(|x, y| x.loss_db.total_cmp(&y.loss_db));
        hours[at] = v;
    }
    Ok(hours)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_one_hop_path_by_night_and_day() {
        // Taldom to Budapest's west (1600 km) on 4996 kHz, December
        let h = sky_modes((56.733, 37.633), (47.69, 17.25), 4.996, 2026, 12, 100.0).unwrap();
        // night: one F2 hop off a layer near 300 km, later than a 250 km mirror's 6.02 ms
        let night = &h[1][0];
        assert_eq!((night.hops, night.layer), (1, "F2"));
        assert!(
            night.vheight_km > 270.0 && night.vheight_km < 360.0,
            "{night:?}"
        );
        assert!(night.delay_ms > 6.05 && night.delay_ms < 6.4, "{night:?}");
        // noon: an E hop (low and early) among the modes
        assert!(
            h[11]
                .iter()
                .any(|m| m.layer == "E" && m.hops == 1 && m.elev_deg < 6.0),
            "{:?}",
            h[11]
        );
        assert!(sky_modes((0.0, 0.0), (1.0, 1.0), 0.0775, 2026, 12, 100.0).is_err());
    }
}
