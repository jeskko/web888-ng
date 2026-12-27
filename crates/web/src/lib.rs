// SPDX-License-Identifier: GPL-3.0-or-later
//! web888d's web server (`doc/m2-web-ui.md`): the UI's static files, the
//! WebSocket session (`/ws`), `/api/status`, logins and the admin API
//! (`admin`), over HTTPS and plain HTTP on one port (a TLS ClientHello is
//! told apart by its first byte).

pub mod admin;
pub mod auth;
pub mod backup;
mod big;
pub mod binview;
pub mod bootloader;
pub mod chance;
pub mod clockview;
pub mod codec;
pub mod dxspots;
pub mod extclk;
pub mod freedvrep;
pub mod gpschrony;
pub mod gpswatch;
pub mod info;
pub mod kiwi;
pub mod logs;
pub mod markers;
pub mod metrics;
pub mod netlogd;
pub mod ntpserve;
pub mod ovl;
pub mod prop;
pub mod proto;
pub mod safe;
pub mod session;
pub mod spacewx;
pub mod sysstat;
pub mod tcmon;
pub mod timesync;
pub mod tls;
pub mod update;
pub mod users;
pub mod webcheck;
pub mod wfpack;
pub mod wfsvc;
pub mod wideaudio;
pub mod wideiq;
pub mod workers;

use axum::Router;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{ConnectInfo, State, WebSocketUpgrade};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::{Html, IntoResponse, Json, Response};
use axum::routing::get;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use hyper_util::service::TowerToHyperService;
use session::Shared;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tower::ServiceExt;
use tower_http::compression::CompressionLayer;
use tower_http::services::ServeDir;
use tower_http::set_header::SetResponseHeaderLayer;

pub use tls::Tls;

/// Request extension: the connection is TLS (cookies get `Secure`).
#[derive(Clone, Copy, Debug)]
pub struct IsTls(pub bool);

const NO_UI: &str = "<!doctype html><title>web888d</title>\
<p>web888d is running, but its web UI files are not installed \
(<code>--ui-dir</code>). The WebSocket API is at <code>/ws</code>.";

/// The Content-Security-Policy of every answer: the UI's own scripts
/// (and WebAssembly: the decoders, Opus, noise reduction), its own
/// workers and worklet, styles from its style sheet (Preact sets element
/// styles through the CSSOM, which `style-src` doesn't cover), the
/// `data:` favicon, its own WebSocket. Nothing from other origins.
pub const CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
style-src 'self'; img-src 'self' data:; media-src 'self'; connect-src 'self' ws: wss:; \
worker-src 'self'; object-src 'none'; frame-ancestors 'self'; base-uri 'self'; \
form-action 'self'";

/// Headers every answer carries (unless the handler set its own).
const SECURITY_HEADERS: [(HeaderName, &str); 4] = [
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::REFERRER_POLICY, "no-referrer"),
    (header::X_FRAME_OPTIONS, "SAMEORIGIN"),
    (header::CONTENT_SECURITY_POLICY, CSP),
];

pub fn router(shared: Arc<Shared>, ui_dir: PathBuf) -> Router {
    let ui = ServeDir::new(&ui_dir).fallback(get(|| async { Html(NO_UI) }));
    let proxied = axum::middleware::from_fn_with_state(shared.clone(), client_addr);
    let same_origin = axum::middleware::from_fn_with_state(shared.clone(), same_origin);
    let r = Router::new()
        .route("/ws", get(ws))
        .route("/api/status", get(status))
        .route("/api/version", get(version))
        .route("/api/openapi.json", get(openapi))
        .route("/api/spots", get(spots))
        .merge(admin::routes())
        .merge(markers::routes())
        .merge(info::routes())
        .merge(prop::routes())
        .merge(freedvrep::routes())
        .merge(ovl::routes())
        .merge(kiwi::routes())
        .merge(update::routes())
        .merge(logs::routes())
        .merge(backup::routes())
        .merge(bootloader::routes())
        .merge(safe::routes())
        .fallback_service(ui)
        .layer(same_origin);
    let r = SECURITY_HEADERS.into_iter().fold(r, |r, (name, value)| {
        r.layer(SetResponseHeaderLayer::if_not_present(
            name,
            HeaderValue::from_static(value),
        ))
    });
    // revalidate every load (cheap with ETags): a new UI build is
    // picked up at once, never mixed with cached old files
    r.layer(SetResponseHeaderLayer::if_not_present(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    ))
    .layer(CompressionLayer::new())
    .layer(proxied)
    .with_state(shared)
}

