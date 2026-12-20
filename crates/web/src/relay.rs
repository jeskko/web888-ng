// SPDX-License-Identifier: GPL-3.0-or-later
//! The relay (`/ws/relay?to=HOST[:PORT]`): this receiver opens another
//! web888 receiver's `/ws` for a page it served and passes the messages
//! both ways unchanged (`doc/m9-tdoa.md` §3). A page can't open another
//! receiver's session itself: that receiver refuses pages from other
//! sites (`[web] allowed_origins`), and a page served over HTTPS can't
//! open plain `ws:`. web888d, as a program, sends no Origin.
//!
//! * Only the receiver's own pages (the Origin check of `/ws`) and only
//!   listeners (the listener password) may use it; `[web] relay` turns it
//!   off.
//! * Only `ws://HOST:PORT/ws` (8073 when no port is given): no other
//!   path, scheme or user part.
//! * Addresses on this receiver's own networks (loopback, private,
//!   link-local, unique local) only for clients on such networks
//!   themselves, or admins: a visitor from the Internet can't reach the
//!   owner's LAN through it. Loopback, multicast and unspecified never.
//! * At most [`MAX_PER_CLIENT`] relays per client address and
//!   [`MAX_TOTAL`] in all; each ends with either side.

use crate::{Shared, admin, origin_ok, ws_send, ws_upgrade};
use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::{self as tg, protocol::frame::coding::CloseCode};

/// Relays per client address.
pub const MAX_PER_CLIENT: usize = 4;
/// Relays at a time on this receiver.
pub const MAX_TOTAL: usize = 8;
/// The other receiver's port when none is given.
const DEFAULT_PORT: u16 = 8073;
/// The largest message from the other receiver (its spots list can be
/// hundreds of kB); the page's own messages keep `/ws`'s limit.
const REMOTE_MAX_MESSAGE: usize = 4 << 20;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub fn routes() -> Router<Arc<Shared>> {
    Router::new().route("/ws/relay", get(relay))
}

#[derive(Deserialize)]
struct Q {
    to: String,
}

/// The relays open, per client address.
static OPEN: Mutex<Option<HashMap<IpAddr, usize>>> = Mutex::new(None);

/// One relay's place, given back when dropped.
struct Slot(IpAddr);

impl Slot {
    fn take(ip: IpAddr) -> Option<Slot> {
        let mut g = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        let m = g.get_or_insert_with(HashMap::new);
        let total: usize = m.values().sum();
        let mine = m.get(&ip).copied().unwrap_or(0);
        if total >= MAX_TOTAL || mine >= MAX_PER_CLIENT {
            return None;
        }
        m.insert(ip, mine + 1);
        Some(Slot(ip))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut g = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = g.as_mut()
            && let Some(n) = m.get_mut(&self.0)
        {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.0);
            }
        }
    }
}

/// `HOST[:PORT]` (an IPv6 address in brackets) as host and port; None for
/// anything else (a path, a user part, a scheme, spaces).
pub fn parse_target(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    if s.is_empty() || s.len() > 253 + 6 {
        return None;
    }
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']');
    if !s.chars().all(ok) {
        return None;
    }
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (h, after) = rest.split_once(']')?;
        h.parse::<std::net::Ipv6Addr>().ok()?;
        let port = match after {
            "" => DEFAULT_PORT,
            p => p.strip_prefix(':')?.parse().ok()?,
        };
        (format!("[{h}]"), port)
    } else {
        match s.split_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().ok()?),
            None => (s.to_string(), DEFAULT_PORT),
        }
    };
    if host.is_empty() || port == 0 || host.contains(':') && !host.starts_with('[') {
        return None;
    }
    Some((host, port))
}

