// SPDX-License-Identifier: GPL-3.0-or-later
//! The serial port, the kernel's PPS device and chrony's socket.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

fn speed(baud: u32) -> io::Result<libc::speed_t> {
    Ok(match baud {
        4800 => libc::B4800,
        9600 => libc::B9600,
        19200 => libc::B19200,
        38400 => libc::B38400,
        57600 => libc::B57600,
        115_200 => libc::B115200,
        230_400 => libc::B230400,
        460_800 => libc::B460800,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{baud} baud isn't supported"),
            ));
        }
    })
}

/// Open a serial port raw, 8N1 at `baud`, reading only; a terminal that
/// isn't a serial port (a pty, in tests) takes the settings it can.
pub fn open_serial(path: &str, baud: u32) -> io::Result<File> {
    open_port(path, baud, false, false)
}

/// Open a serial port raw at `baud`, no parity, one stop bit: 8 data bits,
/// or 7 (`seven`: NMEA is ASCII, and a 7-bit frame finds its start bit
/// again within a character on a line that never idles, where an 8-bit
/// one can stay out of step); `write` to send the receiver commands.
pub fn open_port(path: &str, baud: u32, seven: bool, write: bool) -> io::Result<File> {
    let sp = speed(baud)?;
    let c = std::ffi::CString::new(path).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mode = if write { libc::O_RDWR } else { libc::O_RDONLY };
    // SAFETY: a valid C string; the fd is owned from here on
    let fd = unsafe {
        OwnedFd::from_raw_fd(cvt(libc::open(
            c.as_ptr(),
            mode | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NONBLOCK,
        ))?)
    };
    // SAFETY: termios is plain data; the calls get a valid fd and pointer
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        cvt(libc::tcgetattr(fd.as_raw_fd(), &mut t))?;
        libc::cfmakeraw(&mut t);
        t.c_cflag |= libc::CLOCAL | libc::CREAD;
        t.c_cflag &= !(libc::CSTOPB | libc::PARENB | libc::CRTSCTS);
        if seven {
            t.c_cflag = (t.c_cflag & !libc::CSIZE) | libc::CS7;
        }
        libc::cfsetispeed(&mut t, sp);
        libc::cfsetospeed(&mut t, sp);
        cvt(libc::tcsetattr(fd.as_raw_fd(), libc::TCSANOW, &t))?;
        libc::tcflush(fd.as_raw_fd(), libc::TCIFLUSH);
    }
    Ok(File::from(fd))
}

