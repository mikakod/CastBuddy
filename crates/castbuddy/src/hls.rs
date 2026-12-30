//! Reverse proxy for MediaMTX's HLS output.
//!
//! Share links and the dashboard preview both go through here, so viewers
//! only ever talk to CastBuddy: MediaMTX can stay on loopback, needs no CORS
//! exception, and playback works the same natively and inside Docker.

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};

use crate::state::AppState;

/// Query parameters a player has to send back: the session MediaMTX puts into
/// its playlists (since v1.21 every follow-up request without it is refused)
/// and the low-latency reload directives. Nothing else reaches MediaMTX.
const FORWARDED_PARAMS: [&str; 4] = ["session", "_HLS_msn", "_HLS_part", "_HLS_skip"];

/// Fetch one playlist or segment of a live path. None = not available, for
/// whatever reason (offline, expired session, MediaMTX down).
pub async fn fetch(
    state: &AppState,
    path: &str,
    file: &str,
    query: Option<&str>,
) -> Option<reqwest::Response> {
    if !is_media_name(file) {
        return None;
    }
    // Take what is needed and let go of the lock: a low-latency playlist
    // request blocks until the next part exists, and a config change must
    // never have to wait for a viewer.
    let base = {
        let cfg = state.config.read().await;
        cfg.mediamtx.hls_url.trim_end_matches('/').to_string()
    };
    let url = format!("{base}/{path}/{file}{}", forwarded_query(query));
    match state.stream_http.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => Some(resp),
        Ok(resp) => {
            tracing::debug!("hls proxy: {path}/{file} -> {}", resp.status());
            None
        }
        Err(e) => {
            tracing::debug!("hls proxy: {path}/{file} failed: {e}");
            None
        }
    }
}

/// Turn an upstream answer into ours. Live media is never cacheable: a
/// revoked link must stop working everywhere at once.
pub fn respond(content_type: String, body: Body) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        body,
    )
        .into_response()
}

pub fn content_type(resp: &reqwest::Response) -> String {
    resp.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string()
}

/// `?session=…&_HLS_msn=…` for the upstream URL, or "" when there is nothing
/// worth forwarding.
fn forwarded_query(raw: Option<&str>) -> String {
    let kept: Vec<&str> = raw
        .unwrap_or("")
        .split('&')
        .filter(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            FORWARDED_PARAMS.contains(&name)
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    }
}

/// The player session a request belongs to; "" if there is none (yet).
pub fn session_of(query: Option<&str>) -> &str {
    let session = query
        .unwrap_or("")
        .split('&')
        .find_map(|pair| pair.strip_prefix("session="));
    session.filter(|s| s.len() <= 64).unwrap_or("")
}

/// Names MediaMTX uses for playlists, init files, segments and parts: one
/// plain path segment with a media extension.
fn is_media_name(s: &str) -> bool {
    let Some((stem, ext)) = s.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && matches!(ext, "m3u8" | "mp4" | "m4s" | "ts" | "mp")
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '~'))
        && !stem.contains("..")
}

/// A MediaMTX path that is safe to put into an upstream URL: the charset path
/// names use, never a `.`/`..` segment or an empty one.
pub fn is_stream_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|seg| {
            !seg.trim_matches('.').is_empty()
                && !seg.contains("..")
                && seg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '~'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_player_parameters_are_forwarded() {
        // Dropping the session is what broke every share link on v1.21.
        assert_eq!(
            forwarded_query(Some("session=058251e6-956e-4b5f-a91d-0697473faa38")),
            "?session=058251e6-956e-4b5f-a91d-0697473faa38"
        );
        assert_eq!(
            forwarded_query(Some("session=ab&_HLS_msn=12&_HLS_part=3&_HLS_skip=YES")),
            "?session=ab&_HLS_msn=12&_HLS_part=3&_HLS_skip=YES"
        );
        // Credentials and anything unknown stay out, so do smuggled values.
        assert_eq!(forwarded_query(Some("user=a&pass=b&jwt=c")), "");
        assert_eq!(
            forwarded_query(Some("session=a%26user%3Dx&_HLS_msn=1")),
            "?_HLS_msn=1"
        );
        assert_eq!(forwarded_query(None), "");
    }

    #[test]
    fn media_names_and_paths_stay_confined() {
        for ok in [
            "index.m3u8",
            "video1_stream.m3u8",
            "b9d27f_video1_init.mp4",
            "seg-7.ts",
        ] {
            assert!(is_media_name(ok), "{ok}");
        }
        for bad in [
            "", "index", ".m3u8", "../x.mp4", "a/b.mp4", "x.html", "a..b.mp4", "x.mp4?y",
        ] {
            assert!(!is_media_name(bad), "{bad}");
        }
        assert!(is_stream_path("ingest") && is_stream_path("live/guest-1"));
        for bad in ["", "/", "a//b", "..", "a/../b", "a/.", "a b", "...", "a?b"] {
            assert!(!is_stream_path(bad), "{bad}");
        }
    }
}
