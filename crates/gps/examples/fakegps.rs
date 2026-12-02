// SPDX-License-Identifier: GPL-3.0-or-later
//! A GPS receiver on a pty, for web888d's `[gps]` without one:
//!
//!     cargo run -p web888-gps --example fakegps [-- --nofix | --replay FILE]
//!
//! prints the pty's path (put it in `[gps] device`) and sends, 60 ms
//! after each whole second of the system clock, a burst like the
//! Web-888's receiver's with a 3D fix at FN42aa's centre (`--nofix`: no
//! antenna; `--replay FILE`: a capture's lines, ~11 a second). No PPS:
//! the kernel's PPS needs the real pin.

use std::io::Write;
use std::os::fd::FromRawFd;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use web888_gps::nmea::with_checksum;

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

fn burst(utc: i64, fix: bool) -> String {
    let (y, m, d) = civil(utc.div_euclid(86_400));
    let t = utc.rem_euclid(86_400);
    let hms = format!("{:02}{:02}{:02}.000", t / 3600, t / 60 % 60, t % 60);
    let dmy = format!("{d:02}{m:02}{:02}", y % 100);
    let lines: Vec<String> = if fix {
        // FN42aa's centre: 42.0208 N, 71.9583 W
        vec![
            format!("GNGGA,{hms},4201.2500,N,07157.5000,W,1,09,0.9,85.0,M,-33.0,M,,"),
            format!("GNGLL,4201.2500,N,07157.5000,W,{hms},A,A"),
            "GNGSA,A,3,05,13,15,18,20,,,,,,,,1.6,0.9,1.3,1".into(),
            "GNGSA,A,3,70,86,,,,,,,,,,,1.6,0.9,1.3,2".into(),
            "GNGSA,A,3,07,10,,,,,,,,,,,1.6,0.9,1.3,4".into(),
            "GPGSV,2,1,06,05,40,083,46,13,60,200,44,15,20,300,38,18,05,010,31,0".into(),
            "GPGSV,2,2,06,20,10,120,30,24,03,250,,0".into(),
            "GLGSV,1,1,02,70,35,100,43,86,50,210,39,0".into(),
            "BDGSV,1,1,02,07,45,150,41,10,25,330,35,0".into(),
            format!("GNRMC,{hms},A,4201.2500,N,07157.5000,W,0.00,0.00,{dmy},,,A,V"),
            "GNVTG,0.00,T,,M,0.00,N,0.00,K,A".into(),
            format!("GNZDA,{hms},{d:02},{m:02},{y},00,00"),
            "GPTXT,01,01,01,ANTENNA OK".into(),
        ]
    } else {
        vec![
            "GNGGA,,,,,,0,00,25.5,,,,,,".into(),
            "GNGLL,,,,,,V,N".into(),
            "GNGSA,A,1,,,,,,,,,,,,,25.5,25.5,25.5,1".into(),
            "GPGSV,1,1,00,0".into(),
            "GLGSV,1,1,02,70,,,44,86,,,39,0".into(),
            "GNRMC,,V,,,,,,,,,,N,V".into(),
            "GNZDA,,,,,,".into(),
            "GPTXT,01,01,01,ANTENNA OPEN".into(),
        ]
    };
    lines.iter().map(|l| with_checksum(l) + "\r\n").collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let fix = !args.iter().any(|a| a == "--nofix");
    let replay = args
        .iter()
        .position(|a| a == "--replay")
        .map(|i| std::fs::read_to_string(&args[i + 1]).expect("the capture"));
    let (mut m, mut s) = (0, 0);
    let mut name = [0 as libc::c_char; 128];
    // SAFETY: out pointers to locals, a buffer for the name
    let r = unsafe {
        libc::openpty(
            &mut m,
            &mut s,
            name.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(r, 0, "openpty");
    // SAFETY: openpty's fds, owned here; the slave stays open so the
    // master doesn't see a hangup between readers
    let mut master = unsafe { std::fs::File::from_raw_fd(m) };
    let _slave = unsafe { std::fs::File::from_raw_fd(s) };
    let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) };
    println!("{}", path.to_string_lossy());
    let mut lines = replay.as_deref().map(|t| t.lines().cycle());
    loop {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let next = now.as_secs() + 1;
        std::thread::sleep(Duration::from_secs(next) - now + Duration::from_millis(60));
        let text = match lines.as_mut() {
            Some(l) => l
                .take(11)
                .map(|x| x.trim_end().to_string() + "\r\n")
                .collect(),
            None => burst(next as i64, fix),
        };
        // 9600 baud: ~1 ms a character
        for chunk in text.as_bytes().chunks(16) {
            if master.write_all(chunk).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    }
}
