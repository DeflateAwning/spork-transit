//! The web app, compiled into the binary.

use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

macro_rules! assets {
    ($($path:literal: $mime:literal),* $(,)?) => {
        &[$(($path, $mime, include_bytes!(concat!("../web", $path)))),*]
    };
}

const JS: &str = "text/javascript";
const FILES: &[(&str, &str, &[u8])] = assets! {
    "/index.html": "text/html; charset=utf-8",
    "/style.css": "text/css",
    "/app.js": "text/javascript",
    "/live.js": "text/javascript",
    "/map.js": "text/javascript",
    "/views.js": "text/javascript",
    "/charts.js": "text/javascript",
    "/util.js": "text/javascript",
    "/icon.svg": "image/svg+xml",
    "/manifest.webmanifest": "application/manifest+json",
    "/vendor/maplibre-gl.mjs": "text/javascript",
    "/vendor/maplibre-gl-worker.mjs": "text/javascript",
    "/vendor/maplibre-gl.css": "text/css",
};

/// Alert text comes from the agency; the policy is a second line of defence
/// after sanitising it. Tiles come from OpenFreeMap.
const CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; \
    img-src 'self' data: blob: https://tiles.openfreemap.org; \
    connect-src 'self' https://tiles.openfreemap.org; worker-src 'self' blob:; \
    object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

pub async fn serve(uri: Uri, headers: HeaderMap) -> Response {
    let path = if uri.path() == "/" { "/index.html" } else { uri.path() };
    let Some((_, mime, body)) = FILES.iter().find(|f| f.0 == path) else {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    };
    // Revalidate each time; the tag changes whenever the program is rebuilt.
    let etag = format!("\"{:x}-{:x}\"", fnv(body), body.len());
    let common = [(header::ETAG, etag.clone()), (header::CACHE_CONTROL, "no-cache".into())];
    if headers.get(header::IF_NONE_MATCH).is_some_and(|v| v.as_bytes().ends_with(etag.as_bytes())) {
        return (StatusCode::NOT_MODIFIED, common).into_response();
    }
    let mime = if *mime == JS { "text/javascript; charset=utf-8" } else { mime };
    (
        common,
        [
            (header::CONTENT_TYPE, mime),
            (header::CONTENT_SECURITY_POLICY, CSP),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "strict-origin-when-cross-origin"),
        ],
        *body,
    )
        .into_response()
}

fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3))
}
