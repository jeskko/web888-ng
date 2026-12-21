// SPDX-License-Identifier: GPL-3.0-or-later
//! TLS certificate: configured files, or a self-signed one generated on
//! first start and kept in the state directory (so browsers' exceptions
//! survive restarts).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use web888_config::TlsMode;

#[derive(Clone, Debug)]
pub enum Tls {
    /// Plain HTTP only.
    Off,
    /// Self-signed, stored as `cert.pem`/`key.pem` under the directory.
    SelfSigned(PathBuf),
    Files {
        cert: PathBuf,
        key: PathBuf,
    },
}

impl Tls {
    pub fn from_config(w: &web888_config::Web) -> Result<Tls, String> {
        Ok(match w.tls {
            TlsMode::Off => Tls::Off,
            TlsMode::SelfSigned => Tls::SelfSigned(w.state_dir.clone()),
            TlsMode::Files => {
                let file = |p: &Option<PathBuf>, key: &str| {
                    p.clone().ok_or(format!("tls = \"files\" needs {key}"))
                };
                Tls::Files {
                    cert: file(&w.tls_cert, "tls_cert")?,
                    key: file(&w.tls_key, "tls_key")?,
                }
            }
        })
    }
}

type AnyResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn hostname() -> Option<String> {
    let h = std::fs::read_to_string("/proc/sys/kernel/hostname").ok()?;
    let h = h.trim();
    (!h.is_empty()).then(|| h.to_string())
}

/// A new self-signed certificate and key (PEM).
pub fn self_signed() -> AnyResult<(String, String)> {
    let mut names = vec!["localhost".to_string(), "127.0.0.1".into(), "::1".into()];
    if let Some(h) = hostname() {
        names.push(format!("{h}.local"));
        names.push(h);
    }
    let mut params = rcgen::CertificateParams::new(names)?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "web888d (self-signed)");
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    Ok((cert.pem(), key.serialize_pem()))
}

/// Read the stored self-signed pair, or make and store one (also when the
/// stored one can't be used: cut short by a power loss, say). If the
/// directory isn't writable, the new pair lives only in memory (and
/// browsers ask again after each restart).
fn load_or_create(dir: &Path) -> AnyResult<(String, String)> {
    let (cp, kp) = (dir.join("cert.pem"), dir.join("key.pem"));
    if let (Ok(c), Ok(k)) = (std::fs::read_to_string(&cp), std::fs::read_to_string(&kp)) {
        match server_config(&c, &k) {
            Ok(_) => {
                owner_only(&kp);
                return Ok((c, k));
            }
            Err(e) => eprintln!(
                "web: the self-signed certificate in {} can't be used ({e}): making a new one",
                dir.display()
            ),
        }
    }
    let (c, k) = self_signed()?;
    let stored = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&cp, &c))
        .and_then(|()| {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&kp)?
                .write_all(k.as_bytes())
        })
        .map(|()| owner_only(&kp));
    match stored {
        Ok(()) => eprintln!("web: new self-signed certificate in {}", dir.display()),
        Err(e) => eprintln!(
            "web: self-signed certificate not stored ({}: {e}); browsers will ask again after a restart",
            dir.display()
        ),
    }
    Ok((c, k))
}

/// The private key readable by its owner only, also a file that was
/// there with a wider mode (`mode` applies only when a file is created).
fn owner_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(m) = std::fs::metadata(path) else {
        return;
    };
    if m.permissions().mode() & 0o077 != 0
        && let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    {
        eprintln!("web: {}: {e}", path.display());
    }
}

pub fn acceptor(tls: &Tls) -> AnyResult<Option<TlsAcceptor>> {
    let (cert, key) = match tls {
        Tls::Off => return Ok(None),
        Tls::SelfSigned(dir) => load_or_create(dir)?,
        Tls::Files { cert, key } => (
            std::fs::read_to_string(cert).map_err(|e| format!("{}: {e}", cert.display()))?,
            std::fs::read_to_string(key).map_err(|e| format!("{}: {e}", key.display()))?,
        ),
    };
    Ok(Some(TlsAcceptor::from(Arc::new(server_config(
        &cert, &key,
    )?))))
}

/// A certificate (chain) and its key (PEM), when they load and match.
fn server_config(cert: &str, key: &str) -> AnyResult<ServerConfig> {
    let certs = CertificateDer::pem_slice_iter(cert.as_bytes()).collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes())?;
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    // WebSockets need HTTP/1.1 (hyper has no RFC 8441 extended CONNECT here)
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_signed_pair_is_reused() {
        let dir = std::env::temp_dir().join(format!("web888-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = load_or_create(&dir).unwrap();
        let b = load_or_create(&dir).unwrap();
        assert_eq!(a, b);
        assert!(acceptor(&Tls::SelfSigned(dir.clone())).unwrap().is_some());
        // a damaged one, or a key that isn't its own, is replaced
        for (cert, key) in [
            (&a.0[..100], &a.1[..]),
            (&a.0, ""),
            (&a.0, &self_signed().unwrap().1),
        ] {
            std::fs::write(dir.join("cert.pem"), cert).unwrap();
            std::fs::write(dir.join("key.pem"), key).unwrap();
            assert!(acceptor(&Tls::SelfSigned(dir.clone())).unwrap().is_some());
            let new = load_or_create(&dir).unwrap();
            assert_ne!(new, a);
            assert_eq!(new, load_or_create(&dir).unwrap());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
