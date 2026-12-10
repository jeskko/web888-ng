// SPDX-License-Identifier: GPL-3.0-or-later
//! The system log to the syslog server (`[syslog] system`): on the
//! web888-ng OS image, systemd-netlogd forwards the journal. web888d
//! writes its settings into a drop-in under /run (the root is read-only;
//! written again at every start) and starts, restarts or stops it when
//! they change. web888d's own output stays out (its unit logs as
//! [`OWN_FACILITY`]): its `events` go to the server by themselves, and
//! its spot lines would swamp the rest.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use web888_config::{Config, Syslog, SyslogFormat, SyslogTransport};

/// The facility web888d.service gives web888d's output (`SyslogFacility=`
/// on the OS image), which netlogd leaves out.
pub const OWN_FACILITY: &str = "local7";

const UNIT: &str = "systemd-netlogd.service";

#[derive(Clone, Debug)]
pub struct Paths {
    /// netlogd's unit (it is installed: the OS image has it).
    pub unit: PathBuf,
    /// The drop-in web888d writes.
    pub dropin: PathBuf,
    pub systemctl: PathBuf,
}

impl Default for Paths {
    fn default() -> Self {
        Paths {
            unit: "/usr/lib/systemd/system/systemd-netlogd.service".into(),
            dropin: "/run/systemd/netlogd.conf.d/web888d.conf".into(),
            systemctl: "systemctl".into(),
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Status {
    /// The setting (and a server to send to).
    pub enabled: bool,
    /// netlogd runs with it (or was stopped, when off).
    pub applied: bool,
    pub error: Option<String>,
}

static STATE: Mutex<Option<Status>> = Mutex::new(None);

/// The last application's result (none before the first).
pub fn snapshot() -> Option<Status> {
    STATE.lock().ok()?.clone()
}

/// netlogd's address: `host:port` (port 514 when not given), IPv6 in
/// brackets.
fn address(server: &str) -> String {
    let s = server.trim();
    if let Ok(ip) = s.parse::<std::net::IpAddr>() {
        return std::net::SocketAddr::new(ip, 514).to_string();
    }
    if let Ok(a) = s.parse::<std::net::SocketAddr>() {
        return a.to_string();
    }
    match s.rsplit_once(':') {
        Some((_, p)) if p.parse::<u16>().is_ok() => s.to_string(),
        _ => format!("{s}:514"),
    }
}

/// The drop-in for `c`, none when the system log isn't sent (or the
/// server isn't one host: a line break would add settings of its own).
pub fn dropin(c: &Syslog) -> Option<String> {
    if !c.system || c.server.trim().is_empty() || !c.server_ok() {
        return None;
    }
    let protocol = match c.transport {
        SyslogTransport::Udp => "udp",
        SyslogTransport::Tcp => "tcp",
    };
    // netlogd's BSD format (RFC 3164's, with an RFC 3339 time stamp)
    let format = match c.format {
        SyslogFormat::Rfc5424 => "rfc5424",
        SyslogFormat::Rfc3164 => "rfc3339",
    };
    Some(format!(
        "# web888d's, from [syslog] (system = true): written at its start,\n\
         # gone at a reboot\n\
         [Network]\n\
         Address={}\n\
         Protocol={protocol}\n\
         LogFormat={format}\n\
         # web888d's own output: its events go to the server by themselves\n\
         ExcludeSyslogFacility={OWN_FACILITY}\n",
        address(&c.server)
    ))
}

/// Apply `[syslog] system` now and whenever `[syslog]` changes.
pub async fn run(mut live: watch::Receiver<Arc<Config>>, paths: Paths) {
    let mut last: Option<Option<String>> = None;
    loop {
        let want = dropin(&live.borrow_and_update().syslog);
        if last.as_ref() != Some(&want) {
            let p = paths.clone();
            let w = want.clone();
            let first = last.is_none();
            let r = tokio::task::spawn_blocking(move || apply(&p, w.as_deref(), first))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            match (&r, &want) {
                (Err(e), _) => eprintln!("syslog: the system log: {e}"),
                (Ok(true), Some(_)) => {
                    eprintln!("syslog: the system log goes to the server (systemd-netlogd)")
                }
                (Ok(true), None) => eprintln!("syslog: the system log no longer goes out"),
                (Ok(false), _) => {}
            }
            if let Ok(mut s) = STATE.lock() {
                *s = Some(Status {
                    enabled: want.is_some(),
                    applied: r.is_ok(),
                    error: r.err(),
                });
            }
            last = Some(want);
        }
        if live.changed().await.is_err() {
            return;
        }
    }
}

/// Write or remove the drop-in, and (re)start or stop netlogd. Ok(false):
/// nothing to do (off, and nothing of ours there).
fn apply(p: &Paths, want: Option<&str>, first: bool) -> Result<bool, String> {
    let have = std::fs::read_to_string(&p.dropin).ok();
    match want {
        Some(text) => {
            if !p.unit.is_file() {
                return Err(format!(
                    "no systemd-netlogd here ({} is missing: the web888-ng OS image has it from v0.20.0)",
                    p.unit.display()
                ));
            }
            if have.as_deref() != Some(text) {
                write(&p.dropin, text)?;
            } else if !first {
                return Ok(false);
            }
            systemctl(&p.systemctl, &["restart", UNIT])?;
            Ok(true)
        }
        None => {
            if have.is_none() {
                return Ok(false);
            }
            std::fs::remove_file(&p.dropin).map_err(|e| format!("{}: {e}", p.dropin.display()))?;
            if p.unit.is_file() {
                systemctl(&p.systemctl, &["stop", UNIT])?;
            }
            Ok(true)
        }
    }
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// systemctl, within 20 s.
fn systemctl(bin: &Path, args: &[&str]) -> Result<(), String> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("systemctl: {e}"))?;
    let t0 = std::time::Instant::now();
    let st = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if t0.elapsed() > Duration::from_secs(20) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("systemctl {}: no answer in 20 s", args.join(" ")));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("systemctl: {e}")),
        }
    };
    if st.success() {
        Ok(())
    } else {
        let err = child
            .stderr
            .take()
            .and_then(|o| std::io::read_to_string(o).ok())
            .unwrap_or_default();
        Err(format!("systemctl {}: {}", args.join(" "), err.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(address("192.0.2.10"), "192.0.2.10:514");
        assert_eq!(address("192.0.2.10:1514"), "192.0.2.10:1514");
        assert_eq!(address("2001:db8::1"), "[2001:db8::1]:514");
        assert_eq!(address("[2001:db8::1]:1514"), "[2001:db8::1]:1514");
        assert_eq!(address("logs.example"), "logs.example:514");
        assert_eq!(address("logs.example:601"), "logs.example:601");
    }

    #[test]
    fn the_dropin() {
        let mut c = Syslog::default();
        assert_eq!(dropin(&c), None, "off by default");
        c.system = true;
        assert_eq!(dropin(&c), None, "no server");
        for bad in ["192.0.2.10\nProtocol=tcp", "logs .example", "a\u{1b}b"] {
            c.server = bad.into();
            assert_eq!(dropin(&c), None, "{bad:?}");
        }
        c.server = "192.0.2.10".into();
        let d = dropin(&c).unwrap();
        assert!(d.contains("\nAddress=192.0.2.10:514\n"), "{d}");
        assert!(d.contains("\nProtocol=udp\n") && d.contains("\nLogFormat=rfc5424\n"));
        assert!(d.contains("\nExcludeSyslogFacility=local7\n"));
        c.transport = SyslogTransport::Tcp;
        c.format = SyslogFormat::Rfc3164;
        let d = dropin(&c).unwrap();
        assert!(d.contains("\nProtocol=tcp\n") && d.contains("\nLogFormat=rfc3339\n"));
    }

    /// A fake systemctl: the drop-in written and netlogd restarted, the
    /// same again nothing, off: removed and stopped.
    #[test]
    fn applies_and_undoes() {
        let dir = std::env::temp_dir().join(format!("web888-netlogd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let unit = dir.join("systemd-netlogd.service");
        std::fs::write(&unit, "").unwrap();
        let log = dir.join("calls");
        let fake = dir.join("systemctl");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display()),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = Paths {
            unit,
            dropin: dir.join("conf.d/web888d.conf"),
            systemctl: fake,
        };
        assert_eq!(apply(&p, None, true), Ok(false));
        assert_eq!(apply(&p, Some("A\n"), true), Ok(true));
        assert_eq!(std::fs::read_to_string(&p.dropin).unwrap(), "A\n");
        assert_eq!(apply(&p, Some("A\n"), false), Ok(false));
        assert_eq!(apply(&p, Some("B\n"), false), Ok(true));
        assert_eq!(apply(&p, None, false), Ok(true));
        assert!(!p.dropin.exists());
        let calls = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            calls,
            "restart systemd-netlogd.service\nrestart systemd-netlogd.service\nstop systemd-netlogd.service\n"
        );
        // no netlogd: an error that says so
        std::fs::remove_file(&p.unit).unwrap();
        assert!(
            apply(&p, Some("A\n"), false)
                .unwrap_err()
                .contains("v0.20.0")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
