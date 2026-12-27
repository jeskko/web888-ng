// SPDX-License-Identifier: GPL-3.0-or-later
//! NMEA 0183 sentences as GNSS receivers send them (up to 4.11: the
//! system id in GSA, the signal id in GSV), the few a receiver's clock
//! and position need: RMC, GGA, GSA, GSV, ZDA, GLL and TXT.
//!
//! The Web-888's receiver (an ATGM336H on the PS UART 1, 8N1; its speed
//! in [`crate::speed`]) talks GN for combined solutions and GP/GL/BD for
//! each system's satellites, and reports its antenna in TXT (`ANTENNA
//! OPEN`, `OK`, `SHORT`); `tests/data/web888-noantenna.nmea` is a capture.

/// One sentence's talker, type and fields (after the type, before the
/// checksum), if its checksum is right.
pub fn split(line: &str) -> Option<(&str, &str, Vec<&str>)> {
    let line = line.trim_end_matches(['\r', '\n']);
    let body = line.strip_prefix('$')?;
    let (body, sum) = body.rsplit_once('*')?;
    let want = u8::from_str_radix(sum.get(..2)?, 16).ok()?;
    if body.bytes().fold(0u8, |a, b| a ^ b) != want {
        return None;
    }
    let mut f = body.split(',');
    let addr = f.next()?;
    if addr.len() < 4 || !addr.is_ascii() {
        return None;
    }
    // proprietary sentences ($Pxxx) have no talker; give them "P"
    let (talker, kind) = match addr.strip_prefix('P') {
        Some(kind) => ("P", kind),
        None => addr.split_at(2),
    };
    Some((talker, kind, f.collect()))
}

/// A sentence's checksum, for tests and fakes: `$BODY*HH`.
pub fn with_checksum(body: &str) -> String {
    let sum = body.bytes().fold(0u8, |a, b| a ^ b);
    format!("${body}*{sum:02X}")
}

/// Seconds of the day from `hhmmss[.sss]`.
pub fn time_of_day(s: &str) -> Option<f64> {
    if s.len() < 6 || !s.is_ascii() {
        return None;
    }
    let h: u32 = s[0..2].parse().ok()?;
    let m: u32 = s[2..4].parse().ok()?;
    let sec: f64 = s[4..].parse().ok()?;
    if h > 23 || m > 59 || !(0.0..61.0).contains(&sec) {
        return None;
    }
    Some(h as f64 * 3600.0 + m as f64 * 60.0 + sec)
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date as days since 1970 from RMC's `ddmmyy` (years 1980-2079:
/// receivers before their first fix count from 1980, GPS's epoch).
pub fn rmc_date(s: &str) -> Option<i64> {
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let d: u32 = s[0..2].parse().ok()?;
    let m: u32 = s[2..4].parse().ok()?;
    let y: i64 = s[4..6].parse().ok()?;
    date(if y >= 80 { 1900 + y } else { 2000 + y }, m, d)
}

fn date(y: i64, m: u32, d: u32) -> Option<i64> {
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| days_from_civil(y, m, d))
}

/// Degrees from `(d)ddmm.mmmm` and a hemisphere letter.
pub fn coord(v: &str, hemi: &str) -> Option<f64> {
    // (line noise with a matching checksum: no slicing inside a character)
    if !v.is_ascii() {
        return None;
    }
    let dot = v.find('.').unwrap_or(v.len());
    if dot < 3 {
        return None;
    }
    let deg: f64 = v[..dot - 2].parse().ok()?;
    let min: f64 = v[dot - 2..].parse().ok()?;
    if min >= 60.0 {
        return None;
    }
    let x = deg + min / 60.0;
    match hemi {
        "N" | "E" => Some(x),
        "S" | "W" => Some(-x),
        _ => None,
    }
}

fn pos(f: &[&str], i: usize) -> Option<(f64, f64)> {
    let lat = coord(f.get(i)?, f.get(i + 1)?)?;
    let lon = coord(f.get(i + 2)?, f.get(i + 3)?)?;
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon))
}

fn num<T: std::str::FromStr>(f: &[&str], i: usize) -> Option<T> {
    f.get(i).filter(|s| !s.is_empty())?.parse().ok()
}

/// A satellite in view (GSV).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Sat {
    /// GPS, GLONASS, Galileo, BeiDou, QZSS, NavIC.
    pub system: &'static str,
    pub prn: u16,
    pub elevation: Option<u8>,
    pub azimuth: Option<u16>,
    /// C/N0, dB-Hz (none: not tracked).
    pub snr: Option<u8>,
}

/// The constellation of a GSV talker.
pub fn system_of_talker(talker: &str) -> &'static str {
    match talker {
        "GP" => "GPS",
        "GL" => "GLONASS",
        "GA" => "Galileo",
        "BD" | "GB" => "BeiDou",
        "GQ" | "QZ" => "QZSS",
        "GI" => "NavIC",
        _ => "other",
    }
}

