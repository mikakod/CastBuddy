//! The web dashboard's files: the copy built into this binary, or those in
//! `web_dist` if that was set to another folder (Docker does) or if there is
//! no copy inside.

use std::path::Path;

use axum::extract::Request;
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use axum::Router;
use tower_http::services::{ServeDir, ServeFile};

/// (path, content), empty if the dashboard was not built before the daemon.
static EMBEDDED: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/dashboard_files.rs"));

pub fn router(web_dist: &str) -> Router {
    let index = Path::new(web_dist).join("index.html");
    // Older versions had no copy inside and needed the files in the default
    // folder. If they are still there, they do not fit this program.
    let chosen = web_dist != crate::config::default_web_dist() || EMBEDDED.is_empty();
    let files = if chosen && index.is_file() {
        Router::new().fallback_service(ServeDir::new(web_dist).fallback(ServeFile::new(index)))
    } else if !EMBEDDED.is_empty() {
        Router::new().fallback(|uri: Uri| async move { embedded(uri.path()) })
    } else {
        tracing::error!("the dashboard is missing: there is no {}", index.display());
        let page = missing_page(&index);
        Router::new().fallback(move || async move { (StatusCode::NOT_FOUND, Html(page)) })
    };
    files.layer(axum::middleware::from_fn(caching))
}

fn embedded(path: &str) -> Response {
    let path = path.trim_start_matches('/');
    let find = |name: &str| EMBEDDED.iter().find(|(n, _)| *n == name);
    // Unknown pages are the app's business; unknown files do not exist.
    match find(path).or_else(|| find("index.html").filter(|_| !path.starts_with("assets/"))) {
        Some((name, content)) => {
            ([(header::CONTENT_TYPE, content_type(name))], *content).into_response()
        }
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

/// Files under /assets/ carry a hash in their name and never change; the
/// page itself must be fresh after an update.
async fn caching(request: Request, next: Next) -> Response {
    let fixed = request.uri().path().starts_with("/assets/");
    let mut resp = next.run(request).await;
    let value = if fixed && resp.status().is_success() {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    resp
}

fn missing_page(index: &Path) -> String {
    let expected = std::path::absolute(index).unwrap_or_else(|_| index.to_path_buf());
    let expected = expected
        .display()
        .to_string()
        .replace('&', "&amp;")
        .replace('<', "&lt;");
    format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>CastBuddy</title>\
         <h1>CastBuddy is running, but its dashboard is missing</h1>\
         <p>There is no <code>{expected}</code> and this binary was built without it.</p>\
         <p>Download a release from <a href=\"https://github.com/mikakod/CastBuddy/releases\">GitHub</a>, or run \
         <code>npm ci &amp;&amp; npm run build</code> in the <code>web</code> folder and start CastBuddy again.</p>\
         </html>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_dashboard_is_explained() {
        let page = missing_page(Path::new("no/such/index.html"));
        assert!(
            page.contains("index.html") && page.contains("npm run build"),
            "{page}"
        );
    }

    #[test]
    fn the_embedded_dashboard_is_complete() {
        // Empty is fine: the daemon can be built without Node.
        let Some((_, index)) = EMBEDDED.iter().find(|(name, _)| *name == "index.html") else {
            assert!(EMBEDDED.is_empty());
            return;
        };
        let index = String::from_utf8_lossy(index);
        for part in index.split('"').filter(|s| s.starts_with("/assets/")) {
            assert_eq!(embedded(part).status(), StatusCode::OK, "{part}");
        }
        assert_eq!(embedded("/").status(), StatusCode::OK);
        assert_eq!(embedded("/assets/nope.js").status(), StatusCode::NOT_FOUND);
    }
}
