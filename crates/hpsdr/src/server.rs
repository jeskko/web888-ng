// SPDX-License-Identifier: GPL-3.0-or-later
//! Protocol 1 server loop. Runs on its own thread with a blocking UDP
//! socket; takes sample blocks from the hardware thread over a channel and
//! hands control commands to its [`Host`], so it never touches the radio
//! directly.
//!
//! The host maps receivers to hardware channels (web888d: one lease per
//! receiver while the client streams); a receiver without a channel sends
//! zeros. A client that goes silent for [`CLIENT_TIMEOUT`] is stopped, so
//! it doesn't hold channels. Only 48 kS/s is supported (other speeds are
//! logged and served at 48k); RX blocks at another rate
//! ([`Config::rx_rate`], e.g. 60 kS/s from a channelizer's bins) are
//! resampled to it.
//!
//! HPSDR has no login and UDP source addresses can be forged, so: only
//! addresses the owner allows ([`Server::with_allow`]) are answered at
//! all; C&C data moves the radio only when it comes from the streaming
//! client (a Start makes its sender the client, with the settings that
//! sender sent before it, nobody else's); the attenuator, the whole
//! receiver's front end, only with [`Config::atten`].

use crate::proto::*;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};
use web888_dsp::C32;
use web888_dsp::resample::Resampler;
use web888_radio::{Iq32, RxBlock};

/// The one sample rate served.
pub const RATE: f64 = 48_000.0;

/// A streaming client is stopped after this long without a packet
/// (clients send EP2 data hundreds of times a second while running).
pub const CLIENT_TIMEOUT: Duration = Duration::from_secs(3);

/// Commands for the hw thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Tune {
        rx: usize,
        hz: f64,
    },
    Atten {
        db: f32,
    },
    /// Receivers in use: the client's count while it streams, 0 when it
    /// stops.
    Receivers(usize),
}

/// What the server asks of its owner.
pub trait Host {
    fn control(&mut self, c: Control);
    /// The hardware channel carrying receiver `rx` now (none: zeros).
    fn channel(&mut self, rx: usize) -> Option<usize> {
        Some(rx)
    }
}