/// An address of the receiver's own kind of network: private, link-local,
/// unique local (and CGNAT, often a VPN's).
pub fn local_net(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            a.is_private() || a.is_link_local() || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Never a relay's target.
pub fn forbidden(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(a) => a.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || matches!(ip, IpAddr::V4(a) if a.is_broadcast())
}

async fn relay(
    up: WebSocketUpgrade,
    State(sh): State<Arc<Shared>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<Q>,
    headers: HeaderMap,
) -> Response {
    let (enabled, allowed) = {
        let c = sh.live.borrow();
        (c.web.relay, c.web.allowed_origins.clone())
    };
    if !enabled {
        return (StatusCode::FORBIDDEN, "the relay is off on this receiver").into_response();
    }
    if !origin_ok(&headers, &allowed) {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    if !admin::may_listen(&sh, &headers) {
        return (StatusCode::UNAUTHORIZED, "login required").into_response();
    }
    let Some((host, port)) = parse_target(&q.to) else {
        return (StatusCode::BAD_REQUEST, "to: HOST or HOST:PORT").into_response();
    };
    let lookup = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio::net::lookup_host((host.trim_matches(['[', ']']), port)),
    )
    .await;
    let addrs: Vec<SocketAddr> = match lookup {
        Ok(Ok(a)) => a.collect(),
        _ => return (StatusCode::BAD_GATEWAY, "no such host").into_response(),
    };
    let admin = admin::role(&sh, &headers).is_some_and(|r| r >= crate::auth::Role::Admin);
    let client_local = local_net(peer.ip()) || peer.ip().is_loopback();
    // every address the name gives must pass: no choosing a good one for
    // the check and a bad one for the connection
    if addrs.is_empty()
        || addrs
            .iter()
            .any(|a| forbidden(a.ip()) || (local_net(a.ip()) && !client_local && !admin))
    {
        return (StatusCode::FORBIDDEN, "that address can't be relayed to").into_response();
    }
    let Some(slot) = Slot::take(peer.ip()) else {
        return (StatusCode::TOO_MANY_REQUESTS, "too many relays").into_response();
    };
    // connect to the address checked, with the name as Host
    let addr = addrs[0];
    let url = format!("ws://{host}:{port}/ws");
    let remote = async {
        let tcp = tokio::net::TcpStream::connect(addr).await.ok()?;
        let _ = tcp.set_nodelay(true);
        let cfg = tg::protocol::WebSocketConfig::default()
            .max_message_size(Some(REMOTE_MAX_MESSAGE))
            .max_frame_size(Some(REMOTE_MAX_MESSAGE));
        tokio_tungstenite::client_async_with_config(url.as_str(), tcp, Some(cfg))
            .await
            .ok()
    };
    let Ok(Some((remote, _))) = tokio::time::timeout(CONNECT_TIMEOUT, remote).await else {
        return (StatusCode::BAD_GATEWAY, "the receiver doesn't answer").into_response();
    };
    ws_upgrade(up)
        .on_upgrade(move |ws| async move {
            pipe(ws, remote).await;
            drop(slot);
        })
        .into_response()
}

fn to_remote(m: Message) -> Option<tg::Message> {
    Some(match m {
        Message::Text(t) => tg::Message::text(t.as_str()),
        Message::Binary(b) => tg::Message::binary(b),
        Message::Ping(b) => tg::Message::Ping(b),
        Message::Pong(b) => tg::Message::Pong(b),
        Message::Close(c) => tg::Message::Close(c.map(|c| tg::protocol::CloseFrame {
            code: CloseCode::from(c.code),
            reason: c.reason.as_str().into(),
        })),
    })
}

fn to_client(m: tg::Message) -> Option<Message> {
    Some(match m {
        tg::Message::Text(t) => Message::Text(t.as_str().into()),
        tg::Message::Binary(b) => Message::Binary(b),
        tg::Message::Ping(b) => Message::Ping(b),
        tg::Message::Pong(b) => Message::Pong(b),
        tg::Message::Close(c) => Message::Close(c.map(|c| CloseFrame {
            code: c.code.into(),
            reason: c.reason.as_str().into(),
        })),
        tg::Message::Frame(_) => return None,
    })
}

/// Messages both ways until either side closes; the remote's close code
/// (busy, a limit) reaches the page.
async fn pipe(
    mut ws: WebSocket,
    mut remote: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
) {
    loop {
        tokio::select! {
            m = ws.recv() => {
                let Some(Ok(m)) = m else { break };
                let close = matches!(m, Message::Close(_));
                if let Some(m) = to_remote(m)
                    && tokio::time::timeout(crate::SEND_TIMEOUT, remote.send(m)).await.map_or(true, |r| r.is_err())
                {
                    break;
                }
                if close {
                    break;
                }
            }
            m = remote.next() => {
                let Some(Ok(m)) = m else { break };
                let close = matches!(m, tg::Message::Close(_));
                if let Some(m) = to_client(m)
                    && !ws_send(&mut ws, m).await
                {
                    break;
                }
                if close {
                    return;
                }
            }
        }
    }
    let _ = remote.close(None).await;
    let _ = ws.send(Message::Close(None)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets() {
        assert_eq!(
            parse_target("sdr.example.org"),
            Some(("sdr.example.org".into(), 8073))
        );
        assert_eq!(
            parse_target("10.0.0.2:8080"),
            Some(("10.0.0.2".into(), 8080))
        );
        assert_eq!(
            parse_target("[2001:db8::1]:9000"),
            Some(("[2001:db8::1]".into(), 9000))
        );
        assert_eq!(
            parse_target("[2001:db8::1]"),
            Some(("[2001:db8::1]".into(), 8073))
        );
        for bad in [
            "",
            "a/b",
            "user@host",
            "http://x",
            "x:0",
            "x:99999",
            "2001:db8::1",
            "a b",
            "[nope]:1",
        ] {
            assert_eq!(parse_target(bad), None, "{bad}");
        }
    }

    #[test]
    fn nets() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(
            local_net(ip("192.168.1.2"))
                && local_net(ip("10.1.2.3"))
                && local_net(ip("172.20.1.2"))
        );
        assert!(
            local_net(ip("100.64.0.1")) && local_net(ip("fd00::1")) && local_net(ip("fe80::1"))
        );
        assert!(!local_net(ip("62.197.223.84")) && !local_net(ip("2001:db8::1")));
        assert!(
            forbidden(ip("127.0.0.1")) && forbidden(ip("::1")) && forbidden(ip("::ffff:127.0.0.1"))
        );
        assert!(
            forbidden(ip("0.0.0.0")) && forbidden(ip("224.0.0.1")) && !forbidden(ip("192.0.2.1"))
        );
    }

    #[test]
    fn slots() {
        let ip: IpAddr = "198.51.100.7".parse().unwrap();
        let held: Vec<_> = (0..MAX_PER_CLIENT)
            .map(|_| Slot::take(ip).unwrap())
            .collect();
        assert!(Slot::take(ip).is_none());
        drop(held);
        assert!(Slot::take(ip).is_some());
    }
}
