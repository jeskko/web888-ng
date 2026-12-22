// SPDX-License-Identifier: GPL-3.0-or-later
//! The skimmers' log to a syslog receiver (`doc/m4-skimmers.md` §6.6):
//! the spots, band and upload events it is configured for. RFC 5424
//! or RFC 3164 messages, over UDP (one per datagram) or TCP (RFC 6587
//! octet counting, reconnecting). Messages that can't go are dropped.

use crate::Spot;
use crate::events::{self, Event, Level};
use std::io::Write;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};
use web888_config::{Syslog, SyslogFormat, SyslogTransport};

const APP: &str = "web888d";
/// Wait before trying a TCP receiver again.
const RECONNECT: Duration = Duration::from_secs(10);

pub fn facility(name: &str) -> Option<u8> {
    const NAMES: [&str; 24] = [
        "kern",
        "user",
        "mail",
        "daemon",
        "auth",
        "syslog",
        "lpr",
        "news",
        "uucp",
        "cron",
        "authpriv",
        "ftp",
        "ntp",
        "security",
        "console",
        "solaris-cron",
        "local0",
        "local1",
        "local2",
        "local3",
        "local4",
        "local5",
        "local6",
        "local7",
    ];
    NAMES
        .iter()
        .position(|n| n.eq_ignore_ascii_case(name))
        .map(|p| p as u8)
}

fn severity(l: Level) -> u8 {
    match l {
        Level::Warning => 4,
        Level::Notice => 5,
        Level::Info => 6,
    }
}

/// One syslog message.
#[allow(clippy::too_many_arguments)]
pub fn format(
    fmt: SyslogFormat,
    facility: u8,
    level: Level,
    time: f64,
    host: &str,
    pid: u32,
    msgid: &str,
    text: &str,
) -> String {
    let pri = facility as u32 * 8 + severity(level) as u32;
    let u = crate::utc::utc(time);
    match fmt {
        SyslogFormat::Rfc5424 => format!(
            "<{pri}>1 {:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z {host} {APP} {pid} {msgid} - {text}",
            u.year, u.month, u.day, u.hour, u.min, u.sec, u.ms
        ),
        SyslogFormat::Rfc3164 => {
            const MON: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            format!(
                "<{pri}>{} {:>2} {:02}:{:02}:{:02} {host} {APP}[{pid}]: {msgid}: {text}",
                MON[(u.month - 1) as usize],
                u.day,
                u.hour,
                u.min,
                u.sec
            )
        }
    }
}

enum Link {
    Udp {
        sock: UdpSocket,
        addr: SocketAddr,
        server: String,
        /// When the name was last looked up.
        looked_up: Instant,
    },
    Tcp {
        conn: Option<TcpStream>,
        server: String,
        retry_at: Option<Instant>,
    },
}

/// How often a UDP server's name is looked up again (datagrams to an
/// address it has left go nowhere, without an error).
const LOOK_UP: Duration = Duration::from_secs(600);

fn resolve(server: &str) -> std::io::Result<SocketAddr> {
    let with_port = if server
        .rsplit_once(':')
        .is_some_and(|(_, p)| p.parse::<u16>().is_ok())
        && !server.ends_with(']')
    {
        server.to_string()
    } else {
        format!("{server}:514")
    };
    with_port
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other(format!("{server}: no address")))
}