/// The request came through a trusted proxy (its forwarded headers count).
#[derive(Clone, Copy, Debug)]
struct Proxied;

/// Cross-site request forgery: a request that changes something
/// (`/api/`, not GET/HEAD/OPTIONS) and is authenticated by the login
/// cookie must come from the receiver's own pages. SameSite=Strict keeps
/// other sites' pages out, not a sibling subdomain's or another port's
/// on the same host (cookies aren't port-scoped), and requests without a
/// body need no CORS preflight. Programs with a Bearer token, and
/// requests without the cookie, aren't affected.
async fn same_origin(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let m = req.method();
    if m == Method::GET || m == Method::HEAD || m == Method::OPTIONS {
        return next.run(req).await;
    }
    let h = req.headers();
    let bearer = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().starts_with("Bearer "));
    if !req.uri().path().starts_with("/api/") || auth::cookie(h).is_none() || bearer {
        return next.run(req).await;
    }
    let tls = req.extensions().get::<IsTls>().is_some_and(|t| t.0);
    let proxied = req.extensions().get::<Proxied>().is_some();
    if !same_origin_ok(h, tls, proxied) {
        return admin::error(StatusCode::FORBIDDEN, "cross-origin request refused");
    }
    next.run(req).await
}

/// Whether a cookie-authenticated request's `Sec-Fetch-Site` and
/// `Origin` say it comes from the receiver's own pages: the same host
/// and port as the request's Host (from a trusted proxy: its
/// X-Forwarded-Host, else the Host it passed on). Neither header (older
/// browsers, programs): allowed.
pub fn same_origin_ok(h: &HeaderMap, tls: bool, proxied: bool) -> bool {
    if let Some(site) = h.get("sec-fetch-site") {
        let site = site.to_str().unwrap_or("").trim();
        if !site.eq_ignore_ascii_case("same-origin") && !site.eq_ignore_ascii_case("none") {
            return false;
        }
    }
    let Some(origin) = h.get(header::ORIGIN) else {
        return true;
    };
    let Some((scheme, ohost)) = origin
        .to_str()
        .ok()
        .and_then(|o| o.trim().split_once("://"))
    else {
        return false; // "null" and the like
    };
    let default_port = |scheme: &str| match scheme.to_ascii_lowercase().as_str() {
        "https" | "wss" => Some(443),
        "http" | "ws" => Some(80),
        _ => None,
    };
    let Some((oname, oport)) = host_port(ohost.trim_end_matches('/')) else {
        return false;
    };
    let Some(oport) = oport.or(default_port(scheme)) else {
        return false;
    };
    // the host the browser asked for: a trusted proxy's forwarded one
    // (its last, the proxy's own), else the Host header
    let forwarded = proxied
        .then(|| {
            h.get_all("x-forwarded-host")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .next_back()
        })
        .flatten();
    let Some(host) = forwarded.or_else(|| h.get(header::HOST).and_then(|v| v.to_str().ok())) else {
        return false;
    };
    let Some((name, port)) = host_port(host.trim()) else {
        return false;
    };
    if !name.eq_ignore_ascii_case(oname) {
        return false;
    }
    // the scheme the client used: a trusted proxy's X-Forwarded-Proto
    // (its last), else ours
    let fproto = proxied
        .then(|| {
            h.get_all("x-forwarded-proto")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .next_back()
                .map(str::trim)
        })
        .flatten();
    match port {
        Some(p) => p == oport,
        // no port: the scheme's, as the client saw it
        None => match fproto {
            Some(s) => default_port(s) == Some(oport),
            // behind a proxy that doesn't say: either default port
            None if proxied => matches!(oport, 80 | 443),
            None => oport == if tls { 443 } else { 80 },
        },
    }
}