/// The constellation of NMEA 4.1's system id (GSA's last field).
pub fn system_of_id(id: u8) -> &'static str {
    match id {
        1 => "GPS",
        2 => "GLONASS",
        3 => "Galileo",
        4 => "BeiDou",
        5 => "QZSS",
        6 => "NavIC",
        _ => "other",
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Sentence {
    /// Recommended minimum: time, validity, position, speed (m/s), date.
    Rmc {
        time: Option<f64>,
        valid: bool,
        pos: Option<(f64, f64)>,
        speed: Option<f64>,
        date: Option<i64>,
    },
    /// Fix data: time, quality (0 none, 1 GPS, 2 DGPS, ...), satellites
    /// used, HDOP, altitude above mean sea level (m).
    Gga {
        time: Option<f64>,
        quality: u8,
        used: u8,
        hdop: Option<f64>,
        alt: Option<f64>,
        pos: Option<(f64, f64)>,
    },
    /// Position and time.
    Gll {
        time: Option<f64>,
        valid: bool,
        pos: Option<(f64, f64)>,
    },
    /// Active satellites: fix mode (1 none, 2 2D, 3 3D), the PRNs used,
    /// the system (NMEA 4.1; none before).
    Gsa {
        mode: u8,
        used: Vec<u16>,
        system: Option<&'static str>,
    },
    /// Satellites in view, one message of a cycle (`num` of `total`).
    Gsv {
        system: &'static str,
        total: u8,
        num: u8,
        in_view: u8,
        sats: Vec<Sat>,
    },
    /// Time and date.
    Zda {
        time: Option<f64>,
        date: Option<i64>,
    },
    /// Text from the receiver.
    Txt {
        text: String,
    },
    Other,
}

/// Parse one line (none: not a sentence, or a wrong checksum).
pub fn parse(line: &str) -> Option<Sentence> {
    let (talker, kind, f) = split(line)?;
    Some(match kind {
        "RMC" => Sentence::Rmc {
            time: f.first().and_then(|s| time_of_day(s)),
            valid: f.get(1) == Some(&"A"),
            pos: pos(&f, 2),
            // knots
            speed: num(&f, 6).map(|k: f64| k * 1852.0 / 3600.0),
            date: f.get(8).and_then(|s| rmc_date(s)),
        },
        "GGA" => Sentence::Gga {
            time: f.first().and_then(|s| time_of_day(s)),
            quality: num(&f, 5).unwrap_or(0),
            used: num(&f, 6).unwrap_or(0),
            hdop: num(&f, 7),
            alt: num(&f, 8),
            pos: pos(&f, 1),
        },
        "GLL" => Sentence::Gll {
            time: f.get(4).and_then(|s| time_of_day(s)),
            valid: f.get(5) == Some(&"A"),
            pos: pos(&f, 0),
        },
        "GSA" => Sentence::Gsa {
            mode: num(&f, 1).unwrap_or(1),
            used: f
                .iter()
                .skip(2)
                .take(12)
                .filter_map(|s| s.parse().ok())
                .collect(),
            system: f.get(17).and_then(|s| s.parse().ok()).map(system_of_id),
        },
        "GSV" => {
            let system = system_of_talker(talker);
            let sats = f[3.min(f.len())..]
                .chunks(4)
                .filter(|c| c.len() == 4)
                .filter_map(|c| {
                    Some(Sat {
                        system,
                        prn: c[0].parse().ok()?,
                        elevation: c[1].parse().ok(),
                        azimuth: c[2].parse().ok(),
                        snr: c[3].parse().ok(),
                    })
                })
                .collect();
            Sentence::Gsv {
                system,
                total: num(&f, 0).unwrap_or(1),
                num: num(&f, 1).unwrap_or(1),
                in_view: num(&f, 2).unwrap_or(0),
                sats,
            }
        }
        "ZDA" => Sentence::Zda {
            time: f.first().and_then(|s| time_of_day(s)),
            date: (|| date(num(&f, 3)?, num(&f, 2)?, num(&f, 1)?))(),
        },
        "TXT" => Sentence::Txt {
            text: f.get(3).map(|s| s.to_string()).unwrap_or_default(),
        },
        _ => Sentence::Other,
    })
}

/// The antenna's state from a receiver's text, if it is about that:
/// "OPEN", "OK", "SHORT" (`ANTENNA OPEN`, u-blox `ANTSTATUS=OK`).
pub fn antenna(text: &str) -> Option<String> {
    let t = text.trim();
    let s = t
        .strip_prefix("ANTENNA ")
        .or_else(|| t.strip_prefix("ANTSTATUS="))?;
    Some(s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums() {
        assert!(split("$GNRMC,,V,,,,,,,,,,N,V*37\r\n").is_some());
        assert!(split("$GNRMC,,V,,,,,,,,,,N,V*36").is_none());
        assert!(split("GNRMC,,V,,,,,,,,,,N,V*37").is_none());
        assert!(split("$GNRMC,,V,,,,,,,,,,N,V").is_none());
        assert_eq!(
            with_checksum("GNRMC,,V,,,,,,,,,,N,V"),
            "$GNRMC,,V,,,,,,,,,,N,V*37"
        );
    }

    #[test]
    fn dates_and_times() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 12, 2), 20_789);
        assert_eq!(rmc_date("021226"), Some(20_789));
        assert_eq!(time_of_day("235959.000"), Some(86_399.0));
        assert_eq!(time_of_day("120000"), Some(43_200.0));
        assert_eq!(time_of_day("246000"), None);
        assert_eq!(rmc_date("321326"), None);
    }

    #[test]
    fn coordinates() {
        let lat = coord("4221.4980", "N").unwrap();
        let lon = coord("07103.6180", "W").unwrap();
        assert!((lat - 42.358_3).abs() < 1e-6, "{lat}");
        assert!((lon + 71.060_3).abs() < 1e-6, "{lon}");
        assert_eq!(coord("", "N"), None);
        assert_eq!(coord("4261.0", "N"), None);
        assert_eq!(coord("4é1.0", "N"), None);
        assert_eq!(coord("é21.4980", "N"), None);
    }

    #[test]
    fn the_web888_receiver_without_an_antenna() {
        // captured on a Web-888, 2026-12-02 (no antenna connected)
        let s = parse("$GNGGA,,,,,,0,00,25.5,,,,,,*64").unwrap();
        assert_eq!(
            s,
            Sentence::Gga {
                time: None,
                quality: 0,
                used: 0,
                hdop: Some(25.5),
                alt: None,
                pos: None
            }
        );
        let s = parse("$GNGSA,A,1,,,,,,,,,,,,,25.5,25.5,25.5,4*04").unwrap();
        assert_eq!(
            s,
            Sentence::Gsa {
                mode: 1,
                used: vec![],
                system: Some("BeiDou")
            }
        );
        let Sentence::Gsv {
            system,
            sats,
            in_view,
            ..
        } = parse("$GLGSV,1,1,02,70,,,44,86,,,39,0*78").unwrap()
        else {
            panic!()
        };
        assert_eq!((system, in_view), ("GLONASS", 2));
        assert_eq!(sats[0].prn, 70);
        assert_eq!(sats[0].snr, Some(44));
        assert_eq!(sats[1].elevation, None);
        assert_eq!(
            parse("$GNRMC,,V,,,,,,,,,,N,V*37"),
            Some(Sentence::Rmc {
                time: None,
                valid: false,
                pos: None,
                speed: None,
                date: None
            })
        );
        let Some(Sentence::Txt { text }) = parse("$GPTXT,01,01,01,ANTENNA OPEN*25") else {
            panic!()
        };
        assert_eq!(antenna(&text).as_deref(), Some("OPEN"));
        assert_eq!(antenna("ANTSTATUS=OK").as_deref(), Some("OK"));
        assert_eq!(antenna("SW=1.0"), None);
    }

    #[test]
    fn a_fix() {
        let rmc =
            with_checksum("GNRMC,101502.000,A,4221.4980,N,07103.6180,W,1.94,0.00,021226,,,A,V");
        let Some(Sentence::Rmc {
            time,
            valid,
            pos,
            speed,
            date,
        }) = parse(&rmc)
        else {
            panic!("{rmc}")
        };
        assert_eq!(time, Some(10.0 * 3600.0 + 15.0 * 60.0 + 2.0));
        assert!(valid);
        assert!((speed.unwrap() - 0.998).abs() < 1e-3);
        assert_eq!(date, Some(20_789));
        let (lat, lon) = pos.unwrap();
        assert!((lat - 42.3583).abs() < 1e-4 && (lon + 71.0603).abs() < 1e-4);
        let gga =
            with_checksum("GNGGA,101502.000,4221.4980,N,07103.6180,W,1,09,0.9,12.3,M,-33.0,M,,");
        let Some(Sentence::Gga {
            quality,
            used,
            hdop,
            alt,
            ..
        }) = parse(&gga)
        else {
            panic!()
        };
        assert_eq!((quality, used, hdop, alt), (1, 9, Some(0.9), Some(12.3)));
        let gsa = with_checksum("GNGSA,A,3,05,13,15,,,,,,,,,,1.6,0.9,1.3,1");
        assert_eq!(
            parse(&gsa),
            Some(Sentence::Gsa {
                mode: 3,
                used: vec![5, 13, 15],
                system: Some("GPS")
            })
        );
        let zda = with_checksum("GNZDA,101502.000,02,12,2026,00,00");
        assert_eq!(
            parse(&zda),
            Some(Sentence::Zda {
                time: Some(36_902.0),
                date: Some(20_789)
            })
        );
    }
}
