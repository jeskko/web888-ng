// SPDX-License-Identifier: GPL-3.0-or-later
//! Space weather from NOAA SWPC's public files: parsing only, the fetching
//! is `web888_web::spacewx`'s. All of it is worldwide: what depends on the
//! place (aurora, absorption in the D layer) comes as a grid over the
//! Earth, looked up at the receiver and along each path to it.

use serde::Serialize;
use serde_json::Value;

/// A time as NOAA writes it ("2026-12-26T20:01:00Z", "2026-12-26 20:01",
/// with or without fractions; always UTC) as "2026-12-26T20:01:00Z".
pub(crate) fn utc(s: &str) -> Option<String> {
    let s = s.trim();
    let (d, t) = (s.get(..10)?, s.get(11..16)?);
    let digits = |s: &str, sep: u8| {
        s.bytes()
            .enumerate()
            .all(|(i, c)| c.is_ascii_digit() || (c == sep && (i % 3 == 2 || i == 4 || i == 7)))
    };
    if !digits(d, b'-') || !digits(t, b':') {
        return None;
    }
    let sec = s
        .get(17..19)
        .filter(|x| x.bytes().all(|c| c.is_ascii_digit()))
        .unwrap_or("00");
    Some(format!("{d}T{t}:{sec}Z"))
}

/// A number, also written as a string.
fn num(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|x| x.is_finite())
}

fn json(body: &[u8], what: &str) -> Result<Value, String> {
    serde_json::from_slice(body).map_err(|e| format!("{what}: {e}"))
}

/// NOAA's scales, 0 to 5: radio blackouts (R), solar radiation storms (S)
/// and geomagnetic storms (G).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Scales {
    pub time: String,
    pub r: u8,
    pub s: u8,
    pub g: u8,
    /// Today (what is left of it), tomorrow and the day after.
    pub days: Vec<ScaleDay>,
}

/// A day's forecast: chances in %, and the strongest geomagnetic storm.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScaleDay {
    pub date: String,
    pub r1_pct: Option<f64>,
    pub r3_pct: Option<f64>,
    pub s1_pct: Option<f64>,
    pub g: Option<u8>,
}

/// `products/noaa-scales.json`: days by their number from today.
pub fn parse_scales(body: &[u8]) -> Result<Scales, String> {
    let v = json(body, "scales")?;
    let level = |d: &Value, k: &str| {
        num(d.get(k)?.get("Scale"))
            .filter(|x| (0.0..=5.0).contains(x))
            .map(|x| x as u8)
    };
    let now = v.get("0").ok_or("scales: no current values")?;
    let date = |d: &Value| Some(d.get("DateStamp")?.as_str()?.get(..10)?.to_string());
    let time = date(now)
        .zip(now.get("TimeStamp").and_then(Value::as_str))
        .and_then(|(d, t)| utc(&format!("{d} {t}")))
        .ok_or("scales: no time")?;
    let get = |k| level(now, k).ok_or(format!("scales: no {k}"));
    let pct =
        |d: &Value, k: &str, p: &str| num(d.get(k)?.get(p)).filter(|x| (0.0..=100.0).contains(x));
    Ok(Scales {
        time,
        r: get("R")?,
        s: get("S")?,
        g: get("G")?,
        days: ["1", "2", "3"]
            .iter()
            .filter_map(|k| {
                let d = v.get(*k)?;
                Some(ScaleDay {
                    date: date(d)?,
                    r1_pct: pct(d, "R", "MinorProb"),
                    r3_pct: pct(d, "R", "MajorProb"),
                    s1_pct: pct(d, "S", "Prob"),
                    g: level(d, "G"),
                })
            })
            .collect(),
    })
}

/// The planetary K index of three hours, from `time` on.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KpBin {
    pub time: String,
    pub kp: f64,
    /// Not observed: predicted, or for the hours up to midnight
    /// "estimated" (from the day's forecast too).
    pub forecast: bool,
}