/// "host", "host:port", "[v6]" or "[v6]:port": the name and the port.
fn host_port(s: &str) -> Option<(&str, Option<u16>)> {
    if let Some(rest) = s.strip_prefix('[') {
        let (name, after) = rest.split_once(']')?;
        return match after.strip_prefix(':') {
            Some(p) => Some((name, Some(p.parse().ok()?))),
            None if after.is_empty() => Some((name, None)),
            None => None,
        };
    }
    match s.rsplit_once(':') {
        Some((name, p)) if !name.contains(':') => Some((name, Some(p.parse().ok()?))),
        Some(_) => Some((s, None)), // a bare IPv6 address
        None => Some((s, None)),
    }
}

/// Behind a trusted reverse proxy, the client's address and scheme from
/// X-Forwarded-For / X-Forwarded-Proto replace the proxy's, so per-IP
/// limits, login rate limits and the session list see the real client.
async fn client_addr(
    State(sh): State<Arc<Shared>>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0);
    if let Some(peer) = peer {
        let trusted = sh.live.borrow().web.trusted_proxies.clone();
        if trusted.iter().any(|n| n.contains(peer.ip())) {
            req.extensions_mut().insert(Proxied);
            let h = req.headers();
            let client = forwarded_client(h, &trusted);
            let https = h
                .get_all("x-forwarded-proto")
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|v| v.split(','))
                .last()
                .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"));
            if let Some(ip) = client {
                req.extensions_mut()
                    .insert(ConnectInfo(SocketAddr::new(ip, peer.port())));
            }
            if https {
                req.extensions_mut().insert(IsTls(true));
            }
        }
    }
    next.run(req).await
}

/// The client in X-Forwarded-For: the rightmost address that isn't a
/// trusted proxy (addresses left of it could be made up by the client).
/// None if the header is missing or holds something that isn't an
/// address where the client should be.
pub fn forwarded_client(
    h: &HeaderMap,
    trusted: &[web888_config::IpNet],
) -> Option<std::net::IpAddr> {
    let hops: Vec<&str> = h
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut last = None;
    for hop in hops.iter().rev() {
        let ip = parse_hop(hop)?;
        if !trusted.iter().any(|n| n.contains(ip)) {
            return Some(ip);
        }
        last = Some(ip);
    }
    // every hop was a trusted proxy: the leftmost is as far as we know
    last
}

/// "192.0.2.1", "192.0.2.1:1234", "2001:db8::1" or "[2001:db8::1]:1234".
fn parse_hop(s: &str) -> Option<std::net::IpAddr> {
    if let Ok(ip) = s.parse::<std::net::IpAddr>() {
        return Some(ip.to_canonical());
    }
    s.parse::<SocketAddr>().ok().map(|a| a.ip().to_canonical())
}

/// Bytes a WebSocket reads at a time. tungstenite zero-fills this much
/// before every read attempt (128 KiB by default: 2 % of the unit's CPU
/// with 8 listeners); clients send small messages, longer ones take more
/// reads.
pub(crate) const WS_READ_BUFFER: usize = 4096;

/// The largest WebSocket message (and frame) a client may send. Clients
/// send small JSON messages or short Kiwi `SET` lines (a few hundred
/// bytes); tungstenite's own limit (64 MiB) let one socket hold that much
/// memory.
pub(crate) const WS_MAX_MESSAGE: usize = 64 * 1024;

/// A WebSocket upgrade with web888d's buffer and size limits.
pub(crate) fn ws_upgrade(up: WebSocketUpgrade) -> WebSocketUpgrade {
    up.read_buffer_size(WS_READ_BUFFER)
        .max_message_size(WS_MAX_MESSAGE)
        .max_frame_size(WS_MAX_MESSAGE)
}

/// How long one message to a client may take to go out. A client that
/// stops reading (its TCP window shut) would otherwise hold the send, and
/// with it its session's receiver, past every limit, kick and ban.
pub(crate) const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// Send a message within [`SEND_TIMEOUT`]; false: the client is gone or
/// too slow, end the session.
pub(crate) async fn ws_send(ws: &mut WebSocket, m: Message) -> bool {
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, ws.send(m)).await,
        Ok(Ok(()))
    )
}

/// [`ws_send`], ended early by a kick (false; see [`or_kick`]).
pub(crate) async fn ws_send_or_kick(
    ws: &mut WebSocket,
    m: Message,
    kick: &tokio::sync::Notify,
) -> bool {
    or_kick(ws_send(ws, m), kick).await
}

