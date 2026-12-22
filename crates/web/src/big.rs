// SPDX-License-Identifier: GPL-3.0-or-later
//! Large answers without a stall. The web server has one thread, which
//! also sends every listener's audio: what takes it a second (thousands of
//! spots as JSON on the unit, then gzip) is a second without sound for all
//! of them. So such an answer is made and compressed on the blocking pool,
//! one at a time. (Compressing it in pieces on the web's thread, with
//! yields, isn't enough: wakes from other threads, as the audio's, wait
//! dozens of turns while that thread has something to do.)

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::io::Write;

/// One large answer being made at a time: the CPU has the receivers' and
/// decoders' work to do.
static ONE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// What `make` returns, as a JSON answer to a request with these headers.
pub async fn json<T: serde::Serialize>(
    request: &HeaderMap,
    make: impl FnOnce() -> T + Send + 'static,
) -> Response {
    let gzip = takes_gzip(request);
    let _one = ONE.acquire().await;
    let made = tokio::task::spawn_blocking(move || {
        let v = serde_json::to_vec(&make())?;
        if !gzip {
            return Ok(v);
        }
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&v)?;
        z.finish()
    })
    .await;
    let Ok(Ok(body)) = made else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut r = (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::VARY, "accept-encoding"),
        ],
        body,
    )
        .into_response();
    // (the router's compression leaves an answer with an encoding alone)
    let encoding = if gzip { "gzip" } else { "identity" };
    r.headers_mut().insert(
        header::CONTENT_ENCODING,
        header::HeaderValue::from_static(encoding),
    );
    r
}

/// The client takes gzip (`Accept-Encoding`).
fn takes_gzip(h: &HeaderMap) -> bool {
    h.get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| {
            let mut p = v.split(';').map(str::trim);
            let name = p.next().unwrap_or_default();
            let q = p.find_map(|q| q.strip_prefix("q=")?.parse::<f32>().ok());
            name.eq_ignore_ascii_case("gzip") && q != Some(0.0)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn accept(v: &'static str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT_ENCODING, v.parse().unwrap());
        h
    }

    #[test]
    fn who_takes_gzip() {
        for v in ["gzip", "gzip, deflate, br", "br;q=1.0, GZIP;q=0.5"] {
            assert!(takes_gzip(&accept(v)), "{v}");
        }
        for v in ["identity", "br", "gzip;q=0", "gzip; q=0.0"] {
            assert!(!takes_gzip(&accept(v)), "{v}");
        }
        assert!(!takes_gzip(&HeaderMap::new()));
    }

    /// Made and compressed off the web's thread, once.
    #[tokio::test]
    async fn a_large_answer() {
        use tower::ServiceExt;
        let want = serde_json::to_vec(&vec![7u32; 50_000]).unwrap();
        for enc in ["gzip", "identity"] {
            let here = std::thread::current().id();
            let app = axum::Router::new()
                .fallback(move |h: HeaderMap| async move {
                    json(&h, move || {
                        assert_ne!(std::thread::current().id(), here);
                        vec![7u32; 50_000]
                    })
                    .await
                })
                .layer(tower_http::compression::CompressionLayer::new());
            let q = axum::http::Request::get("/").header("accept-encoding", enc);
            let r = app
                .oneshot(q.body(axum::body::Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
            assert_eq!(r.headers()["content-type"], "application/json");
            assert_eq!(r.headers()["content-encoding"], enc);
            let b = axum::body::to_bytes(r.into_body(), usize::MAX)
                .await
                .unwrap();
            let mut got = Vec::new();
            if enc == "gzip" {
                flate2::read::GzDecoder::new(&b[..])
                    .read_to_end(&mut got)
                    .unwrap();
            } else {
                got = b.to_vec();
            }
            assert!(got == want, "{enc}");
        }
    }
}