/// Send `line` 8N1 (a port read 7-bit is set to 8 bits first: a 7-bit
/// frame reaches an 8N1 receiver as other characters, and the board's
/// receiver ignored the command) and wait until it has left the port.
/// A pty is always 8-bit, so only a board shows this (2026-12-03).
pub fn send(f: &mut File, line: &str) -> io::Result<()> {
    use std::io::Write;
    // SAFETY: termios is plain data; the calls get a valid fd and pointer
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        cvt(libc::tcgetattr(f.as_raw_fd(), &mut t))?;
        if t.c_cflag & libc::CSIZE != libc::CS8 {
            t.c_cflag = (t.c_cflag & !libc::CSIZE) | libc::CS8;
            cvt(libc::tcsetattr(f.as_raw_fd(), libc::TCSANOW, &t))?;
        }
    }
    let mut b = line.as_bytes();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !b.is_empty() {
        match f.write(b) {
            Ok(n) => b = &b[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() > until {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
    // SAFETY: a valid fd; tcdrain blocks until the output is sent
    cvt(unsafe { libc::tcdrain(f.as_raw_fd()) })?;
    Ok(())
}

/// Wait up to `ms` for `fd` to be readable.
pub fn readable(fd: &impl AsRawFd, ms: i32) -> io::Result<bool> {
    let mut p = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd
    let n = unsafe { libc::poll(&mut p, 1, ms) };
    match n {
        n if n < 0 => {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                Ok(false)
            } else {
                Err(e)
            }
        }
        0 => Ok(false),
        _ if p.revents & (libc::POLLERR | libc::POLLNVAL) != 0 => {
            Err(io::Error::other("the port failed"))
        }
        _ => Ok(true),
    }
}

// linux/pps.h
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct PpsKtime {
    sec: i64,
    nsec: i32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct PpsKinfo {
    assert_sequence: u32,
    clear_sequence: u32,
    assert_tu: PpsKtime,
    clear_tu: PpsKtime,
    current_mode: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct PpsFdata {
    info: PpsKinfo,
    timeout: PpsKtime,
}

/// `_IOWR('p', 0xa4, struct pps_fdata *)`: the size is a pointer's.
const PPS_FETCH: u32 =
    (3 << 30) | ((std::mem::size_of::<*mut PpsFdata>() as u32) << 16) | ((b'p' as u32) << 8) | 0xa4;

/// A kernel PPS source (`/dev/ppsN`).
pub struct Pps {
    f: File,
}

/// An assert edge: the kernel's count of them and the system time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edge {
    pub sequence: u32,
    pub time: f64,
}

impl Pps {
    pub fn open(path: &str) -> io::Result<Pps> {
        Ok(Pps {
            f: File::open(path)?,
        })
    }

    /// The latest assert edge, waiting up to `timeout_s` for the next
    /// (none: none came).
    pub fn fetch(&self, timeout_s: u32) -> io::Result<Option<Edge>> {
        let mut d = PpsFdata {
            timeout: PpsKtime {
                sec: timeout_s as i64,
                nsec: 0,
                flags: 0,
            },
            ..Default::default()
        };
        // SAFETY: PPS_FETCH reads and writes one pps_fdata
        let r = unsafe { libc::ioctl(self.f.as_raw_fd(), PPS_FETCH as _, &mut d as *mut PpsFdata) };
        if r < 0 {
            let e = io::Error::last_os_error();
            return match e.raw_os_error() {
                Some(libc::ETIMEDOUT) | Some(libc::EINTR) => Ok(None),
                _ => Err(e),
            };
        }
        let t = d.info.assert_tu;
        Ok((d.info.assert_sequence > 0).then_some(Edge {
            sequence: d.info.assert_sequence,
            time: t.sec as f64 + t.nsec as f64 * 1e-9,
        }))
    }
}

/// chrony's `struct sock_sample` with a 64-bit `time_t` (40 bytes; chrony
/// 4.8 takes the 32-bit layout too): the system time a measurement held
/// at, the offset (true minus system), no leap second. `pulse`: the
/// offset only counts modulo a second (a bare PPS); here it is whole.
pub fn sock_sample(at: f64, offset: f64, pulse: bool) -> [u8; 40] {
    const SOCK_MAGIC: i32 = 0x534f_434b;
    let sec = at.floor();
    let usec = ((at - sec) * 1e6).floor().min(999_999.0);
    let mut b = [0u8; 40];
    b[0..8].copy_from_slice(&(sec as i64).to_ne_bytes());
    b[8..16].copy_from_slice(&(usec as i64).to_ne_bytes());
    b[16..24].copy_from_slice(&offset.to_ne_bytes());
    b[24..28].copy_from_slice(&(pulse as i32).to_ne_bytes());
    // leap, padding: 0
    b[36..40].copy_from_slice(&SOCK_MAGIC.to_ne_bytes());
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pps_abi() {
        assert_eq!(std::mem::size_of::<PpsKtime>(), 16);
        assert_eq!(std::mem::size_of::<PpsKinfo>(), 48);
        assert_eq!(std::mem::size_of::<PpsFdata>(), 64);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(PPS_FETCH, 0xC004_70A4);
        #[cfg(target_pointer_width = "64")]
        assert_eq!(PPS_FETCH, 0xC008_70A4);
    }

    #[test]
    fn a_missing_pps_device() {
        assert!(Pps::open("/dev/pps-not-here").is_err());
    }

    #[test]
    fn the_sample_layout() {
        let b = sock_sample(1_800_000_000.25, -0.5, false);
        assert_eq!(
            i64::from_ne_bytes(b[0..8].try_into().unwrap()),
            1_800_000_000
        );
        assert_eq!(i64::from_ne_bytes(b[8..16].try_into().unwrap()), 250_000);
        assert_eq!(f64::from_ne_bytes(b[16..24].try_into().unwrap()), -0.5);
        assert_eq!(i32::from_ne_bytes(b[24..28].try_into().unwrap()), 0);
        assert_eq!(&b[36..40], &0x534f_434bi32.to_ne_bytes());
    }
}