/// `send`'s answer, or false at a kick, which stays to be seen: the
/// session tells its client why before it ends.
async fn or_kick(send: impl Future<Output = bool>, kick: &tokio::sync::Notify) -> bool {
    tokio::select! {
        ok = send => ok,
        _ = kick.notified() => {
            kick.notify_one();
            false
        }
    }
}

/// Send `first` and the frames waiting behind it in `rx`, in one write (a
/// filter block makes three audio frames at once: one packet to send and
/// have acknowledged instead of three), as [`ws_send_or_kick`].
pub(crate) async fn ws_send_frames(
    ws: &mut WebSocket,
    first: Vec<u8>,
    rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>,
    kick: &tokio::sync::Notify,
) -> bool {
    use futures_util::SinkExt;
    let all = async {
        ws.feed(Message::Binary(first.into())).await?;
        for _ in 0..rx.len() {
            let Ok(f) = rx.try_recv() else { break };
            ws.feed(Message::Binary(f.into())).await?;
        }
        ws.flush().await
    };
    let sent = async { matches!(tokio::time::timeout(SEND_TIMEOUT, all).await, Ok(Ok(()))) };
    or_kick(sent, kick).await
}

#[cfg(test)]
mod kick_tests {
    use super::*;

    #[tokio::test]
    async fn a_kick_amid_a_send_isnt_lost() {
        let kick = tokio::sync::Notify::new();
        assert!(or_kick(std::future::ready(true), &kick).await);
        kick.notify_one();
        assert!(!or_kick(std::future::pending(), &kick).await);
        let seen = tokio::time::timeout(Duration::from_secs(1), kick.notified()).await;
        assert!(seen.is_ok());
    }
}

/// The key an address's limits count under: IPv4 as it is (IPv4-mapped
/// IPv6 as IPv4), IPv6 by its /64, which one subscriber usually has
/// whole (one address each would give it endless sessions and guesses).
pub fn limit_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(a) => IpAddr::V6((u128::from(a) & !(u128::MAX >> 64)).into()),
        v4 => v4,
    }
}

/// A WebSocket session; with a listener password set, only for logins.
async fn ws(
    up: WebSocketUpgrade,
    State(sh): State<Arc<Shared>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let role = admin::role(&sh, &headers);
    if !origin_ok(&headers, &sh.live.borrow().web.allowed_origins) {
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    if !admin::may_listen(&sh, &headers) {
        return (StatusCode::UNAUTHORIZED, "login required").into_response();
    }
    let token = admin::token(&sh, &headers);
    ws_upgrade(up)
        .on_upgrade(move |s| session::run(s, sh, peer, role, token))
        .into_response()
}

/// The server's version, the protocol versions it speaks and its
/// features (`doc/api.md` §8.4); no login, so a client can tell a
/// receiver too old for it before logging in.
async fn version(State(sh): State<Arc<Shared>>) -> impl IntoResponse {
    Json(serde_json::json!({
        "server": "web888d",
        "version": env!("CARGO_PKG_VERSION"),
        "proto": proto::PROTO,
        "proto_min": proto::PROTO_MIN,
        "features": sh.features(),
    }))
}

/// The JSON endpoints' description (OpenAPI 3.1; `doc/api.md` §7), with
/// this server's version. `tests/admin.rs` keeps it in step with the
/// routes and the answers.
pub const OPENAPI: &str = include_str!("openapi.json");

async fn openapi() -> impl IntoResponse {
    static DOC: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(|| {
        let mut d: serde_json::Value = serde_json::from_str(OPENAPI).expect("openapi.json");
        d["info"]["version"] = env!("CARGO_PKG_VERSION").into();
        d
    });
    Json(&*DOC)
}

/// Whether a WebSocket's Origin may open a session: none (a program),
/// the receiver's own host (the Host or X-Forwarded-Host name, any port:
/// a page can't set those headers on a WebSocket), or one of
/// `[web] allowed_origins`. Without the check any site's page could use
/// the receiver's channels from its visitors' browsers.
pub fn origin_ok(h: &HeaderMap, allowed: &[String]) -> bool {
    let Some(origin) = h.get(axum::http::header::ORIGIN) else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    let origin = origin.trim().trim_end_matches('/');
    if allowed
        .iter()
        .any(|a| a == "*" || a.trim_end_matches('/').eq_ignore_ascii_case(origin))
    {
        return true;
    }
    let Some(ohost) = origin.split_once("://").map(|(_, rest)| host_name(rest)) else {
        return false; // "null" (a file, a sandbox) and the like
    };
    h.get_all(axum::http::header::HOST)
        .iter()
        .chain(h.get_all("x-forwarded-host").iter())
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| host_name(v.trim()).eq_ignore_ascii_case(ohost))
}

