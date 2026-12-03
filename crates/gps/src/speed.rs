// SPDX-License-Identifier: GPL-3.0-or-later
//! The receiver's speed.
//!
//! The Web-888's receiver (an ATGM336H, CASIC firmware) starts at 9600
//! baud, too slow for what it sends by default: about 1020 bytes a second
//! (GGA, GLL, GSA ×3, GSV for each system, RMC, VTG, ZDA, TXT) against the
//! line's 960. The line never idles, the receiver queues its reports (up
//! to ~3 s late, measured on a board: each pulse then gets the wrong
//! second), and an 8-bit reader that opens mid-character can stay out of
//! step. So at start: if the receiver doesn't answer at the configured
//! speed but does at 9600, it is told the configured one (CASIC
//! `$PCAS01`) and heard again there. The command isn't saved (no
//! `$PCAS00`): the receiver's flash keeps its default, and a power cycle
//! puts it back at 9600 for the next start to fix. With 9600 configured,
//! nothing is probed or sent.

use crate::{nmea, sys};
use std::fs::File;
use std::io::{self, Read};
use std::time::{Duration, Instant};

/// The receivers' default speed.
pub const DEFAULT_BAUD: u32 = 9600;

/// How long to listen at a speed before calling it wrong.
pub const PROBE: Duration = Duration::from_millis(2500);

/// Sentences with a right checksum that make a speed right.
const ENOUGH: usize = 2;

/// CASIC's `$PCAS01` code for a speed.
pub fn casic_code(baud: u32) -> Option<u8> {
    Some(match baud {
        4800 => 0,
        9600 => 1,
        19200 => 2,
        38400 => 3,
        57600 => 4,
        115_200 => 5,
        _ => return None,
    })
}

/// The command that sets a CASIC receiver's speed (until power-off).
pub fn casic_set_baud(baud: u32) -> Option<String> {
    casic_code(baud).map(|c| nmea::with_checksum(&format!("PCAS01,{c}")) + "\r\n")
}

/// Sentences with a right checksum heard on `f` within `dur` (it stops
/// at `ENOUGH`).
pub fn count_valid(f: &mut File, dur: Duration) -> io::Result<usize> {
    let until = Instant::now() + dur;
    let (mut n, mut line) = (0, Vec::with_capacity(128));
    let mut buf = [0u8; 512];
    while n < ENOUGH {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        if !sys::readable(f, left.as_millis().clamp(1, 250) as i32)? {
            continue;
        }
        let k = match f.read(&mut buf) {
            Ok(0) => break,
            Ok(k) => k,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(e) => return Err(e),
        };
        for &b in &buf[..k] {
            if b == b'\n' {
                if nmea::split(&String::from_utf8_lossy(&line)).is_some() {
                    n += 1;
                }
                line.clear();
            } else if line.len() < 256 {
                line.push(b);
            } else {
                line.clear();
            }
        }
    }
    Ok(n)
}

/// What the start found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// The receiver talks at the configured speed (or 9600 is configured:
    /// not probed).
    Configured,
    /// It was at 9600 and now talks at the configured speed.
    Set,
    /// It is at 9600 and stayed there (not a CASIC receiver, or its
    /// input isn't wired): read at 9600, 7-bit.
    Stayed,
    /// Nothing understood at either speed (no receiver yet, another
    /// speed): read at the configured one.
    Unknown,
}