fn udp_socket(addr: &SocketAddr) -> std::io::Result<UdpSocket> {
    UdpSocket::bind(if addr.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
}

impl Link {
    fn open(c: &Syslog) -> std::io::Result<Link> {
        let addr = resolve(&c.server)?;
        Ok(match c.transport {
            SyslogTransport::Udp => Link::Udp {
                sock: udp_socket(&addr)?,
                addr,
                server: c.server.clone(),
                looked_up: Instant::now(),
            },
            SyslogTransport::Tcp => Link::Tcp {
                conn: None,
                server: c.server.clone(),
                retry_at: None,
            },
        })
    }

    /// Follow the server's name to another address (UDP; TCP looks it up
    /// at each connection). A failed look-up keeps the old one.
    fn look_up(&mut self) {
        if let Link::Udp {
            sock,
            addr,
            server,
            looked_up,
        } = self
        {
            *looked_up = Instant::now();
            if let Ok(a) = resolve(server)
                && a != *addr
                && let Ok(s) = udp_socket(&a)
            {
                (*sock, *addr) = (s, a);
            }
        }
    }

    /// False if it didn't go.
    fn send(&mut self, msg: &str) -> bool {
        let st = &crate::sink::SYSLOG;
        if matches!(self, Link::Udp { looked_up, .. } if looked_up.elapsed() >= LOOK_UP) {
            self.look_up();
        }
        match self {
            Link::Udp {
                sock,
                addr,
                looked_up,
                ..
            } => {
                let ok = sock.send_to(msg.as_bytes(), *addr).is_ok();
                if !ok {
                    st.count(&st.errors, 1);
                    if looked_up.elapsed() >= RECONNECT {
                        self.look_up();
                    }
                }
                ok
            }
            Link::Tcp {
                conn,
                server,
                retry_at,
            } => {
                if conn.is_none() && retry_at.is_none_or(|t| Instant::now() >= t) {
                    match resolve(server)
                        .and_then(|a| TcpStream::connect_timeout(&a, Duration::from_secs(5)))
                    {
                        Ok(s) => {
                            s.set_write_timeout(Some(Duration::from_secs(5))).ok();
                            *conn = Some(s);
                        }
                        Err(_) => {
                            st.count(&st.errors, 1);
                            *retry_at = Some(Instant::now() + RECONNECT);
                        }
                    }
                }
                let Some(s) = conn else { return false };
                let framed = format!("{} {msg}", msg.len());
                if s.write_all(framed.as_bytes()).is_err() {
                    st.count(&st.errors, 1);
                    *conn = None;
                    *retry_at = Some(Instant::now() + RECONNECT);
                    return false;
                }
                true
            }
        }
    }
}

/// Send the skimmers' log to `config().server` while it is set.
pub fn spawn(
    bus: Arc<crate::SpotBus>,
    config: impl Fn() -> Syslog + Send + 'static,
) -> std::io::Result<()> {
    let mut spots = bus.subscribe();
    let mut evs = events::subscribe();
    let pid = std::process::id();
    std::thread::Builder::new()
        .name("syslog".into())
        .spawn(move || {
            let mut link: Option<(Syslog, Link)> = None;
            // a server that wasn't found, and when to try it again
            let mut failed: Option<(Syslog, Instant)> = None;
            let mut warned = String::new();
            loop {
                let c = config();
                if c.server.is_empty() {
                    link = None;
                    failed = None;
                } else if link.as_ref().is_none_or(|(l, _)| *l != c)
                    && failed
                        .as_ref()
                        .is_none_or(|(f, at)| *f != c || Instant::now() >= *at)
                {
                    link = match Link::open(&c) {
                        Ok(l) => Some((c.clone(), l)),
                        Err(e) => {
                            crate::sink::SYSLOG.count(&crate::sink::SYSLOG.errors, 1);
                            let w = format!("syslog: {}: {e}", c.server);
                            if w != warned {
                                eprintln!("{w}");
                                warned = w;
                            }
                            failed = Some((c.clone(), Instant::now() + RECONNECT));
                            None
                        }
                    };
                }
                let host = if c.hostname.is_empty() {
                    events::hostname()
                } else {
                    c.hostname.clone()
                };
                let fac = facility(&c.facility).unwrap_or(16);
                let mut out: Vec<String> = vec![];
                loop {
                    use tokio::sync::broadcast::error::TryRecvError;
                    match evs.try_recv() {
                        Ok(e) if events::wants(&c.events, &c.modes, e.kind(), None) => {
                            let e: &Event = &e;
                            out.push(format(
                                c.format, fac, e.level, e.time, &host, pid, e.source, &e.text,
                            ));
                        }
                        Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                        Err(_) => break,
                    }
                }
                loop {
                    use tokio::sync::broadcast::error::TryRecvError;
                    match spots.try_recv() {
                        Ok(s)
                            if events::wants(
                                &c.events,
                                &c.modes,
                                web888_config::LogEvent::Spot,
                                Some(s.mode),
                            ) =>
                        {
                            let s: &Spot = &s;
                            out.push(format(
                                c.format,
                                fac,
                                Level::Info,
                                crate::unix_now(),
                                &host,
                                pid,
                                "spot",
                                &s.log_line(),
                            ));
                        }
                        Ok(_) | Err(TryRecvError::Lagged(_)) => {}
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Closed) => return,
                    }
                }
                let st = &crate::sink::SYSLOG;
                let sent = match &mut link {
                    Some((_, l)) => out.iter().filter(|m| l.send(m)).count(),
                    None => 0,
                };
                st.count(&st.sent, sent);
                st.count(&st.dropped, out.len() - sent);
                st.state(
                    !c.server.is_empty(),
                    match &link {
                        Some((_, Link::Tcp { conn, .. })) => conn.is_some(),
                        Some((_, Link::Udp { .. })) => true,
                        None => false,
                    },
                );
                std::thread::sleep(Duration::from_millis(250));
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let t = 1_792_789_905.25;
        assert_eq!(
            format(
                SyslogFormat::Rfc5424,
                16,
                Level::Info,
                t,
                "rx",
                42,
                "spot",
                "FT8 x"
            ),
            "<134>1 2026-10-23T21:11:45.250Z rx web888d 42 spot - FT8 x"
        );
        assert_eq!(
            format(
                SyslogFormat::Rfc3164,
                16,
                Level::Warning,
                t,
                "rx",
                42,
                "wsprnet",
                "down"
            ),
            "<132>Oct 23 21:11:45 rx web888d[42]: wsprnet: down"
        );
        assert_eq!(facility("local7"), Some(23));
        assert_eq!(facility("daemon"), Some(3));
        assert_eq!(facility("nope"), None);
    }

    #[test]
    fn sends_spots_and_events_over_udp() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let addr = rx.local_addr().unwrap().to_string();
        let bus = crate::SpotBus::new(10);
        spawn(bus.clone(), move || Syslog {
            server: addr.clone(),
            hostname: "rx".into(),
            ..Default::default()
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(400));
        events::emit(Level::Notice, "skim", "start ft8 7074.0 khz");
        bus.publish(Spot {
            time: 1_792_789_905.0,
            mode: "FT8",
            dial_hz: 7_074_000.0,
            freq_hz: 7_075_234.0,
            snr_db: -12.0,
            dt_s: 0.1,
            message: "CQ K1ABC FN42".into(),
            sender: Some("K1ABC".into()),
            grid: Some("FN42".into()),
            drift: None,
            dbm: None,
            live: true,
            uncertain: false,
        });
        // the event bus is the process's: other tests' events come too
        let event = |m: &String| {
            m.starts_with("<133>1 ")
                && m.contains(" rx web888d ")
                && m.ends_with(" skim - start ft8 7074.0 khz")
        };
        let spot =
            |m: &String| m.contains(" spot - FT8 7074.0 kHz 211145 -12  0.1 1234 CQ K1ABC FN42");
        let mut got = vec![];
        let mut buf = [0u8; 2048];
        while !(got.iter().any(event) && got.iter().any(spot)) {
            let n = rx.recv(&mut buf).unwrap_or_else(|e| panic!("{e}: {got:?}"));
            got.push(String::from_utf8_lossy(&buf[..n]).to_string());
        }
    }

    #[test]
    fn addresses() {
        assert_eq!(resolve("127.0.0.1").unwrap().port(), 514);
        assert_eq!(resolve("127.0.0.1:1514").unwrap().port(), 1514);
        assert_eq!(resolve("[::1]:1514").unwrap().port(), 1514);
    }

    /// The server's name led elsewhere when the link was made.
    #[test]
    fn a_moved_udp_server_is_found_again() {
        let there = UdpSocket::bind("127.0.0.1:0").unwrap();
        there
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut l = Link::open(&Syslog {
            server: there.local_addr().unwrap().to_string(),
            transport: SyslogTransport::Udp,
            ..Default::default()
        })
        .unwrap();
        let old = UdpSocket::bind("127.0.0.1:0").unwrap();
        if let Link::Udp { addr, .. } = &mut l {
            *addr = old.local_addr().unwrap();
        }
        assert!(l.send("before"));
        let Some(long_ago) = Instant::now().checked_sub(LOOK_UP) else {
            return; // (the machine started less than that ago)
        };
        if let Link::Udp { looked_up, .. } = &mut l {
            *looked_up = long_ago;
        }
        assert!(l.send("after"));
        let mut buf = [0u8; 64];
        let n = there.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"after");
    }
}