/// The host name of "host", "host:port", "[v6]" or "[v6]:port".
fn host_name(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest);
    }
    s.rsplit_once(':').map_or(s, |(h, _)| h)
}

async fn status(State(sh): State<Arc<Shared>>) -> impl IntoResponse {
    let s = &sh.status;
    Json(serde_json::json!({
        "radio": sh.radio,
        "sessions": sh.sessions.load(Ordering::Relaxed),
        "adc_overloads": s.overload_blocks.load(Ordering::Relaxed),
        "clock_ppm": s.clock_ppb.load(Ordering::Relaxed) as f64 / 1e3,
        "hw_rate_ok": s.rx_rate_ok.load(Ordering::Relaxed),
        "rx_frames": s.rx_frames.load(Ordering::Relaxed),
        "rx_lost_frames": s.rx_lost_frames.load(Ordering::Relaxed),
    }))
}

#[derive(serde::Deserialize)]
struct SpotQuery {
    /// UTC seconds; default: the last 30 minutes.
    since: Option<f64>,
    mode: Option<String>,
    band: Option<String>,
    /// At most this many, the newest.
    limit: Option<usize>,
}

/// Recent spots (`doc/m4-skimmers.md` §5), oldest first; with a listener
/// password, for logged-in users only (as `/ws`).
async fn spots(
    State(sh): State<Arc<Shared>>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<SpotQuery>,
) -> Response {
    if !admin::may_read(&sh, &headers) {
        return (StatusCode::UNAUTHORIZED, "login required").into_response();
    }
    let Some(sk) = &sh.skim else {
        return Json(serde_json::json!({ "spots": [] })).into_response();
    };
    let since = q.since.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
            - 1800.0
    });
    let recent = sk.bus.recent(since);
    // up to the whole ring (10 000 spots): not on this thread
    big::json(&headers, move || {
        let is = |want: &Option<String>, v: &str| {
            want.as_ref().is_none_or(|w| v.eq_ignore_ascii_case(w))
        };
        let mut list: Vec<proto::SpotMsg> = recent
            .iter()
            .rev()
            .map(|s| proto::SpotMsg::from(&**s))
            .filter(|s| is(&q.mode, &s.mode) && is(&q.band, &s.band))
            .take(q.limit.unwrap_or(usize::MAX))
            .collect();
        list.reverse();
        serde_json::json!({ "spots": list })
    })
    .await
}

/// Connections at most: in all, and from one address (IPv6: its /64;
/// trusted proxies aren't limited by address). Each is a descriptor and a
/// task; over the cap a new one is closed at once. A WebSocket counts for
/// as long as it lives.
pub const MAX_CONNS: usize = 512;
pub const MAX_CONNS_PER_ADDR: usize = 64;
/// The first byte, the TLS handshake and each request's headers must
/// come within these (hyper's header timer also closes idle keep-alive
/// connections).
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(10);
const HEADER_TIMEOUT: Duration = Duration::from_secs(20);
/// TCP: unacknowledged data (or a shut window) for this long ends a
/// connection; keepalive probes find peers that vanished.
const TCP_USER_TIMEOUT_MS: libc::c_int = 30_000;

/// Connections open, in all and per [`limit_key`].
#[derive(Default)]
struct Conns {
    /// At most this many in all (0: [`MAX_CONNS`]).
    cap: usize,
    total: usize,
    per: HashMap<IpAddr, usize>,
}

/// One connection's place in [`Conns`], given back when dropped.
struct ConnGuard {
    conns: Arc<Mutex<Conns>>,
    key: IpAddr,
}