/// The port open at the receiver's speed, after setting it if it was at
/// 9600: the file, its speed, whether 7-bit, and what was found.
pub fn settle(path: &str, baud: u32, probe: Duration) -> io::Result<(File, u32, bool, Found)> {
    if baud == DEFAULT_BAUD {
        return Ok((
            sys::open_serial(path, baud)?,
            baud,
            false,
            Found::Configured,
        ));
    }
    let mut f = sys::open_serial(path, baud)?;
    if count_valid(&mut f, probe)? >= ENOUGH {
        return Ok((f, baud, false, Found::Configured));
    }
    drop(f);
    let mut slow = sys::open_port(path, DEFAULT_BAUD, true, true)?;
    if count_valid(&mut slow, probe)? < ENOUGH {
        drop(slow);
        return Ok((sys::open_serial(path, baud)?, baud, false, Found::Unknown));
    }
    if let Some(cmd) = casic_set_baud(baud) {
        sys::send(&mut slow, &cmd)?;
        drop(slow);
        // the receiver answers at its new speed from the next sentence
        std::thread::sleep(Duration::from_millis(200));
        let mut f = sys::open_serial(path, baud)?;
        if count_valid(&mut f, probe)? >= ENOUGH {
            return Ok((f, baud, false, Found::Set));
        }
        drop(f);
        slow = sys::open_port(path, DEFAULT_BAUD, true, false)?;
    }
    Ok((slow, DEFAULT_BAUD, true, Found::Stayed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    #[test]
    fn casic_commands() {
        // as sent to the board's receiver (2026-12-03)
        assert_eq!(casic_set_baud(38400).as_deref(), Some("$PCAS01,3*1F\r\n"));
        assert_eq!(casic_set_baud(9600).as_deref(), Some("$PCAS01,1*1D\r\n"));
        assert_eq!(casic_set_baud(14400), None);
    }

    /// A receiver on a pty: it sends a sentence every 40 ms, readable
    /// only while the port's speed is its own (noise otherwise), and
    /// takes `$PCAS01` if `casic`. Its speed and the commands it saw.
    struct Fake {
        path: String,
        speed: Arc<AtomicU32>,
        commands: Arc<std::sync::Mutex<String>>,
        stop: Arc<AtomicBool>,
        _slave: File,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn fake(start: u32, casic: bool) -> Fake {
        let (mut m, mut s) = (0, 0);
        let mut name = [0 as libc::c_char; 128];
        // SAFETY: out pointers to locals; a buffer for the name
        let r = unsafe {
            libc::openpty(
                &mut m,
                &mut s,
                name.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(r, 0);
        // SAFETY: openpty gave us both fds
        let mut master = unsafe { File::from_raw_fd(m) };
        let slave = unsafe { File::from_raw_fd(s) };
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        // raw from the start: a new pty echoes, and the fake's own lines
        // would come back as commands before the reader sets it raw
        // SAFETY: termios is plain data; valid fds
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(s, &mut t);
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(s, libc::TCSANOW, &t);
            libc::fcntl(m, libc::F_SETFL, libc::O_NONBLOCK);
        }
        let speed = Arc::new(AtomicU32::new(start));
        let commands = Arc::new(std::sync::Mutex::new(String::new()));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (speed, commands, stop) = (speed.clone(), commands.clone(), stop.clone());
            std::thread::spawn(move || {
                let line = nmea::with_checksum("GNZDA,120000.000,03,12,2026,00,00") + "\r\n";
                let mut got = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    // the slave's speed, as the reader set it
                    // SAFETY: termios is plain data; a valid fd
                    let port = unsafe {
                        let mut t: libc::termios = std::mem::zeroed();
                        libc::tcgetattr(master.as_raw_fd(), &mut t);
                        match libc::cfgetospeed(&t) {
                            libc::B9600 => 9600,
                            libc::B38400 => 38400,
                            libc::B115200 => 115_200,
                            _ => 0,
                        }
                    };
                    let own = speed.load(Ordering::Relaxed);
                    let out: Vec<u8> = if port == own {
                        line.clone().into_bytes()
                    } else {
                        vec![0xfe, 0x00, 0xe0, 0xf8, b'\n']
                    };
                    let _ = master.write_all(&out);
                    let mut b = [0u8; 256];
                    while let Ok(n) = master.read(&mut b) {
                        if n == 0 {
                            break;
                        }
                        // what the reader sent; a command counts only at
                        // the receiver's own speed
                        if port == own {
                            got.extend_from_slice(&b[..n]);
                        }
                    }
                    let text = String::from_utf8_lossy(&got).into_owned();
                    if !text.is_empty() {
                        commands.lock().unwrap().push_str(&text);
                        if casic && text.contains("$PCAS01,3*1F") {
                            speed.store(38400, Ordering::Relaxed);
                        }
                        got.clear();
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
            });
        }
        Fake {
            path,
            speed,
            commands,
            stop,
            _slave: slave,
        }
    }

    const QUICK: Duration = Duration::from_millis(600);

    #[test]
    fn a_receiver_at_9600_is_set_to_38400() {
        let r = fake(9600, true);
        let (_, baud, seven, found) = settle(&r.path, 38400, QUICK).unwrap();
        assert_eq!((baud, seven, found), (38400, false, Found::Set));
        assert_eq!(r.speed.load(Ordering::Relaxed), 38400);
        assert_eq!(*r.commands.lock().unwrap(), "$PCAS01,3*1F\r\n");
    }

    #[test]
    fn a_receiver_already_fast_is_left_alone() {
        let r = fake(38400, true);
        let (_, baud, _, found) = settle(&r.path, 38400, QUICK).unwrap();
        assert_eq!((baud, found), (38400, Found::Configured));
        assert!(r.commands.lock().unwrap().is_empty());
    }

    #[test]
    fn one_that_ignores_the_command_is_read_at_9600() {
        let r = fake(9600, false);
        let (mut f, baud, seven, found) = settle(&r.path, 38400, QUICK).unwrap();
        assert_eq!((baud, seven, found), (9600, true, Found::Stayed));
        assert!(count_valid(&mut f, QUICK).unwrap() >= ENOUGH);
    }

    #[test]
    fn with_9600_configured_nothing_is_sent() {
        let r = fake(9600, true);
        let (_, baud, _, found) = settle(&r.path, 9600, QUICK).unwrap();
        assert_eq!((baud, found), (9600, Found::Configured));
        std::thread::sleep(Duration::from_millis(200));
        assert!(r.commands.lock().unwrap().is_empty());
        assert_eq!(r.speed.load(Ordering::Relaxed), 9600);
    }

    #[test]
    fn silence_at_both_speeds_reads_at_the_configured_one() {
        let r = fake(19200, true);
        let (_, baud, _, found) = settle(&r.path, 38400, QUICK).unwrap();
        assert_eq!((baud, found), (38400, Found::Unknown));
        assert!(r.commands.lock().unwrap().is_empty());
    }
}