/// A closure host: receivers map to channels `0..n` (tests, tools).
impl<F: FnMut(Control)> Host for F {
    fn control(&mut self, c: Control) {
        self(c)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub board: Board,
    /// Receivers offered (<= hardware channels, <= 7).
    pub max_rx: usize,
    /// The RX blocks' sample rate.
    pub rx_rate: f64,
    /// The client may set the attenuator ([`Control::Atten`]).
    pub atten: bool,
}

/// L/M taking `from` to [`RATE`] (both whole Hz), if not 1.
fn ratio(from: f64) -> Option<(usize, usize)> {
    fn gcd(a: usize, b: usize) -> usize {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    let (a, b) = (RATE.round() as usize, from.round() as usize);
    let g = gcd(a, b);
    (a != b && b > 0).then(|| (a / g, b / g))
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub packets_sent: u64,
}

/// Which source addresses are answered.
type Allow = Box<dyn Fn(IpAddr) -> bool + Send>;

pub struct Server {
    sock: UdpSocket,
    cfg: Config,
    allow: Allow,
    /// The client's settings (applied to the host while it streams).
    state: HostState,
    /// Settings sent by an address that isn't streaming (yet): its Start
    /// takes them over; the last such address only.
    pending: Option<(SocketAddr, HostState)>,
    client: Option<SocketAddr>,
    /// Last packet from the client.
    heard: Instant,
    /// Silence that stops a streaming client ([`CLIENT_TIMEOUT`]).
    client_timeout: Duration,
    streaming: bool,
    /// Last `Control::Receivers` reported.
    active: usize,
    ep6: Ep6Builder,
    /// The receivers' resampler (blocks not at 48 kS/s), its output.
    rs: Option<Resampler>,
    rs_in: Vec<C32>,
    rs_out: Vec<C32>,
    pub stats: Stats,
}

impl Server {
    pub fn new(sock: UdpSocket, cfg: Config) -> std::io::Result<Self> {
        sock.set_read_timeout(Some(Duration::from_millis(2)))?;
        Ok(Server {
            sock,
            cfg,
            allow: Box::new(|_| true),
            state: HostState::default(),
            pending: None,
            client: None,
            heard: Instant::now(),
            client_timeout: CLIENT_TIMEOUT,
            streaming: false,
            active: 0,
            ep6: Ep6Builder::new(1),
            rs: None,
            rs_in: Vec::new(),
            rs_out: Vec::new(),
            stats: Stats::default(),
        })
    }

    /// Another client timeout than [`CLIENT_TIMEOUT`] (tests).
    pub fn with_client_timeout(mut self, t: Duration) -> Self {
        self.client_timeout = t;
        self
    }

    /// Answer only sources for which `f` is true (default: all); packets
    /// from others are dropped unanswered, discovery too.
    pub fn with_allow(mut self, f: impl Fn(IpAddr) -> bool + Send + 'static) -> Self {
        self.allow = Box::new(f);
        self
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.sock.local_addr()
    }

    /// Run until `stop` is set.
    pub fn run(
        &mut self,
        blocks: Receiver<Arc<RxBlock>>,
        mut host: impl Host,
        stop: Arc<AtomicBool>,
    ) {
        let mut buf = [0u8; 2048];
        while !stop.load(Ordering::Relaxed) {
            match self.sock.recv_from(&mut buf) {
                Ok((n, from)) => self.on_packet(&buf[..n], from, &mut host),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => eprintln!("hpsdr: recv: {e}"),
            }
            loop {
                match blocks.try_recv() {
                    Ok(b) => self.on_block(&b, &mut host),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            if self.streaming && self.heard.elapsed() > self.client_timeout {
                eprintln!("hpsdr: client {:?} silent, stopped", self.client);
                self.streaming = false;
            }
            self.report(&mut host);
        }
        self.streaming = false;
        self.report(&mut host);
    }

    /// Tell the host when the receivers in use change.
    fn report(&mut self, host: &mut impl Host) {
        let n = if self.streaming {
            self.ep6.nrx().min(self.cfg.max_rx)
        } else {
            0
        };
        if n != self.active {
            self.active = n;
            host.control(Control::Receivers(n));
        }
    }

    fn on_packet(&mut self, pkt: &[u8], from: SocketAddr, host: &mut impl Host) {
        if !(self.allow)(from.ip().to_canonical()) {
            return;
        }
        let is_client = Some(from) == self.client;
        if is_client {
            self.heard = Instant::now();
        }
        match parse(pkt) {
            Some(HostPacket::Discovery) => {
                let r = discovery_reply(&self.cfg.board, self.streaming, self.cfg.max_rx as u8);
                let _ = self.sock.send_to(&r, from);
            }
            Some(HostPacket::StartStop(cmd)) => {
                let on = cmd & 1 != 0;
                if on {
                    // the streaming client starting again keeps its state;
                    // a new one gets what it sent itself, or the defaults
                    if !(is_client && self.streaming) {
                        let st = match self.pending.take() {
                            Some((a, st)) if a == from => st,
                            _ => HostState::default(),
                        };
                        self.adopt(st, host);
                    }
                    self.client = Some(from);
                    self.heard = Instant::now();
                    self.ep6 = Ep6Builder::new(self.state.nrx);
                    self.streaming = true;
                } else if is_client {
                    self.streaming = false;
                }
            }
            Some(HostPacket::Data { cc, .. }) if is_client && self.streaming => {
                for c in cc {
                    let old_nrx = self.state.nrx;
                    let old_speed = self.state.speed;
                    let old_att = self.state.atten_db;
                    for rx in self.state.apply(c) {
                        if rx < self.cfg.max_rx {
                            host.control(Control::Tune {
                                rx,
                                hz: self.state.rx_hz[rx] as f64,
                            });
                        }
                    }
                    if self.state.nrx != old_nrx {
                        self.ep6.set_nrx(self.state.nrx);
                    }
                    if self.state.speed != old_speed && self.state.speed != 0 {
                        eprintln!(
                            "hpsdr: {} S/s requested, only 48000 is supported",
                            self.state.rate()
                        );
                    }
                    if self.state.atten_db != old_att {
                        self.atten(host);
                    }
                }
            }
            // anyone else's settings: kept for its own Start only
            Some(HostPacket::Data { cc, .. }) => {
                let st = match &mut self.pending {
                    Some((a, st)) if *a == from => st,
                    p => &mut p.insert((from, HostState::default())).1,
                };
                for c in cc {
                    st.apply(c);
                }
            }
            None => {}
        }
    }

    /// A new client's settings: the host tuned to them.
    fn adopt(&mut self, st: HostState, host: &mut impl Host) {
        let old_att = self.state.atten_db;
        self.state = st;
        for (rx, &hz) in self.state.rx_hz.iter().enumerate().take(self.cfg.max_rx) {
            if hz != 0 {
                host.control(Control::Tune { rx, hz: hz as f64 });
            }
        }
        if self.state.atten_db != old_att {
            self.atten(host);
        }
    }

    fn atten(&mut self, host: &mut impl Host) {
        if self.cfg.atten {
            host.control(Control::Atten {
                db: self.state.atten_db.unwrap_or(0) as f32,
            });
        }
    }

    fn on_block(&mut self, b: &RxBlock, host: &mut impl Host) {
        if !self.streaming {
            return;
        }
        let Some(to) = self.client else { return };
        let nrx = self.ep6.nrx();
        self.ep6.set_overload(b.overload);
        let map: Vec<Option<usize>> = (0..nrx)
            // the client lays its frames out for the receivers it asked
            // for: those beyond ours are there, silent
            .map(|rx| {
                (rx < self.cfg.max_rx)
                    .then(|| host.channel(rx))
                    .flatten()
                    .filter(|&ch| ch < b.nch)
            })
            .collect();
        let mut out = [Iq32::default(); 8];
        let Some((l, m)) = ratio(self.cfg.rx_rate) else {
            for frame in b.iq.chunks_exact(b.nch) {
                for (o, m) in out.iter_mut().zip(&map) {
                    *o = m.map_or(Iq32::default(), |ch| frame[ch]);
                }
                self.send(&out[..nrx], to);
            }
            return;
        };
        if self.rs.as_ref().is_none_or(|r| r.channels() != nrx) {
            self.rs = Some(Resampler::new(l, m, nrx));
        }
        let rs = self.rs.as_mut().expect("set");
        self.rs_out.clear();
        for frame in b.iq.chunks_exact(b.nch) {
            self.rs_in.clear();
            self.rs_in.extend(map.iter().map(|m| {
                m.map_or(C32::new(0.0, 0.0), |ch| {
                    C32::new(frame[ch].i as f32, frame[ch].q as f32)
                })
            }));
            rs.push(&self.rs_in, &mut self.rs_out);
        }
        let frames = std::mem::take(&mut self.rs_out);
        for f in frames.chunks_exact(nrx) {
            for (o, z) in out.iter_mut().zip(f) {
                *o = Iq32 {
                    i: z.re.round() as i32,
                    q: z.im.round() as i32,
                };
            }
            self.send(&out[..nrx], to);
        }
        self.rs_out = frames;
    }

    /// One frame of the receivers' samples to the client.
    fn send(&mut self, frame: &[Iq32], to: SocketAddr) {
        if let Some(p) = self.ep6.push(frame)
            && self.sock.send_to(&p, to).is_ok()
        {
            self.stats.packets_sent += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::host;

    fn server(atten: bool) -> Server {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let cfg = Config {
            board: Board {
                mac: [2, 0, 0, 0x88, 0x88, 1],
                code_version: 1,
                board_id: 1,
            },
            max_rx: 7,
            rx_rate: RATE,
            atten,
        };
        Server::new(sock, cfg).unwrap()
    }

    /// A loopback address that nothing listens on (replies go nowhere).
    fn addr(n: u8, port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, n], port))
    }

    fn atten_cc(db: u8) -> [u8; 5] {
        [0x0a << 1, 0, 0, 0, 0x20 | db]
    }

    #[test]
    fn sources_not_allowed_get_no_answer() {
        let c = UdpSocket::bind("127.0.0.1:0").unwrap();
        c.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let me = c.local_addr().unwrap();
        let mut got = Vec::new();
        let mut host = |c: Control| got.push(c);
        let mut buf = [0u8; 128];

        let mut s = server(true).with_allow(|ip| !ip.is_loopback());
        s.on_packet(&host::discovery(), me, &mut host);
        assert!(c.recv_from(&mut buf).is_err(), "discovery unanswered");
        s.on_packet(&host::start_stop(1), me, &mut host);
        assert!(!s.streaming && s.client.is_none());

        let mut s = server(true).with_allow(|ip| ip.is_loopback());
        s.on_packet(&host::discovery(), me, &mut host);
        assert_eq!(c.recv_from(&mut buf).unwrap().0, 60);
        assert!(got.is_empty());
    }

    /// A client asking for more receivers than there are gets its own
    /// frame layout, the ones beyond silent; and only ours are taken.
    #[test]
    fn more_receivers_asked_for_than_offered() {
        for max_rx in [2usize, 0] {
            let c = UdpSocket::bind("127.0.0.1:0").unwrap();
            c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let me = c.local_addr().unwrap();
            let mut got = Vec::new();
            let mut s = server(false);
            s.cfg.max_rx = max_rx;
            let cc = [host::cc_config(0, 4), host::cc_rx_freq(0, 7_000_000)];
            s.on_packet(&host::data(0, cc), me, &mut |c| got.push(c));
            s.on_packet(&host::start_stop(1), me, &mut |c| got.push(c));
            s.report(&mut |c| got.push(c));
            let took = got.contains(&Control::Receivers(max_rx));
            assert_eq!(took, max_rx > 0, "{got:?}");
            // channel k carries k + 1 (24-bit)
            let b = RxBlock {
                first_frame: 0,
                nch: 4,
                iq: (0..4 * 500)
                    .map(|n| Iq32 {
                        i: (n % 4 + 1) << 8,
                        q: 0,
                    })
                    .collect(),
                overload: false,
                arrived: 0.0,
            };
            s.on_block(&b, &mut |_| {});
            let mut buf = [0u8; 2048];
            let (n, _) = c.recv_from(&mut buf).unwrap();
            let (_, rx) = decode_ep6(&buf[..n], 4).unwrap();
            let first: Vec<i32> = rx.iter().map(|r| r[0].0).collect();
            for (k, r) in rx.iter().enumerate() {
                assert!(r.iter().all(|s| s.0 == first[k]), "rx{k} steady");
                assert_eq!(first[k] != 0, k < max_rx, "{first:?}");
            }
        }
    }

    #[test]
    fn only_the_streaming_client_moves_the_radio() {
        let mut got = Vec::new();
        let mut s = server(true);
        let (a, b) = (addr(2, 9), addr(3, 9));
        s.on_packet(&host::start_stop(1), a, &mut |c| got.push(c));
        assert!(s.streaming && s.client == Some(a));
        // another address's C&C, also while A streams: not applied
        let cc = [host::cc_config(0, 7), host::cc_rx_freq(0, 14_074_000)];
        s.on_packet(&host::data(0, cc), b, &mut |c| got.push(c));
        s.on_packet(&host::data(1, [atten_cc(31); 2]), b, &mut |c| got.push(c));
        assert!(got.is_empty(), "{got:?}");
        assert_eq!(s.state.nrx, 1);
        // nor its Stop
        s.on_packet(&host::start_stop(0), b, &mut |c| got.push(c));
        assert!(s.streaming);
        // the client's own
        let cc = [host::cc_config(0, 2), host::cc_rx_freq(1, 7_074_000)];
        s.on_packet(&host::data(2, cc), a, &mut |c| got.push(c));
        assert_eq!(
            got,
            [Control::Tune {
                rx: 1,
                hz: 7_074_000.0
            }]
        );
        assert_eq!(s.ep6.nrx(), 2);
        s.on_packet(&host::start_stop(0), a, &mut |c| got.push(c));
        assert!(!s.streaming);
    }

    #[test]
    fn a_start_takes_only_its_own_senders_settings() {
        let mut got = Vec::new();
        let mut s = server(true);
        let (a, b) = (addr(2, 9), addr(3, 9));
        // A asks for seven receivers, then B starts: B gets the defaults
        let cc = [host::cc_config(0, 7), host::cc_rx_freq(0, 14_074_000)];
        s.on_packet(&host::data(0, cc), a, &mut |c| got.push(c));
        s.on_packet(&host::start_stop(1), b, &mut |c| got.push(c));
        assert_eq!(s.ep6.nrx(), 1);
        assert!(got.is_empty(), "{got:?}");
        // B's own settings sent before its Start are taken over
        let mut s = server(true);
        let cc = [host::cc_config(0, 3), host::cc_rx_freq(0, 14_074_000)];
        s.on_packet(&host::data(0, cc), b, &mut |c| got.push(c));
        s.on_packet(&host::start_stop(1), b, &mut |c| got.push(c));
        assert_eq!(s.ep6.nrx(), 3);
        assert_eq!(
            got,
            [Control::Tune {
                rx: 0,
                hz: 14_074_000.0
            }]
        );
        // a later client starts afresh, not with B's
        got.clear();
        s.on_packet(&host::start_stop(1), a, &mut |c| got.push(c));
        assert_eq!(s.ep6.nrx(), 1);
        assert_eq!(s.client, Some(a));
    }

    #[test]
    fn the_attenuator_only_when_allowed() {
        for allowed in [false, true] {
            let mut got = Vec::new();
            let mut s = server(allowed);
            let a = addr(2, 9);
            s.on_packet(&host::start_stop(1), a, &mut |c| got.push(c));
            s.on_packet(&host::data(0, [atten_cc(20); 2]), a, &mut |c| got.push(c));
            let want = if allowed {
                vec![Control::Atten { db: 20.0 }]
            } else {
                vec![]
            };
            assert_eq!(got, want);
        }
    }
}