impl Conns {
    fn admit(this: &Arc<Mutex<Conns>>, ip: IpAddr, by_addr: bool) -> Option<ConnGuard> {
        let key = limit_key(ip);
        let mut c = this.lock().unwrap();
        let n = c.per.get(&key).copied().unwrap_or(0);
        let cap = if c.cap == 0 { MAX_CONNS } else { c.cap };
        if c.total >= cap || (by_addr && n >= MAX_CONNS_PER_ADDR) {
            return None;
        }
        c.total += 1;
        c.per.insert(key, n + 1);
        Some(ConnGuard {
            conns: this.clone(),
            key,
        })
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let mut c = self.conns.lock().unwrap();
        c.total -= 1;
        if let Some(n) = c.per.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                c.per.remove(&self.key);
            }
        }
    }
}

/// A connection's stream holding its [`ConnGuard`]: an upgraded
/// WebSocket keeps the stream, so it stays counted until it closes.
struct Counted<T> {
    io: T,
    _guard: ConnGuard,
}

impl<T: AsyncRead + Unpin> AsyncRead for Counted<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Counted<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
}

/// [`MAX_CONNS`], or fewer where the open-files limit is low: a
/// connection is a descriptor, and the rest of the server needs some.
fn conn_cap() -> usize {
    // SAFETY: getrlimit with a valid struct
    let cur = unsafe {
        let mut r: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut r) != 0 {
            return MAX_CONNS;
        }
        r.rlim_cur
    };
    let room = usize::try_from(cur)
        .unwrap_or(usize::MAX)
        .saturating_sub(64);
    MAX_CONNS.min(room).max(16)
}

/// Keepalive and a user timeout on an accepted socket (best effort).
fn tcp_timeouts(sock: &TcpStream) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        let fd = sock.as_raw_fd();
        let set = |level: libc::c_int, name: libc::c_int, v: libc::c_int| {
            // SAFETY: a valid socket and an int option of its size
            unsafe {
                libc::setsockopt(
                    fd,
                    level,
                    name,
                    (&v as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
        };
        set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
        set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 60);
        set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 10);
        set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3);
        set(
            libc::IPPROTO_TCP,
            libc::TCP_USER_TIMEOUT,
            TCP_USER_TIMEOUT_MS,
        );
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = sock;
}

/// Accept connections for as long as the server runs: TLS when the client
/// opens with a handshake record (0x16) and a certificate is configured,
/// plain HTTP otherwise. Accept errors (out of descriptors, say) are
/// logged and waited out, never the end of the listener.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    tls: Option<TlsAcceptor>,
) -> std::io::Result<()> {
    serve_with(listener, app, tls, Arc::new(|_| false)).await
}