/// `products/noaa-planetary-k-index-forecast.json`: the last 8 values
/// observed and up to three days of forecast.
pub fn parse_kp_series(body: &[u8]) -> Result<Vec<KpBin>, String> {
    let v = json(body, "Kp forecast")?;
    let all: Vec<KpBin> = v
        .as_array()
        .ok_or("Kp forecast: not a list")?
        .iter()
        .filter_map(|r| {
            Some(KpBin {
                time: utc(r.get("time_tag")?.as_str()?)?,
                kp: num(r.get("kp")).filter(|k| (0.0..=9.0).contains(k))?,
                forecast: r.get("observed")?.as_str()? != "observed",
            })
        })
        .collect();
    let past = all.iter().filter(|b| !b.forecast).count();
    if all.is_empty() {
        return Err("Kp forecast: no values".into());
    }
    Ok(all
        .into_iter()
        .skip(past.saturating_sub(8))
        .take(8 + 24)
        .collect())
}

/// The day's indices.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Indices {
    /// The 10.7 cm solar flux (SFI).
    pub sfi: f64,
    /// The planetary A index, of the UTC day before.
    pub a: Option<f64>,
}

/// `text/wwv.txt`, the message WWV reads out: "Solar flux 96 and
/// estimated planetary A-index 14."
pub fn parse_wwv(body: &[u8]) -> Result<Indices, String> {
    let s = String::from_utf8_lossy(body);
    let after = |key: &str| {
        let at = s.find(key)? + key.len();
        let n: String = s[at..]
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        n.parse::<f64>().ok()
    };
    Ok(Indices {
        sfi: after("Solar flux")
            .filter(|x| (40.0..=1000.0).contains(x))
            .ok_or("indices: no solar flux")?,
        a: after("A-index").filter(|x| *x <= 400.0),
    })
}

/// A figure of the solar wind, and when it was measured.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reading {
    pub time: String,
    pub value: f64,
}

fn reading(body: &[u8], what: &str, key: &str) -> Result<Reading, String> {
    let v = json(body, what)?;
    let r = v.get(0).ok_or(format!("{what}: no value"))?;
    r.get("time_tag")
        .and_then(Value::as_str)
        .and_then(utc)
        .zip(num(r.get(key)))
        .map(|(time, value)| Reading { time, value })
        .ok_or(format!("{what}: no value"))
}

/// `products/summary/solar-wind-speed.json` (km/s).
pub fn parse_wind_speed(body: &[u8]) -> Result<Reading, String> {
    reading(body, "solar wind", "proton_speed")
}

/// `products/summary/solar-wind-mag-field.json`: Bz (nT), the north-south
/// part of the solar wind's field; south (negative) lets storms in.
pub fn parse_wind_bz(body: &[u8]) -> Result<Reading, String> {
    reading(body, "solar wind's field", "bz_gsm")
}

/// The Sun's X-rays (GOES, 0.1-0.8 nm) by flare class ("B4.3", "M1.2").
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Xray {
    pub time: String,
    pub class: String,
    /// The latest flare: its class and when it was strongest.
    pub flare: Option<String>,
    pub flare_time: Option<String>,
}

/// `json/goes/primary/xray-flares-latest.json`.
pub fn parse_xray(body: &[u8]) -> Result<Xray, String> {
    let v = json(body, "X-rays")?;
    let r = v.get(0).ok_or("X-rays: no value")?;
    let class = |k: &str| {
        let s = r.get(k)?.as_str()?;
        let (c, n) = (s.get(..1)?, s.get(1..)?);
        ("ABCMX".contains(c) && n.len() <= 5 && n.parse::<f64>().is_ok()).then(|| s.to_string())
    };
    let time = |k: &str| utc(r.get(k)?.as_str()?);
    let flare = class("max_class").zip(time("max_time"));
    Ok(Xray {
        time: time("time_tag").ok_or("X-rays: no time")?,
        class: class("current_class").ok_or("X-rays: no class")?,
        flare: flare.as_ref().map(|f| f.0.clone()),
        flare_time: flare.map(|f| f.1),
    })
}

/// Values over the Earth, by latitude and longitude at even steps.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub time: String,
    lat0: f64,
    dlat: f64,
    lon0: f64,
    dlon: f64,
    nlon: usize,
    v: Vec<f32>,
}

