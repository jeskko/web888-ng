// SPDX-License-Identifier: GPL-3.0-or-later
//! Logins, the admin API and metrics, over HTTP on a loopback port.

use futures_util::StreamExt;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use web888_config::Config;
use web888_hw::{HwLoop, HwStatus};
use web888_radio::{Radio, r2_for_rate, rx_rate};
use web888_sim::*;
use web888_web::admin::{Admin, Hooks};
use web888_web::auth;
use web888_web::proto::{RadioInfo, ServerMsg};
use web888_web::session::Shared;

const ADMIN_PW: &str = "admin-secret-1";

/// A server whose config file is `path` (written first), reloaded when
/// the admin saves it.
async fn start(config: Config, path: PathBuf) -> (std::net::SocketAddr, Arc<AtomicBool>) {
    config.save(&path).unwrap();
    let mut radio = SimRadio::new(SimConfig::hf(Scene::new().adc_noise(), Pacing::RealTime));
    let caps = radio.caps();
    let r2 = r2_for_rate(caps.adc_hz, 48_000.0);
    radio.set_rx_rate(r2).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let status = Arc::new(HwStatus::default());
    let hw = HwLoop {
        radio: Box::new(radio),
        ctl: rx,
        stop: stop.clone(),
        status: status.clone(),
        verbose: false,
        edge_utc: None,
    };
    std::thread::spawn(move || hw.run());
    let channels = web888_core::leases::Channels::new(
        caps.rx_channels,
        web888_core::leases::Policy::default(),
        tx.clone(),
    );
    let pool = Arc::new(web888_core::pool::DspPool::new(2, &tx, false).unwrap());
    let (live_tx, live_rx) = tokio::sync::watch::channel(Arc::new(config));
    let p = path.clone();
    let shared = Arc::new(Shared {
        waterfalls: web888_web::wfsvc::Waterfalls::new(
            caps.wf_channels,
            caps.adc_hz,
            caps.wf_block,
            tx.clone(),
            pool.clone(),
        ),
        status,
        radio: RadioInfo {
            backend: "sim".into(),
            variant: "hf".into(),
            adc_hz: caps.adc_hz,
            rx_rate: rx_rate(caps.adc_hz, r2),
            rf_lo: *caps.rf_range.start(),
            rf_hi: *caps.rf_range.end(),
            wf_decim_min: caps.wf_decim_min,
            wf_decim_max: caps.wf_decim_max,
            freq_offset_hz: 0.0,
        },
        channels,
        pool,
        rx_r2: r2,
        live: live_rx,
        ips: Default::default(),
        sessions: Default::default(),
        next_session: Default::default(),
        users: Default::default(),
        admin: Admin::new(Hooks {
            config_path: Some(path),
            reload: Some(Box::new(move || {
                let c = Config::load(&p).map_err(|e| e.to_string())?;
                live_tx.send_replace(Arc::new(c));
                Ok(())
            })),
            restart: None,
            overlay: None,
        }),
        skim: None,
        limit_unit: Duration::from_millis(100),
        kiwi: Default::default(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = web888_web::router(shared, "/nonexistent".into());
    tokio::spawn(web888_web::serve(listener, app, None));
    (addr, stop)
}

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
    /// The login token this response sets.
    fn token(&self) -> String {
        let c = self.header("set-cookie").expect("a cookie");
        let v = c.split(';').next().unwrap();
        v.strip_prefix(&format!("{}=", auth::COOKIE))
            .unwrap()
            .to_string()
    }
}

/// One HTTP/1.1 request (`Connection: close`).
async fn http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Resp {
    http_h(addr, method, path, token, body, &[]).await
}

/// `http` with extra request headers.
async fn http_h(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
    extra: &[(&str, &str)],
) -> Resp {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    http_raw(addr, method, path, token, &body, "application/json", extra).await
}

/// One request with a body of `ctype`.
async fn http_raw(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
    ctype: &str,
    extra: &[(&str, &str)],
) -> Resp {
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
    for (k, v) in extra {
        req += &format!("{k}: {v}\r\n");
    }
    if let Some(t) = token {
        req += &format!("Cookie: {}={t}\r\n", auth::COOKIE);
    }
    if !body.is_empty() {
        req += &format!("Content-Type: {ctype}\r\n");
    }
    req += &format!("Content-Length: {}\r\n\r\n{body}", body.len());
    s.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let raw = String::from_utf8(raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        .collect::<Vec<_>>();
    let chunked = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v == "chunked");
    let body = if chunked {
        // size line, data, ... 0
        let mut out = String::new();
        let mut rest = body;
        while let Some((size, tail)) = rest.split_once("\r\n") {
            let n = usize::from_str_radix(size.trim(), 16).unwrap();
            if n == 0 {
                break;
            }
            out += &tail[..n];
            rest = &tail[n + 2..];
        }
        out
    } else {
        body.to_string()
    };
    Resp {
        status,
        headers,
        body,
    }
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws(addr: std::net::SocketAddr, token: Option<&str>) -> Result<Ws, String> {
    ws_h(addr, token, &[]).await
}

/// `ws` with extra request headers.
async fn ws_h(
    addr: std::net::SocketAddr,
    token: Option<&str>,
    extra: &[(&'static str, &str)],
) -> Result<Ws, String> {
    let mut req = format!("ws://{addr}/ws").into_client_request().unwrap();
    for (k, v) in extra {
        req.headers_mut().insert(*k, v.parse().unwrap());
    }
    if let Some(t) = token {
        req.headers_mut()
            .insert("cookie", format!("{}={t}", auth::COOKIE).parse().unwrap());
    }
    tokio_tungstenite::connect_async(req)
        .await
        .map(|(w, _)| w)
        .map_err(|e| e.to_string())
}

/// The next JSON message.
async fn next_json(w: &mut Ws) -> Option<ServerMsg> {
    loop {
        let m = tokio::time::timeout(Duration::from_secs(5), w.next())
            .await
            .ok()??
            .ok()?;
        if let Message::Text(t) = m {
            return Some(serde_json::from_str(&t).unwrap());
        }
        if let Message::Close(_) = m {
            return None;
        }
    }
}

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("web888-admin-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d.join("web888d.toml")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_api() {
    let path = temp("api");
    let mut c = Config::default();
    c.auth.admin_hash = Some(auth::hash(ADMIN_PW));
    let (addr, stop) = start(c, path.clone()).await;

    let r = http(addr, "GET", "/api/auth", None, None).await.json();
    assert_eq!(
        r,
        json!({"role": null, "admin_password": true, "listener_password": false, "open_channels": 0})
    );
    for (m, p) in [
        ("GET", "/api/admin/sessions"),
        ("GET", "/api/admin/config"),
        ("GET", "/api/admin/stats"),
        ("GET", "/api/admin/skimmers"),
        ("GET", "/api/admin/clock"),
        ("POST", "/api/admin/sessions/1/kick"),
    ] {
        assert_eq!(http(addr, m, p, None, None).await.status, 401, "{p}");
        assert_eq!(
            http(addr, m, p, Some("forged"), None).await.status,
            401,
            "{p}"
        );
    }

    // log in
    let r = http(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": ADMIN_PW, "admin": true})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let c = r.header("set-cookie").unwrap();
    assert!(c.contains("HttpOnly") && c.contains("SameSite=Strict") && !c.contains("Secure"));
    let admin = r.token();
    let me = |m: &'static str, p: &'static str, b: Option<Value>| {
        let t = admin.clone();
        async move { http(addr, m, p, Some(&t), b).await }
    };
    assert_eq!(me("GET", "/api/auth", None).await.json()["role"], "admin");

    // sessions: an anonymous listener and the admin's own
    // no trusted proxies: a forwarded address is ignored
    let mut anon = ws_h(addr, None, &[("x-forwarded-for", "198.51.100.99")])
        .await
        .unwrap();
    let Some(ServerMsg::Hello { class, .. }) = next_json(&mut anon).await else {
        panic!()
    };
    assert_eq!(class, "web");
    let mut own = ws(addr, Some(&admin)).await.unwrap();
    let Some(ServerMsg::Hello {
        class,
        session: own_id,
        ..
    }) = next_json(&mut own).await
    else {
        panic!()
    };
    assert_eq!(class, "admin");
    let s = me("GET", "/api/admin/sessions", None).await.json();
    let list = s["sessions"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{s}");
    let anon_row = list.iter().find(|r| r["class"] == "web").unwrap();
    assert_eq!(anon_row["ip"], "127.0.0.1");
    assert!(
        anon_row["channel"].is_u64() && anon_row["hz"].is_f64(),
        "{s}"
    );
    let l = me("GET", "/api/admin/leases", None).await.json();
    assert_eq!(l["leases"].as_array().unwrap().len(), 2, "{l}");
    assert!(l["channels"].as_u64().unwrap() >= 2);

    // kick the anonymous one
    let id = anon_row["id"].as_u64().unwrap();
    assert_eq!(
        me("POST", "/api/admin/sessions/999/kick", None)
            .await
            .status,
        404
    );
    let path_kick = format!("/api/admin/sessions/{id}/kick");
    let r = http(addr, "POST", &path_kick, Some(&admin), None).await;
    assert_eq!(r.status, 200);
    let mut kicked = false;
    while let Some(m) = next_json(&mut anon).await {
        if let ServerMsg::Error { msg } = m {
            assert_eq!(msg, "disconnected by the admin");
            kicked = true;
        }
    }
    assert!(kicked);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let s = me("GET", "/api/admin/sessions", None).await.json();
    assert_eq!(s["sessions"].as_array().unwrap().len(), 1, "{s}");
    assert_eq!(s["sessions"][0]["id"], own_id);

    // the schema: sections in file order, no passwords
    assert_eq!(
        http(addr, "GET", "/api/admin/schema", None, None)
            .await
            .status,
        401
    );
    let sc = me("GET", "/api/admin/schema", None).await.json();
    let keys: Vec<&String> = sc["properties"].as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "radio",
            "hpsdr",
            "web",
            "limits",
            "station",
            "skimmer",
            "report",
            "syslog",
            "mqtt",
            "markers",
            "dxspots",
            "freedv",
            "update",
            "kiwi",
            "info",
            "propagation",
            "timecode",
            "timesync",
            "gps",
            "ext_clk",
            "overload"
        ]
    );
    assert!(sc["$defs"].get("Auth").is_none());

    // config: no hashes out, none in; validation; saving applies it
    let g = me("GET", "/api/admin/config", None).await.json();
    assert!(g["file"].get("auth").is_none() && g["running"].get("auth").is_none());
    assert_eq!(g["warnings"], json!([]));
    assert_eq!(g["auth"]["admin_password"], true);
    let mut file = g["file"].clone();
    file["limits"]["per_ip"] = json!(9);
    let v = me("POST", "/api/admin/config/validate", Some(file.clone()))
        .await
        .json();
    assert_eq!(v, json!({"live": true, "restart": []}));
    let mut bad = file.clone();
    bad["limits"]["per_ipp"] = json!(1);
    assert_eq!(
        me("POST", "/api/admin/config/validate", Some(bad))
            .await
            .status,
        400
    );
    let mut sneaky = file.clone();
    sneaky["auth"] = json!({"admin_hash": "x"});
    assert_eq!(
        me("PUT", "/api/admin/config", Some(sneaky)).await.status,
        400
    );
    let mut restart = file.clone();
    restart["web"]["listen"] = json!("127.0.0.1:8073");
    let v = me("POST", "/api/admin/config/validate", Some(restart))
        .await
        .json();
    assert_eq!(v["restart"], json!(["web"]));
    // what the pages couldn't start with is refused, the file as it was
    let before = std::fs::read_to_string(&path).unwrap();
    for (key, value) in [
        ("listen", json!("0.0.0.0")),
        ("listen", json!("192.0.2.1:8073")),
        ("tls", json!("files")),
    ] {
        let mut out = file.clone();
        out["web"][key] = value;
        for (method, url) in [
            ("POST", "/api/admin/config/validate"),
            ("PUT", "/api/admin/config"),
        ] {
            let r = me(method, url, Some(out.clone())).await;
            assert_eq!(r.status, 400, "{key} {method}: {}", r.body);
        }
    }
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    // metrics: off, then switched on by saving the config
    assert_eq!(http(addr, "GET", "/metrics", None, None).await.status, 404);
    file["web"]["metrics"] = json!(true);
    let r = me("PUT", "/api/admin/config", Some(file.clone())).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.limits.per_ip, 9);
    assert!(saved.auth.admin_hash.is_some(), "the hash stays");
    assert_eq!(me("GET", "/api/auth", None).await.json()["role"], "admin");
    // what the file has that the server can't use: listed, left out, and
    // gone once the page saves
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}\n[spots.spothole]\nurl = \"x\"\n")).unwrap();
    let g = me("GET", "/api/admin/config", None).await.json();
    assert_eq!(g["warnings"], json!(["unknown setting `spots`: ignored"]));
    assert_eq!(g["file"]["limits"]["per_ip"], 9);
    // on, but nobody is allowed yet; then loopback is
    assert_eq!(http(addr, "GET", "/metrics", None, None).await.status, 403);
    file["web"]["metrics_allow"] = json!(["10.0.0.0/8"]);
    assert_eq!(
        me("PUT", "/api/admin/config", Some(file.clone()))
            .await
            .status,
        200
    );
    assert_eq!(http(addr, "GET", "/metrics", None, None).await.status, 403);
    let g = me("GET", "/api/admin/config", None).await.json();
    assert_eq!(g["warnings"], json!([]));
    file["web"]["metrics_allow"] = json!(["10.0.0.0/8", "127.0.0.1"]);
    assert_eq!(
        me("PUT", "/api/admin/config", Some(file.clone()))
            .await
            .status,
        200
    );
    let m = http(addr, "GET", "/metrics", None, None).await;
    assert_eq!(m.status, 200);
    let has = |l: &str| m.body.lines().any(|x| x == l);
    assert!(has("web888d_sessions{protocol=\"web\"} 1"), "{}", m.body);
    assert!(has("web888d_sessions{protocol=\"kiwi\"} 0"));
    let leased: f64 = m
        .body
        .lines()
        .filter(|l| l.starts_with("web888d_channels_in_use{"))
        .map(|l| l.rsplit_once(' ').unwrap().1.parse::<f64>().unwrap())
        .sum();
    assert_eq!(leased, 1.0);
    assert!(has("web888d_pool_jobs{worker=\"1\",kind=\"audio\"} 0"));
    assert!(
        m.body
            .contains("web888d_pool_job_seconds_total{worker=\"0\",kind=\"waterfall\"}")
    );
    assert!(m.body.contains("web888d_build_info{version=\""));
    assert!(m.body.contains("web888d_start_time_seconds "));
    assert!(
        m.body
            .contains("web888d_log_sink_connected{sink=\"mqtt\"} 0")
    );
    assert!(m.body.contains("web888d_memory_bytes{kind=\"total\"}"));
    assert!(m.body.contains("web888d_thread_cpu_seconds_total{thread="));
    // each metric's HELP and TYPE once, before its samples
    let mut seen = std::collections::HashSet::new();
    for l in m.body.lines().filter(|l| l.starts_with("# TYPE ")) {
        assert!(seen.insert(l.split(' ').nth(2).unwrap()), "{l} twice");
    }

    // stats: CPU per thread name (% from the second call on)
    let s = me("GET", "/api/admin/stats", None).await.json();
    assert_eq!(s["pool"].as_array().unwrap().len(), 2);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let s = me("GET", "/api/admin/stats", None).await.json();
    let threads = s["threads"].as_array().unwrap();
    assert!(threads.iter().any(|t| t["cpu_pct"].is_f64()), "{s}");
    assert_eq!(s["sessions"], 1);

    // no skimmer service in this server
    let k = me("GET", "/api/admin/skimmers", None).await.json();
    assert_eq!(k, json!({"available": false}));

    // the clock: whatever chrony there is; no time-code monitor here
    let c = me("GET", "/api/admin/clock", None).await.json();
    assert!(c["chrony"]["available"].is_boolean(), "{c}");
    assert!(c["now"].as_f64().unwrap() > 1.7e9, "{c}");
    assert!(c["timecode"].is_null(), "{c}");

    // restart isn't wired up here
    assert_eq!(me("POST", "/api/admin/restart", None).await.status, 501);

    // a new admin password: the old logins end, the caller's continues
    let other = http(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": ADMIN_PW, "admin": true})),
    )
    .await
    .token();
    let short = json!({"role": "admin", "password": "short"});
    assert_eq!(
        me("POST", "/api/admin/password", Some(short)).await.status,
        400
    );
    let r = me(
        "POST",
        "/api/admin/password",
        Some(json!({"role": "admin", "password": "new-admin-pw"})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let renewed = r.token();
    for (t, want) in [(&admin, 401), (&other, 401), (&renewed, 200)] {
        let r = http(addr, "GET", "/api/admin/sessions", Some(t), None).await;
        assert_eq!(r.status, want);
    }

    // logout ends a login
    let r = http(addr, "POST", "/api/logout", Some(&renewed), None).await;
    assert!(r.header("set-cookie").unwrap().contains("Max-Age=0"));
    let r = http(addr, "GET", "/api/admin/sessions", Some(&renewed), None).await;
    assert_eq!(r.status, 401);

    // wrong passwords: limited per address
    let wrong = || {
        http(
            addr,
            "POST",
            "/api/login",
            None,
            Some(json!({"password": "guess", "admin": true})),
        )
    };
    for _ in 0..auth::FAIL_LIMIT {
        assert_eq!(wrong().await.status, 401);
    }
    let r = wrong().await;
    assert_eq!(r.status, 429);
    assert!(r.header("retry-after").unwrap().parse::<u64>().unwrap() <= 60);
    // even the right one waits now
    let r = http(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": "new-admin-pw", "admin": true})),
    )
    .await;
    assert_eq!(r.status, 429);

    drop(own);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listener_password_gates_the_receiver() {
    let path = temp("listener");
    let mut c = Config::default();
    c.auth.admin_hash = Some(auth::hash(ADMIN_PW));
    c.auth.listener_hash = Some(auth::hash("radio"));
    let (addr, stop) = start(c, path.clone()).await;

    let r = http(addr, "GET", "/api/auth", None, None).await.json();
    assert_eq!(r["listener_password"], true);
    let e = ws(addr, None).await.unwrap_err();
    assert!(e.contains("401"), "{e}");

    let login = |pw: &'static str, admin: bool| {
        http(
            addr,
            "POST",
            "/api/login",
            None,
            Some(json!({"password": pw, "admin": admin})),
        )
    };
    assert_eq!(login("wrong", false).await.status, 401);
    // the listener password doesn't make an admin
    assert_eq!(login("radio", true).await.status, 401);
    let r = login("radio", false).await;
    assert_eq!(r.json()["role"], "listener");
    let listener = r.token();
    let mut w = ws(addr, Some(&listener)).await.unwrap();
    let Some(ServerMsg::Hello { class, .. }) = next_json(&mut w).await else {
        panic!()
    };
    assert_eq!(class, "web");
    let r = http(addr, "GET", "/api/admin/sessions", Some(&listener), None).await;
    assert_eq!(r.status, 401);

    // the admin password lets one listen too; then the admin opens the
    // receiver
    let admin = login(ADMIN_PW, false).await;
    assert_eq!(admin.json()["role"], "admin");
    let r = http(
        addr,
        "POST",
        "/api/admin/password",
        Some(&admin.token()),
        Some(json!({"role": "listener", "password": null})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(Config::load(&path).unwrap().auth.listener_hash.is_none());
    let mut anon = ws(addr, None).await.unwrap();
    assert!(matches!(
        next_json(&mut anon).await,
        Some(ServerMsg::Hello { .. })
    ));

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// Labels, band plans and the station's own list (`markers`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn markers_api() {
    let path = temp("markers");
    let mut c = Config::default();
    c.auth.admin_hash = Some(auth::hash(ADMIN_PW));
    let (addr, stop) = start(c, path.clone()).await;

    let info = http(addr, "GET", "/api/markers/info", None, None)
        .await
        .json();
    assert_eq!(
        (info["region"].as_u64(), info["eibi_season"].as_str()),
        (Some(1), Some("B26")),
        "{info}"
    );
    let count = |id: &str| {
        info["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .unwrap()["count"]
            .as_u64()
            .unwrap()
    };
    assert!(
        count("eibi") > 1000 && count("amateur") > 50 && count("own") == 0,
        "{info}"
    );

    // band plans per region: 40 m ends at 7.2 MHz in region 1, 7.3 in 2
    let edge = |p: &Value| {
        p["amateur"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["name"] == "40 m")
            .unwrap()["hi"]
            .as_f64()
            .unwrap()
    };
    let r1 = http(addr, "GET", "/api/bandplan", None, None).await.json();
    let r2 = http(addr, "GET", "/api/bandplan?region=2", None, None)
        .await
        .json();
    assert_eq!((r1["region"].as_u64(), edge(&r1)), (Some(1), 7_200_000.0));
    assert_eq!((r2["region"].as_u64(), edge(&r2)), (Some(2), 7_300_000.0));

    // EiBi on 49 m on a Wednesday afternoon (2026-11-04 15:30 UTC)
    let m = http(
        addr,
        "GET",
        "/api/markers?lo=5900000&hi=6200000&src=eibi&t=1793806200",
        None,
        None,
    )
    .await
    .json();
    let m = m["markers"].as_array().unwrap().clone();
    assert!(m.len() > 10, "{}", m.len());
    assert!(
        m.iter()
            .all(|x| x["src"] == "eibi" && (5.9e6..=6.2e6).contains(&x["hz"].as_f64().unwrap()))
    );
    // the amateur list: FT8 on 20 m
    let a = http(
        addr,
        "GET",
        "/api/markers?lo=14000000&hi=14350000&src=amateur",
        None,
        None,
    )
    .await
    .json();
    assert!(
        a["markers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["hz"] == 14_074_000.0 && x["emission"] == "ft8"),
        "{a}"
    );
    assert_eq!(
        http(addr, "GET", "/api/markers?lo=2&hi=1", None, None)
            .await
            .status,
        400
    );

    // the own list: admin only, checked, kept next to the config file
    let csv = "khz,name,mode,note\n4625,The Buzzer,usb,UVB-76\n";
    assert_eq!(
        http_raw(
            addr,
            "PUT",
            "/api/admin/markers",
            None,
            csv,
            "text/csv",
            &[]
        )
        .await
        .status,
        401
    );
    let admin = http(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": ADMIN_PW, "admin": true})),
    )
    .await
    .token();
    let bad = http_raw(
        addr,
        "PUT",
        "/api/admin/markers",
        Some(&admin),
        "khz,name\nx,y\n",
        "text/csv",
        &[],
    )
    .await;
    assert_eq!(bad.status, 400);
    assert!(bad.body.contains("line 2"), "{}", bad.body);
    let ok = http_raw(
        addr,
        "PUT",
        "/api/admin/markers",
        Some(&admin),
        csv,
        "text/csv",
        &[],
    )
    .await;
    assert_eq!(
        (ok.status, ok.json()["count"].as_u64()),
        (200, Some(1)),
        "{}",
        ok.body
    );
    assert!(path.with_file_name("markers.csv").exists());
    let own = http(
        addr,
        "GET",
        "/api/markers?lo=4000000&hi=5000000&src=own",
        None,
        None,
    )
    .await
    .json();
    assert_eq!(own["markers"][0]["name"], "The Buzzer", "{own}");
    let down = http(addr, "GET", "/api/admin/markers", Some(&admin), None).await;
    assert!(
        down.body.contains("4625,The Buzzer,usb,UVB-76"),
        "{}",
        down.body
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// Requests that change something with the login cookie only from the
/// receiver's own pages (CSRF); every answer has the security headers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_origin_requests_with_the_cookie_are_refused() {
    let path = temp("csrf");
    let mut c = Config::default();
    c.auth.admin_hash = Some(auth::hash(ADMIN_PW));
    let (addr, stop) = start(c, path.clone()).await;
    let admin = http(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": ADMIN_PW, "admin": true})),
    )
    .await
    .token();
    // no session 999: 404 once past the check
    let kick = |h: &'static [(&'static str, &'static str)], cookie: bool| {
        let admin = admin.clone();
        async move {
            let t = cookie.then_some(admin.as_str());
            http_h(addr, "POST", "/api/admin/sessions/999/kick", t, None, h)
                .await
                .status
        }
    };
    // (the tests' Host is "x", plain HTTP: port 80)
    for h in [
        &[("origin", "http://evil.example")][..],
        &[("origin", "http://x:8080")],
        &[("origin", "https://x")],
        &[("origin", "null")],
        &[("sec-fetch-site", "same-site")],
        &[("sec-fetch-site", "cross-site"), ("origin", "http://x")],
    ] {
        assert_eq!(kick(h, true).await, 403, "{h:?}");
    }
    for h in [
        &[][..],
        &[("origin", "http://x")],
        &[("origin", "http://X:80")],
        &[("sec-fetch-site", "same-origin"), ("origin", "http://x")],
        &[("sec-fetch-site", "none")],
    ] {
        assert_eq!(kick(h, true).await, 404, "{h:?}");
    }
    // without the cookie it's the usual login check
    assert_eq!(kick(&[("origin", "http://evil.example")], false).await, 401);
    // reading isn't refused
    let r = http_h(
        addr,
        "GET",
        "/api/admin/sessions",
        Some(&admin),
        None,
        &[("origin", "http://evil.example")],
    )
    .await;
    assert_eq!(r.status, 200);
    // an API token (no cookie) is a program's: not refused
    let tok = http(
        addr,
        "POST",
        "/api/admin/tokens",
        Some(&admin),
        Some(json!({"name": "tool", "scope": "admin"})),
    )
    .await
    .json()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let bearer = format!("Bearer {tok}");
    let r = http_h(
        addr,
        "POST",
        "/api/admin/sessions/999/kick",
        None,
        None,
        &[
            ("origin", "http://evil.example"),
            ("authorization", &bearer),
        ],
    )
    .await;
    assert_eq!(r.status, 404);
    // the security headers, on the API and on the UI's files
    for p in ["/api/version", "/"] {
        let r = http(addr, "GET", p, None, None).await;
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"), "{p}");
        assert_eq!(r.header("referrer-policy"), Some("no-referrer"), "{p}");
        assert_eq!(r.header("x-frame-options"), Some("SAMEORIGIN"), "{p}");
        let csp = r.header("content-security-policy").unwrap_or("");
        assert!(csp.contains("default-src 'self'"), "{p}: {csp}");
        assert!(csp.contains("frame-ancestors 'self'"), "{p}: {csp}");
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// `tests/proto/schema.json` (used by the UI's tests) is the server's
/// schema; `UPDATE_FIXTURES=1` rewrites it.
#[test]
fn schema_fixture_is_current() {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/proto/schema.json");
    let mut want = serde_json::to_string_pretty(&web888_web::admin::config_schema()).unwrap();
    want.push('\n');
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        std::fs::write(&p, &want).unwrap();
    }
    let have = std::fs::read_to_string(&p).unwrap_or_default();
    assert!(
        have == want,
        "{} is stale: UPDATE_FIXTURES=1 cargo test -p web888-web --test admin",
        p.display()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_proxies_forward_the_client() {
    let path = temp("proxy");
    let mut c = Config::default();
    c.auth.admin_hash = Some(auth::hash(ADMIN_PW));
    c.limits.per_ip = 1;
    c.web.trusted_proxies = vec!["127.0.0.0/8".parse().unwrap()];
    let (addr, stop) = start(c, path.clone()).await;
    let a = [("x-forwarded-for", "198.51.100.7")];
    let b = [("x-forwarded-for", "203.0.113.9, 198.51.100.8")];

    // one session per client address, the forwarded one
    let mut wa = ws_h(addr, None, &a).await.unwrap();
    assert!(matches!(
        next_json(&mut wa).await,
        Some(ServerMsg::Hello { .. })
    ));
    let mut wb = ws_h(addr, None, &b).await.unwrap();
    assert!(matches!(
        next_json(&mut wb).await,
        Some(ServerMsg::Hello { .. })
    ));
    let mut wa2 = ws_h(addr, None, &a).await.unwrap();
    assert!(matches!(
        next_json(&mut wa2).await,
        Some(ServerMsg::Busy { .. })
    ));

    // the admin sees the clients, not the proxy; https from the proxy
    // makes the cookie Secure
    let r = http_h(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": ADMIN_PW, "admin": true})),
        &[
            ("x-forwarded-for", "192.0.2.50"),
            ("x-forwarded-proto", "https"),
        ],
    )
    .await;
    assert!(r.header("set-cookie").unwrap().contains("Secure"));
    let s = http(addr, "GET", "/api/admin/sessions", Some(&r.token()), None)
        .await
        .json();
    let mut ips: Vec<&str> = s["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["ip"].as_str().unwrap())
        .collect();
    ips.sort();
    assert_eq!(ips, ["198.51.100.7", "198.51.100.8"], "{s}");

    // failed logins count per forwarded client
    let wrong = |ip: &'static str| async move {
        http_h(
            addr,
            "POST",
            "/api/login",
            None,
            Some(json!({"password": "guess", "admin": true})),
            &[("x-forwarded-for", ip)],
        )
        .await
    };
    for _ in 0..auth::FAIL_LIMIT {
        assert_eq!(wrong("192.0.2.66").await.status, 401);
    }
    assert_eq!(wrong("192.0.2.66").await.status, 429);
    assert_eq!(wrong("192.0.2.67").await.status, 401);

    drop((wa, wb, wa2));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_backup_and_restore() {
    let path = temp("backup");
    let mut c = Config::default();
    c.auth.admin_hash = Some(auth::hash(ADMIN_PW));
    c.kiwi.smeter_offset_db = -7.0;
    let (addr, stop) = start(c, path.clone()).await;
    let admin = http(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": ADMIN_PW, "admin": true})),
    )
    .await
    .token();
    let csv = "khz,name\n7074,FT8 here\n";
    let r = http_raw(
        addr,
        "PUT",
        "/api/admin/markers",
        Some(&admin),
        csv,
        "text/csv",
        &[],
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);

    assert_eq!(
        http(addr, "GET", "/api/admin/backup", None, None)
            .await
            .status,
        401
    );
    let r = http(addr, "GET", "/api/admin/backup", Some(&admin), None).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.header("content-disposition")
            .is_some_and(|d| d.contains("web888d-settings-")),
        "{:?}",
        r.headers
    );
    let saved = r.json();
    assert_eq!(saved["format"], "web888d-settings");
    let toml = saved["config"].as_str().unwrap();
    assert!(
        toml.contains("smeter_offset_db = -7.0") && toml.contains("admin_hash"),
        "{toml}"
    );
    assert!(saved["labels"].as_str().unwrap().contains("FT8 here"));

    // change both, then restore
    let mut other = Config::load(&path).unwrap();
    other.kiwi.smeter_offset_db = -20.0;
    other.save(&path).unwrap();
    let dir = path.parent().unwrap();
    std::fs::write(dir.join(&other.markers.file), "khz,name\n").unwrap();

    // a broken one changes nothing
    let mut bad = saved.clone();
    bad["config"] = json!("[radio\nno_such_key = 1\n");
    let r = http(addr, "POST", "/api/admin/restore", Some(&admin), Some(bad)).await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(Config::load(&path).unwrap().kiwi.smeter_offset_db, -20.0);
    // JSON only
    let r = http_raw(
        addr,
        "POST",
        "/api/admin/restore",
        Some(&admin),
        &saved.to_string(),
        "text/plain",
        &[],
    )
    .await;
    assert_eq!(r.status, 415, "{}", r.body);

    let r = http(
        addr,
        "POST",
        "/api/admin/restore",
        Some(&admin),
        Some(saved.clone()),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["labels"], 1);
    let back = Config::load(&path).unwrap();
    assert_eq!(back.kiwi.smeter_offset_db, -7.0);
    assert!(back.auth.admin_hash.is_some());
    let labels = std::fs::read_to_string(dir.join(&back.markers.file)).unwrap();
    assert!(labels.contains("FT8 here"), "{labels}");
    // from a unit with an address this one doesn't have: its own stays
    let mut far = saved;
    let text = far["config"].as_str().unwrap();
    let mut c: Config = Config::parse(text).unwrap();
    c.web.listen = "192.0.2.1:8073".into();
    c.kiwi.smeter_offset_db = -3.0;
    far["config"] = json!(c.to_toml());
    let r = http(addr, "POST", "/api/admin/restore", Some(&admin), Some(far)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let w = r.json()["warnings"].to_string();
    assert!(w.contains("web.listen") && w.contains("kept"), "{w}");
    let back = Config::load(&path).unwrap();
    assert_eq!(back.web.listen, Config::default().web.listen);
    assert_eq!(back.kiwi.smeter_offset_db, -3.0);
    // the login still works (the same hash)
    assert_eq!(
        http(addr, "GET", "/api/admin/backup", Some(&admin), None)
            .await
            .status,
        200
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adc_ban_and_the_info_photo() {
    let path = temp("adcban");
    let mut c = Config::default();
    c.auth.admin_hash = Some(auth::hash(ADMIN_PW));
    let (addr, stop) = start(c, path.clone()).await;
    let r = http(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": ADMIN_PW, "admin": true})),
    )
    .await;
    let admin = r.token();
    for p in ["/api/admin/adc", "/api/admin/sessions/1/ban"] {
        assert_eq!(
            http(addr, "POST", p, None, Some(json!({}))).await.status,
            401,
            "{p}"
        );
    }
    assert_eq!(
        http_raw(
            addr,
            "PUT",
            "/api/admin/info/photo",
            None,
            "x",
            "image/png",
            &[]
        )
        .await
        .status,
        401
    );

    // the ADC's dither and PGA: saved, and shown in the stats
    let r = http(
        addr,
        "POST",
        "/api/admin/adc",
        Some(&admin),
        Some(json!({"dither": true})),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json(), json!({"dither": true, "pga": false}));
    let saved = Config::load(&path).unwrap();
    assert!(saved.radio.adc_dither && !saved.radio.adc_pga);
    let st = http(addr, "GET", "/api/admin/stats", Some(&admin), None)
        .await
        .json();
    assert_eq!(st["hw"]["adc_dither"], true);

    // a listener banned: its address blocked, its session ended, new ones refused
    let mut anon = ws(addr, None).await.unwrap();
    let Some(ServerMsg::Hello { session, .. }) = next_json(&mut anon).await else {
        panic!()
    };
    let r = http(
        addr,
        "POST",
        &format!("/api/admin/sessions/{session}/ban"),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json()["blocked"], "127.0.0.1");
    loop {
        match next_json(&mut anon).await {
            Some(ServerMsg::Error { msg }) if msg.contains("disconnected") => {}
            None => break,
            _ => {}
        }
    }
    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.limits.blocked.len(), 1);
    let mut again = ws(addr, None).await.unwrap();
    assert!(matches!(
        next_json(&mut again).await,
        Some(ServerMsg::Busy { .. })
    ));
    // the admin still gets in
    let mut own = ws(addr, Some(&admin)).await.unwrap();
    assert!(matches!(
        next_json(&mut own).await,
        Some(ServerMsg::Hello { .. })
    ));

    // the info page's photo: not an image refused, a WebP kept and served
    let r = http_raw(
        addr,
        "PUT",
        "/api/admin/info/photo",
        Some(&admin),
        "<svg/>",
        "image/svg+xml",
        &[],
    )
    .await;
    assert_eq!(r.status, 415);
    let webp = "RIFF\0\0\0\0WEBPVP8 test";
    let r = http_raw(
        addr,
        "PUT",
        "/api/admin/info/photo",
        Some(&admin),
        webp,
        "image/webp",
        &[],
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(path.parent().unwrap().join("info-photo.webp").is_file());
    let r = http(addr, "GET", "/api/info/photo", Some(&admin), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("image/webp"));
    assert_eq!(r.body, webp);
    assert_eq!(
        http(addr, "GET", "/api/info", Some(&admin), None)
            .await
            .json()["photo"],
        true
    );
    let r = http(addr, "DELETE", "/api/admin/info/photo", Some(&admin), None).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        http(addr, "GET", "/api/info/photo", Some(&admin), None)
            .await
            .status,
        404
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// API tokens (`doc/api.md` §8.3): the admin makes them; programs use
/// them as `Authorization: Bearer` on HTTP and the WebSocket, within
/// their scope; a revoked token's sessions end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_tokens() {
    let path = temp("tokens");
    let mut c = Config::default();
    c.auth.admin_hash = Some(auth::hash(ADMIN_PW));
    c.auth.listener_hash = Some(auth::hash("radio"));
    let (addr, stop) = start(c, path.clone()).await;
    let admin = http(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": ADMIN_PW, "admin": true})),
    )
    .await
    .token();
    let make = |body: Value| http(addr, "POST", "/api/admin/tokens", Some(&admin), Some(body));
    let rec = make(json!({"name": "recorder", "scope": "listen", "unlimited": true})).await;
    assert_eq!(rec.status, 200, "{}", rec.body);
    let rec = rec.json();
    let listen = rec["token"].as_str().unwrap().to_string();
    assert!(listen.starts_with(auth::TOKEN_PREFIX));
    let read = make(json!({"name": "map", "scope": "read", "expires_days": 30}))
        .await
        .json()["token"]
        .as_str()
        .unwrap()
        .to_string();
    let adm = make(json!({"name": "ops", "scope": "admin"})).await.json()["token"]
        .as_str()
        .unwrap()
        .to_string();
    // names are unique; bad requests are refused
    assert_eq!(
        make(json!({"name": "map", "scope": "read"})).await.status,
        409
    );
    assert_eq!(make(json!({"name": "", "scope": "read"})).await.status, 400);
    assert_eq!(
        make(json!({"name": "x", "scope": "root"})).await.status,
        422
    );
    // the list has no secrets; the file keeps hashes only
    let list = http(addr, "GET", "/api/admin/tokens", Some(&admin), None).await;
    assert_eq!(list.json()["tokens"].as_array().unwrap().len(), 3);
    assert!(!list.body.contains(&listen) && !list.body.contains("hash"));
    let file = std::fs::read_to_string(&path).unwrap();
    assert!(!file.contains(&listen) && file.contains(&auth::token_hash(&listen)));

    let bearer = |t: &str| format!("Bearer {t}");
    let get = |p: &'static str, t: String| async move {
        http_h(addr, "GET", p, None, None, &[("Authorization", &t)])
            .await
            .status
    };
    // read: the public JSON, not the receiver or the admin API
    assert_eq!(get("/api/spots", bearer(&read)).await, 200);
    assert_eq!(get("/api/spots", "Bearer w888_wrong".into()).await, 401);
    assert!(
        ws_h(addr, None, &[("authorization", &bearer(&read))])
            .await
            .unwrap_err()
            .contains("401")
    );
    assert_eq!(get("/api/admin/sessions", bearer(&read)).await, 401);
    // listen: a session, shown with the token's name
    let mut w = ws_h(addr, None, &[("authorization", &bearer(&listen))])
        .await
        .unwrap();
    let Some(ServerMsg::Hello { class, .. }) = next_json(&mut w).await else {
        panic!("no hello")
    };
    assert_eq!(class, "web");
    assert_eq!(get("/api/admin/sessions", bearer(&listen)).await, 401);
    // admin: the admin API
    let s = http_h(
        addr,
        "GET",
        "/api/admin/sessions",
        None,
        None,
        &[("Authorization", &bearer(&adm))],
    )
    .await;
    assert_eq!(s.status, 200);
    assert_eq!(s.json()["sessions"][0]["token"], "recorder");
    // revoked: refused, and its session ends
    let r = http(
        addr,
        "DELETE",
        "/api/admin/tokens/recorder",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let ended = async { while next_json(&mut w).await.is_some() {} };
    tokio::time::timeout(Duration::from_secs(10), ended)
        .await
        .expect("session ended");
    assert!(
        ws_h(addr, None, &[("authorization", &bearer(&listen))])
            .await
            .is_err()
    );
    let r = http(
        addr,
        "DELETE",
        "/api/admin/tokens/recorder",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(r.status, 404);

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// The routes in the source (`.route("PATH", get(..).post(..))`), less
/// Kiwi's: (method, path).
fn source_routes() -> std::collections::BTreeSet<(String, String)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = std::collections::BTreeSet::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|x| x != "rs") || p.ends_with("kiwi.rs") {
            continue;
        }
        let src = std::fs::read_to_string(&p).unwrap();
        for (i, _) in src.match_indices(".route(") {
            let rest = &src[i + 7..];
            let Some(r) = rest.trim_start().strip_prefix('"') else {
                continue; // not a router's route
            };
            let path = &r[..r.find('"').unwrap()];
            // the call's text, to its closing parenthesis
            let mut depth = 1;
            let end = rest
                .char_indices()
                .find(|&(_, c)| {
                    depth += match c {
                        '(' => 1,
                        ')' => -1,
                        _ => 0,
                    };
                    depth == 0
                })
                .unwrap()
                .0;
            let call = &rest[..end];
            for m in ["get", "post", "put", "delete"] {
                let used = call.match_indices(&format!("{m}(")).any(|(k, _)| {
                    k == 0
                        || !call.as_bytes()[k - 1].is_ascii_alphanumeric()
                            && call.as_bytes()[k - 1] != b'_'
                });
                if used {
                    out.insert((m.to_string(), path.to_string()));
                }
            }
        }
    }
    out
}

fn openapi() -> Value {
    serde_json::from_str(web888_web::OPENAPI).unwrap()
}

#[test]
fn openapi_lists_every_route() {
    let doc = openapi();
    let mut described = std::collections::BTreeSet::new();
    for (path, ops) in doc["paths"].as_object().unwrap() {
        for m in ops.as_object().unwrap().keys() {
            described.insert((m.clone(), path.clone()));
        }
    }
    let routes = source_routes();
    assert!(routes.len() > 40, "{} routes found", routes.len());
    let missing: Vec<_> = routes.difference(&described).collect();
    let extra: Vec<_> = described.difference(&routes).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "crates/web/src/openapi.json: not described {missing:?}; not served {extra:?}"
    );
}

/// `v` against the schema `s` of `doc`, strictly: an object's fields must
/// be declared (unless `additionalProperties` allows more).
fn conforms(doc: &Value, s: &Value, v: &Value, at: &str) -> Result<(), String> {
    if let Some(r) = s["$ref"].as_str() {
        let name = r.rsplit('/').next().unwrap();
        return conforms(doc, &doc["components"]["schemas"][name], v, at);
    }
    let types: Vec<&str> = match &s["type"] {
        Value::String(t) => vec![t.as_str()],
        Value::Array(t) => t.iter().filter_map(Value::as_str).collect(),
        _ => return Ok(()), // any
    };
    let is = match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    if !types.contains(&is) && !(is == "integer" && types.contains(&"number")) {
        return Err(format!("{at}: {is}, not {types:?}"));
    }
    if let Some(e) = s["enum"].as_array()
        && !e.contains(v)
    {
        return Err(format!("{at}: {v} not in {e:?}"));
    }
    match v {
        Value::Object(o) => {
            for r in s["required"].as_array().into_iter().flatten() {
                let r = r.as_str().unwrap();
                if !o.contains_key(r) {
                    return Err(format!("{at}: no {r}"));
                }
            }
            for (k, x) in o {
                match s["properties"].get(k) {
                    Some(p) => conforms(doc, p, x, &format!("{at}.{k}"))?,
                    None if s["additionalProperties"] == false => {
                        return Err(format!("{at}.{k}: not described"));
                    }
                    None => {}
                }
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                conforms(doc, &s["items"], x, &format!("{at}[{i}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openapi_describes_the_answers() {
    let path = temp("openapi");
    let mut c = Config::default();
    c.auth.admin_hash = Some(auth::hash(ADMIN_PW));
    c.station.locator = "FN42aa".into();
    c.station.callsign = "N0CALL".into();
    let (addr, stop) = start(c, path).await;
    let login = http(
        addr,
        "POST",
        "/api/login",
        None,
        Some(json!({"password": ADMIN_PW, "admin": true})),
    )
    .await;
    assert!(
        conforms(
            &openapi(),
            &json!({"type": "object"}),
            &login.json(),
            "login"
        )
        .is_ok()
    );
    let token = login.token();

    // what's served is this file, with the version
    let served = http(addr, "GET", "/api/openapi.json", None, None)
        .await
        .json();
    assert_eq!(served["info"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(served["paths"], openapi()["paths"]);

    let doc = openapi();
    let mut checked = 0;
    for (p, ops) in doc["paths"].as_object().unwrap() {
        let Some(op) = ops.get("get") else { continue };
        // not JSON, or not here (a photo, the hardware's)
        if p.contains('{')
            || [
                "/ws",
                "/metrics",
                "/api/info/photo",
                "/api/admin/backup",
                "/api/admin/markers",
            ]
            .contains(&p.as_str())
        {
            continue;
        }
        let url = match p.as_str() {
            "/api/markers" => format!("{p}?lo=7000000&hi=7300000"),
            "/api/bandplan" => format!("{p}?region=1"),
            "/api/propagation/modes" => format!("{p}?from=56.73,37.63&to=60.17,24.94&mhz=4.996"),
            _ => p.clone(),
        };
        let r = http(addr, "GET", &url, Some(&token), None).await;
        if op["tags"][0] == "admin" && r.status == 501 {
            continue; // the OS's parts (updates, the boot loader) aren't here
        }
        assert_eq!(r.status, 200, "{url}: {}", r.body);
        let schema = &op["responses"]["200"]["content"]["application/json"]["schema"];
        if let Err(e) = conforms(&doc, schema, &r.json(), p) {
            panic!("{e}\n{}", r.body);
        }
        checked += 1;
    }
    assert!(checked >= 15, "{checked} answers checked");
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
}