/// [`serve`], with the addresses not limited per address (`exempt`: the
/// trusted proxies, whose clients all share their address).
pub async fn serve_with(
    listener: TcpListener,
    app: Router,
    tls: Option<TlsAcceptor>,
    exempt: Arc<dyn Fn(IpAddr) -> bool + Send + Sync>,
) -> std::io::Result<()> {
    let conns = Arc::new(Mutex::new(Conns {
        cap: conn_cap(),
        ..Default::default()
    }));
    let mut logged: Option<Instant> = None;
    loop {
        let (sock, peer) = match listener.accept().await {
            Ok(a) => a,
            Err(e) => {
                // once per burst; idle connections time out meanwhile
                if logged.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
                    eprintln!("web: accept: {e}");
                    logged = Some(Instant::now());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let ip = peer.ip().to_canonical();
        let Some(guard) = Conns::admit(&conns, ip, !exempt(ip)) else {
            continue; // dropped: closed at once
        };
        let app = app.clone();
        let tls = tls.clone();
        tokio::spawn(async move {
            let _ = sock.set_nodelay(true);
            tcp_timeouts(&sock);
            let mut first = [0u8; 1];
            let is_tls = match tokio::time::timeout(FIRST_BYTE_TIMEOUT, sock.peek(&mut first)).await
            {
                Ok(Ok(n)) => n == 1 && first[0] == 0x16,
                _ => return,
            };
            let sock = Counted {
                io: sock,
                _guard: guard,
            };
            // handlers see the client's address (as with axum's own serve)
            let app = app.map_request(move |mut r: axum::http::Request<_>| {
                r.extensions_mut().insert(ConnectInfo(peer));
                r.extensions_mut().insert(IsTls(is_tls));
                r
            });
            let svc = TowerToHyperService::new(app);
            let mut http = Builder::new(TokioExecutor::new());
            http.http1()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_TIMEOUT);
            match (is_tls, tls) {
                (true, Some(acc)) => {
                    if let Ok(Ok(s)) =
                        tokio::time::timeout(FIRST_BYTE_TIMEOUT, acc.accept(sock)).await
                    {
                        let _ = http
                            .serve_connection_with_upgrades(TokioIo::new(s), svc)
                            .await;
                    }
                }
                (true, None) => {} // TLS not configured
                (false, _) => {
                    let _ = http
                        .serve_connection_with_upgrades(TokioIo::new(sock), svc)
                        .await;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn xff(v: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for s in v {
            h.append("x-forwarded-for", s.parse().unwrap());
        }
        h
    }

    #[test]
    fn origins() {
        let h = |pairs: &[(&str, &str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in pairs {
                h.append(
                    axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    v.parse().unwrap(),
                );
            }
            h
        };
        let none: Vec<String> = vec![];
        // programs send no Origin
        assert!(origin_ok(&h(&[("host", "rx.example:8073")]), &none));
        // the receiver's own pages, any port, also behind a proxy
        assert!(origin_ok(
            &h(&[
                ("host", "rx.example:8073"),
                ("origin", "https://rx.example:8073")
            ]),
            &none
        ));
        assert!(origin_ok(
            &h(&[("host", "rx.example"), ("origin", "https://RX.example")]),
            &none
        ));
        assert!(origin_ok(
            &h(&[
                ("host", "10.0.0.2:8073"),
                ("x-forwarded-host", "rx.example"),
                ("origin", "https://rx.example")
            ]),
            &none
        ));
        assert!(origin_ok(
            &h(&[
                ("host", "[2001:db8::1]:8073"),
                ("origin", "http://[2001:db8::1]:8073")
            ]),
            &none
        ));
        // other sites: not unless allowed
        let other = h(&[("host", "rx.example"), ("origin", "https://evil.example")]);
        assert!(!origin_ok(&other, &none));
        assert!(!origin_ok(
            &h(&[("host", "rx.example"), ("origin", "null")]),
            &none
        ));
        assert!(origin_ok(&other, &["https://evil.example/".to_string()]));
        assert!(origin_ok(&other, &["*".to_string()]));
        assert!(!origin_ok(
            &other,
            &["https://evil.example:8443".to_string()]
        ));
    }

    #[test]
    fn same_origin_by_host_and_port() {
        let h = |pairs: &[(&str, &str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in pairs {
                h.append(
                    axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    v.parse().unwrap(),
                );
            }
            h
        };
        let ok = |p: &[(&str, &str)], tls: bool, proxied: bool| same_origin_ok(&h(p), tls, proxied);
        // neither header: a program, an old browser
        assert!(ok(&[("host", "rx.example:8073")], false, false));
        assert!(ok(
            &[
                ("host", "rx.example:8073"),
                ("origin", "https://rx.example:8073")
            ],
            true,
            false
        ));
        assert!(ok(
            &[("host", "rx.example"), ("origin", "https://RX.example")],
            true,
            false
        ));
        assert!(ok(
            &[
                ("host", "[2001:db8::1]:8073"),
                ("origin", "http://[2001:db8::1]:8073")
            ],
            false,
            false
        ));
        // another port, another host, a sibling
        assert!(!ok(
            &[
                ("host", "rx.example:8073"),
                ("origin", "http://rx.example:8080")
            ],
            false,
            false
        ));
        assert!(!ok(
            &[("host", "rx.example"), ("origin", "http://rx.example")],
            true,
            false
        ));
        assert!(!ok(
            &[("host", "rx.example"), ("origin", "https://www.rx.example")],
            true,
            false
        ));
        assert!(!ok(
            &[("host", "rx.example"), ("origin", "null")],
            true,
            false
        ));
        assert!(!ok(
            &[("host", "rx.example"), ("sec-fetch-site", "same-site")],
            true,
            false
        ));
        // behind a trusted proxy: its forwarded host, and the scheme it says
        let fwd = [
            ("host", "127.0.0.1:8073"),
            ("x-forwarded-host", "rx.example"),
            ("x-forwarded-proto", "https"),
            ("origin", "https://rx.example"),
        ];
        assert!(ok(&fwd, true, true));
        assert!(!ok(&fwd, true, false), "only a trusted proxy's word counts");
        // TLS at the proxy, plain HTTP behind it: the proxy's scheme counts
        assert!(ok(&fwd, false, true));
        let mut plain = fwd;
        plain[3] = ("origin", "http://rx.example");
        assert!(!ok(&plain, false, true), "https at the proxy, an http page");
        // a proxy that passes the Host on and says no scheme
        assert!(ok(
            &[("host", "rx.example"), ("origin", "https://rx.example")],
            false,
            true
        ));
        assert!(!ok(
            &[
                ("host", "rx.example"),
                ("origin", "https://rx.example:4443")
            ],
            false,
            true
        ));
    }

    #[test]
    fn limit_keys() {
        let k = |s: &str| limit_key(s.parse().unwrap()).to_string();
        assert_eq!(k("192.0.2.7"), "192.0.2.7");
        assert_eq!(k("::ffff:192.0.2.7"), "192.0.2.7");
        assert_eq!(k("2001:db8:1:2:3:4:5:6"), "2001:db8:1:2::");
        assert_eq!(k("2001:db8:1:2::ffff"), k("2001:db8:1:2:aaaa::1"));
        assert_ne!(k("2001:db8:1:2::1"), k("2001:db8:1:3::1"));
    }

    #[test]
    fn connections_are_capped_in_all_and_per_address() {
        let c = Arc::new(Mutex::new(Conns::default()));
        let a: IpAddr = "192.0.2.7".parse().unwrap();
        let v6 = |n: u16| IpAddr::from([0x2001, 0xdb8, 0, 1, 0, 0, 0, n]);
        let mut held: Vec<ConnGuard> = (0..MAX_CONNS_PER_ADDR)
            .map(|_| Conns::admit(&c, a, true).unwrap())
            .collect();
        assert!(Conns::admit(&c, a, true).is_none(), "per address");
        assert!(Conns::admit(&c, a, false).is_some(), "a trusted proxy");
        // the /64 is one address
        held.extend((0..MAX_CONNS_PER_ADDR as u16).map(|n| Conns::admit(&c, v6(n), true).unwrap()));
        assert!(Conns::admit(&c, v6(999), true).is_none());
        held.pop();
        assert!(
            Conns::admit(&c, v6(999), true).is_some(),
            "freed when dropped"
        );
        held.clear();
        assert_eq!(c.lock().unwrap().total, 0);
        assert!(c.lock().unwrap().per.is_empty());
        let all: Vec<_> = (0..MAX_CONNS)
            .map(|n| {
                Conns::admit(&c, IpAddr::from([10, 0, (n >> 8) as u8, n as u8]), true).unwrap()
            })
            .collect();
        assert!(
            Conns::admit(&c, "192.0.2.8".parse().unwrap(), false).is_none(),
            "in all"
        );
        drop(all);
    }

    #[test]
    fn the_client_is_the_rightmost_untrusted_hop() {
        let t: Vec<web888_config::IpNet> = vec!["10.0.0.0/8".parse().unwrap()];
        let ip = |s: &str| Some(s.parse::<std::net::IpAddr>().unwrap());
        assert_eq!(
            forwarded_client(&xff(&["198.51.100.7"]), &t),
            ip("198.51.100.7")
        );
        // a client prepending a made-up address doesn't get it believed
        assert_eq!(
            forwarded_client(&xff(&["1.2.3.4, 198.51.100.7"]), &t),
            ip("198.51.100.7")
        );
        // proxies in a chain are skipped, also across header lines
        assert_eq!(
            forwarded_client(&xff(&["198.51.100.7", "10.1.1.1"]), &t),
            ip("198.51.100.7")
        );
        assert_eq!(forwarded_client(&xff(&["10.2.2.2"]), &t), ip("10.2.2.2"));
        assert_eq!(
            forwarded_client(&xff(&["[2001:db8::5]:443"]), &t),
            ip("2001:db8::5")
        );
        assert_eq!(
            forwarded_client(&xff(&["198.51.100.7:5555"]), &t),
            ip("198.51.100.7")
        );
        assert_eq!(forwarded_client(&xff(&["unknown"]), &t), None);
        assert_eq!(forwarded_client(&HeaderMap::new(), &t), None);
    }
}