impl Grid {
    /// The value nearest a place (the nearest row beyond the first and
    /// last ones).
    pub fn at(&self, lat: f64, lon: f64) -> f64 {
        let rows = self.v.len() / self.nlon;
        let r = ((lat - self.lat0) / self.dlat).round();
        let r = r.clamp(0.0, (rows - 1) as f64) as usize;
        let c = ((lon - self.lon0).rem_euclid(360.0) / self.dlon).round() as usize % self.nlon;
        f64::from(self.v[r * self.nlon + c])
    }

    /// The highest value on the great circle between two places.
    pub fn highest(&self, a: (f64, f64), b: (f64, f64)) -> f64 {
        great_circle(a, b)
            .into_iter()
            .map(|(lat, lon)| self.at(lat, lon))
            .fold(0.0, f64::max)
    }
}

/// The great circle between two places (latitude, longitude).
pub(crate) struct Way {
    a: (f64, f64),
    u: [f64; 3],
    v: [f64; 3],
    w: f64,
}

impl Way {
    pub(crate) fn new(a: (f64, f64), b: (f64, f64)) -> Way {
        let unit = |(lat, lon): (f64, f64)| {
            let (p, l) = (lat.to_radians(), lon.to_radians());
            [p.cos() * l.cos(), p.cos() * l.sin(), p.sin()]
        };
        let (u, v) = (unit(a), unit(b));
        let dot: f64 = (0..3).map(|i| u[i] * v[i]).sum();
        let w = dot.clamp(-1.0, 1.0).acos();
        Way { a, u, v, w }
    }

    /// Its length (radians).
    pub(crate) fn angle(&self) -> f64 {
        self.w
    }

    /// The same place, or its antipode: no one great circle.
    fn vague(&self) -> bool {
        self.w.sin() < 1e-6
    }

    /// The place at the part `t` (0 to 1) of the way.
    pub(crate) fn at(&self, t: f64) -> (f64, f64) {
        if self.vague() {
            return self.a;
        }
        let w = self.w;
        let (p, q) = (((1.0 - t) * w).sin() / w.sin(), (t * w).sin() / w.sin());
        let x: Vec<f64> = (0..3).map(|i| p * self.u[i] + q * self.v[i]).collect();
        (
            x[2].clamp(-1.0, 1.0).asin().to_degrees(),
            x[1].atan2(x[0]).to_degrees(),
        )
    }
}

/// Places along the great circle, both ends included, at most 100 km apart.
fn great_circle(a: (f64, f64), b: (f64, f64)) -> Vec<(f64, f64)> {
    let way = Way::new(a, b);
    if way.vague() {
        return vec![a, b];
    }
    let n = (way.w * 6371.0 / 100.0).ceil().max(1.0) as usize;
    (0..=n).map(|i| way.at(i as f64 / n as f64)).collect()
}

/// `text/drap_global_frequencies.txt` (D-RAP): the highest frequency
/// (MHz) the D layer takes 1 dB or more from, by X-rays on the sunlit side
/// and by protons near the poles.
pub fn parse_absorption(body: &[u8]) -> Result<Grid, String> {
    let s = String::from_utf8_lossy(body);
    let time = s
        .lines()
        .find_map(|l| l.split_once("Valid At :"))
        .and_then(|(_, t)| utc(t))
        .ok_or("absorption: no time")?;
    let row =
        |l: &str| -> Option<Vec<f64>> { l.split_whitespace().map(|x| x.parse().ok()).collect() };
    let mut lons: Vec<f64> = Vec::new();
    let mut lats = Vec::new();
    let mut v = Vec::new();
    for l in s.lines().filter(|l| !l.starts_with('#')) {
        if let Some((lat, vals)) = l.split_once('|') {
            let (Ok(lat), Some(vals)) = (lat.trim().parse::<f64>(), row(vals)) else {
                return Err("absorption: a bad row".into());
            };
            // (the longitudes come first)
            if vals.is_empty()
                || vals.len() != lons.len()
                || vals.iter().any(|x| !(0.0..=100.0).contains(x))
            {
                return Err("absorption: a bad row".into());
            }
            lats.push(lat);
            v.extend(vals.iter().map(|x| *x as f32));
        } else if lons.is_empty()
            && let Some(r) = row(l).filter(|r| r.len() > 1)
        {
            lons = r;
        }
    }
    let even = |a: &[f64]| {
        let d = a.get(1)? - a.first()?;
        (d != 0.0 && a.windows(2).all(|w| (w[1] - w[0] - d).abs() < 1e-6)).then_some(d)
    };
    let (Some(dlat), Some(dlon)) = (even(&lats), even(&lons)) else {
        return Err("absorption: not a grid".into());
    };
    if (dlon * lons.len() as f64 - 360.0).abs() > 1e-6 {
        return Err("absorption: not the whole Earth".into());
    }
    Ok(Grid {
        time,
        lat0: lats[0],
        dlat,
        lon0: lons[0],
        dlon,
        nlon: lons.len(),
        v,
    })
}

