// SPDX-License-Identifier: GPL-3.0-or-later
//! `[web]` settings that would leave the receiver without its pages: an
//! address it doesn't have, a port in use, a certificate that doesn't
//! load. Web888d stops at such a one when it starts, and the admin page
//! that could correct it is gone, so they are refused when saved
//! ([`check`]). Safe mode starts with them put right ([`rescue`]).

use crate::tls::{self, Tls};
use std::net::{SocketAddr, TcpListener, ToSocketAddrs};
use std::path::Path;
use web888_config::Web;

/// The address and port safe mode falls back to.
pub const FALLBACK: &str = "0.0.0.0:8073";

fn port(listen: &str) -> Option<u16> {
    let p = listen.rsplit_once(':')?.1.parse().ok()?;
    (p != 0).then_some(p)
}

/// Whether web888d could start its pages with `new`. `file` is what the
/// configuration file has now, `running` what this server runs with: the
/// ports of both count as its own. May block (a host name is looked up).
pub fn check(new: &Web, file: &Web, running: &Web) -> Result<(), String> {
    if !new.enabled {
        return Ok(());
    }
    listen_ok(&new.listen, &[&file.listen, &running.listen])
        .map_err(|e| format!("web.listen: {:?}: {e}", new.listen))?;
    if let t @ Tls::Files { .. } = Tls::from_config(new)? {
        tls::acceptor(&t).map_err(|e| format!("web.tls_cert, web.tls_key: {e}"))?;
    }
    if new.ui_dir != file.ui_dir && !has_ui(&new.ui_dir) {
        return Err(format!(
            "web.ui_dir: no index.html in {}",
            new.ui_dir.display()
        ));
    }
    Ok(())
}

fn has_ui(dir: &Path) -> bool {
    dir.join("index.html").is_file()
}

fn listen_ok(listen: &str, ours: &[&str]) -> Result<(), String> {
    let Some(p) = port(listen) else {
        return Err(format!("not an address and port, as {FALLBACK}"));
    };
    let addrs: Vec<SocketAddr> = listen
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .collect();
    // this server holds its own port: there only the address is tried
    let try_port = if ours.iter().any(|o| port(o) == Some(p)) {
        0
    } else {
        p
    };
    let mut err = "no such address".to_string();
    for a in addrs {
        match TcpListener::bind((a.ip(), try_port)) {
            Ok(_) => return Ok(()),
            Err(e) => err = e.to_string(),
        }
    }
    Err(err)
}

/// `[web]` for safe mode, whose use is to reach the pages: served, on all
/// addresses (the port as set, if it is one), with the files there are.
pub fn rescue(w: &mut Web) {
    w.enabled = true;
    let any = w
        .listen
        .parse::<SocketAddr>()
        .is_ok_and(|a| a.ip().is_unspecified() && a.port() != 0);
    if !any {
        let l = match port(&w.listen) {
            Some(p) => format!("0.0.0.0:{p}"),
            None => FALLBACK.into(),
        };
        eprintln!("safe mode: web.listen {:?}: using {l}", w.listen);
        w.listen = l;
    }
    let default = Web::default().ui_dir;
    if !has_ui(&w.ui_dir) && has_ui(&default) {
        eprintln!(
            "safe mode: no UI files in {}: using {}",
            w.ui_dir.display(),
            default.display()
        );
        w.ui_dir = default;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use web888_config::TlsMode;

    fn web(listen: &str) -> Web {
        Web {
            listen: listen.into(),
            ..Web::default()
        }
    }

    #[test]
    fn listen_addresses() {
        let d = web("0.0.0.0:8073");
        let ok = |l: &str| check(&web(l), &d, &d);
        assert_eq!(ok("0.0.0.0:8073"), Ok(()));
        assert_eq!(ok("127.0.0.1:8073"), Ok(()));
        // no port, not an address, an address of nobody (TEST-NET-1)
        for bad in [
            "",
            "8073",
            "0.0.0.0",
            "0.0.0.0:0",
            "0.0.0.0:80730",
            "0.0.0.300:8073",
            "192.0.2.1:8073",
        ] {
            let e = ok(bad).unwrap_err();
            assert!(e.starts_with("web.listen: "), "{bad}: {e}");
        }
        // a port another program has; its own is fine
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let taken = l.local_addr().unwrap().to_string();
        assert!(ok(&taken).is_err());
        assert_eq!(check(&web(&taken), &d, &web(&taken)), Ok(()));
        // not served: nothing to check
        let off = Web {
            enabled: false,
            ..web("")
        };
        assert_eq!(check(&off, &d, &d), Ok(()));
    }

    #[test]
    fn certificates_must_load_and_match() {
        let dir = std::env::temp_dir().join(format!("web888-webcheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ((c1, k1), (_, k2)) = (tls::self_signed().unwrap(), tls::self_signed().unwrap());
        for (n, s) in [("c1", &c1), ("k1", &k1), ("k2", &k2)] {
            std::fs::write(dir.join(n), s).unwrap();
        }
        let d = web("0.0.0.0:8073");
        let files = |c: Option<&str>, k: Option<&str>| {
            let w = Web {
                tls: TlsMode::Files,
                tls_cert: c.map(|n| dir.join(n)),
                tls_key: k.map(|n| dir.join(n)),
                ..d.clone()
            };
            check(&w, &d, &d)
        };
        assert_eq!(files(Some("c1"), Some("k1")), Ok(()));
        assert!(files(Some("c1"), Some("k2")).is_err(), "another's key");
        assert!(files(Some("k1"), Some("k1")).is_err(), "no certificate");
        assert!(files(Some("none"), Some("k1")).is_err());
        assert!(files(Some("c1"), None).is_err());
        assert!(files(None, None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_new_ui_dir_needs_the_ui() {
        let d = web("0.0.0.0:8073");
        let w = Web {
            ui_dir: "/nonexistent".into(),
            ..d.clone()
        };
        assert!(check(&w, &d, &d).is_err());
        // as the file has it already: not this save's
        assert_eq!(check(&w, &w, &d), Ok(()));
    }

    #[test]
    fn safe_mode_listens_everywhere() {
        for (from, to) in [
            ("0.0.0.0:8073", "0.0.0.0:8073"),
            ("[::]:80", "[::]:80"),
            ("192.0.2.1:8074", "0.0.0.0:8074"),
            ("127.0.0.1:80", "0.0.0.0:80"),
            ("nonsense", FALLBACK),
            ("0.0.0.0:0", FALLBACK),
        ] {
            let mut w = Web {
                enabled: false,
                ..web(from)
            };
            rescue(&mut w);
            assert!(w.enabled);
            assert_eq!(w.listen, to, "{from}");
        }
    }
}