/// `json/ovation_aurora_latest.json` (OVATION): the chance (%) of aurora
/// overhead, by degree, about an hour ahead of the solar wind measured.
pub fn parse_aurora(body: &[u8]) -> Result<Grid, String> {
    #[derive(serde::Deserialize)]
    struct Ovation {
        #[serde(rename = "Forecast Time")]
        time: String,
        coordinates: Vec<(f32, f32, f32)>,
    }
    let o: Ovation = serde_json::from_slice(body).map_err(|e| format!("aurora: {e}"))?;
    let mut v = vec![f32::NAN; 181 * 360];
    for (lon, lat, p) in o.coordinates {
        if !(0.0..360.0).contains(&lon)
            || !(-90.0..=90.0).contains(&lat)
            || !(0.0..=100.0).contains(&p)
        {
            return Err("aurora: a bad value".into());
        }
        v[(lat + 90.0) as usize * 360 + lon as usize] = p;
    }
    if v.iter().any(|x| x.is_nan()) {
        return Err("aurora: not the whole Earth".into());
    }
    Ok(Grid {
        time: utc(&o.time).ok_or("aurora: no time")?,
        lat0: -90.0,
        dlat: 1.0,
        lon0: 0.0,
        dlon: 1.0,
        nlon: 360,
        v,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        for (a, b) in [
            ("2026-12-26T20:01:00Z", "2026-12-26T20:01:00Z"),
            ("2026-12-26 20:02 UTC", "2026-12-26T20:02:00Z"),
            ("2026-12-26 20:02:07.000", "2026-12-26T20:02:07Z"),
        ] {
            assert_eq!(utc(a).as_deref(), Some(b));
        }
        for bad in ["", "2026-12-26", "yesterday at noon", "2026-12-26Tab:cd"] {
            assert_eq!(utc(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_scales() {
        let day = |r: &str, s: &str, g: &str| {
            format!(
                r#"{{"DateStamp":"2026-12-26","TimeStamp":"20:03:00","R":{r},"S":{s},"G":{g}}}"#
            )
        };
        let body = format!(
            r#"{{"0":{},"1":{},"-1":{{}}}}"#,
            day(
                r#"{"Scale":"2","MinorProb":null}"#,
                r#"{"Scale":"0","Prob":null}"#,
                r#"{"Scale":"1"}"#
            ),
            day(
                r#"{"Scale":null,"MinorProb":"55","MajorProb":"10"}"#,
                r#"{"Scale":null,"Prob":"1"}"#,
                r#"{"Scale":"3"}"#
            ),
        );
        let s = parse_scales(body.as_bytes()).unwrap();
        assert_eq!((s.r, s.s, s.g), (2, 0, 1));
        assert_eq!(s.time, "2026-12-26T20:03:00Z");
        assert_eq!(
            s.days,
            [ScaleDay {
                date: "2026-12-26".into(),
                r1_pct: Some(55.0),
                r3_pct: Some(10.0),
                s1_pct: Some(1.0),
                g: Some(3),
            }]
        );
        assert!(parse_scales(b"{}").is_err());
    }

    #[test]
    fn kp_past_and_to_come() {
        let mut rows: Vec<Value> = (0..20)
            .map(|i| {
                serde_json::json!({
                    "time_tag": format!("2026-12-{:02}T00:00:00", i + 1),
                    "kp": 1.0, "observed": "observed",
                })
            })
            .collect();
        rows.push(serde_json::json!({
            "time_tag": "2026-12-26T18:00:00", "kp": 2.0, "observed": "estimated",
        }));
        for h in ["21", "22"] {
            rows.push(serde_json::json!({
                "time_tag": format!("2026-12-26T{h}:00:00"), "kp": 5.33, "observed": "predicted",
            }));
        }
        let k = parse_kp_series(&serde_json::to_vec(&rows).unwrap()).unwrap();
        assert_eq!(k.len(), 11);
        assert_eq!((k[7].kp, k[7].forecast), (1.0, false));
        assert_eq!((k[8].kp, k[8].forecast), (2.0, true));
        assert!(parse_kp_series(b"[]").is_err());
    }

    #[test]
    fn indices_wind_and_xrays() {
        let i = parse_wwv(
            b"Solar flux 96 and estimated planetary A-index 14.\nThe estimated planetary K-index",
        )
        .unwrap();
        assert_eq!((i.sfi, i.a), (96.0, Some(14.0)));
        assert!(parse_wwv(b"no message").is_err());

        let bz =
            parse_wind_bz(br#"[{"bt":5,"bz_gsm":-12,"time_tag":"2026-12-26T20:01:00Z"}]"#).unwrap();
        assert_eq!(bz.value, -12.0);
        assert!(
            parse_wind_speed(br#"[{"proton_speed":null,"time_tag":"2026-12-26T20:01:00Z"}]"#)
                .is_err()
        );

        let x = br#"[{"time_tag":"2026-12-26T20:02:00Z","current_class":"B4.3",
            "max_time":"2026-12-26T18:48:00Z","max_class":"M1.5"}]"#;
        let x = parse_xray(x).unwrap();
        assert_eq!(
            (x.class.as_str(), x.flare.as_deref()),
            ("B4.3", Some("M1.5"))
        );
        // a flare still growing has no class yet
        let x = br#"[{"time_tag":"2026-12-26T20:02:00Z","current_class":"C4.3",
            "max_time":null,"max_class":"Unk"}]"#;
        assert_eq!(parse_xray(x).unwrap().flare, None);
    }

    #[test]
    fn absorption_by_place() {
        let body = "# Product Valid At : 2026-12-26 20:02 UTC\n#\n     -135 -45 45 135\n-----\n \
                    45 | 0.0 1.0 2.0 3.0\n  0 | 4.0 5.0 6.0 7.0\n-45 | 8.0 9.0 9.5 9.9\n";
        let g = parse_absorption(body.as_bytes()).unwrap();
        assert_eq!(g.time, "2026-12-26T20:02:00Z");
        assert_eq!(g.at(45.0, -135.0), 0.0);
        assert_eq!(g.at(89.0, 50.0), 2.0);
        // over the date line
        assert_eq!(g.at(1.0, 179.0), 7.0);
        assert_eq!(g.at(1.0, -179.0), 4.0);
        for bad in [
            body.replace("5.0 6.0", "5.0"),
            body.replace("Valid", ""),
            body.replace("135\n", "130\n"),
            // rows without values before the longitudes, and none after
            "# Valid At : 2026-12-26 20:02 UTC\n45 |\n0 |\n-135 -45 45 135\n".into(),
        ] {
            assert!(parse_absorption(bad.as_bytes()).is_err());
        }
    }

    #[test]
    fn aurora_along_a_path() {
        // an oval at 65 to 70 N
        let mut c = Vec::new();
        for lon in 0..360 {
            for lat in -90..=90 {
                c.push((lon, lat, if (65..=70).contains(&lat) { 40 } else { 0 }));
            }
        }
        let body = serde_json::json!({ "Forecast Time": "2026-12-26T21:01:00Z", "coordinates": c });
        let g = parse_aurora(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(g.at(67.0, -20.0), 40.0);
        // New England to Japan crosses it, to South America doesn't
        assert_eq!(g.highest((35.7, 139.7), (42.0, -71.0)), 40.0);
        assert_eq!(g.highest((-23.5, -46.6), (42.0, -71.0)), 0.0);
        c.pop();
        let body = serde_json::json!({ "Forecast Time": "2026-12-26T21:01:00Z", "coordinates": c });
        assert!(parse_aurora(&serde_json::to_vec(&body).unwrap()).is_err());
    }
}
