//! The dashboard's REST API. It has no login: it is only reachable from this
//! machine, and `guard` keeps websites open in a local browser out.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use axum::extract::{Extension, Path, Query, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::access::ClientIp;
use crate::config::{unix_now, Config, Destination, MediaMtxMode, PublishKey, Share};
use crate::player::Tools;
use crate::state::{internal, ApiError, SharedState};

/// Handlers here are all quick (local API + loopback MediaMTX); a ceiling
/// stops a wedged upstream from pinning dashboard requests open forever.
const API_TIMEOUT: Duration = Duration::from_secs(30);

pub fn router(state: SharedState, web_dist: &str) -> Router {
    let api = Router::new()
        .route("/status", get(status))
        .route("/config", get(get_config))
        .route(
            "/destinations",
            get(list_destinations).post(create_destination),
        )
        .route(
            "/destinations/{id}",
            axum::routing::put(update_destination).delete(delete_destination),
        )
        .route(
            "/destinations/{id}/enable",
            post(enable_destination).put(enable_destination),
        )
        .route("/destinations/{id}/disable", post(disable_destination))
        .route("/sources", get(sources))
        .route("/sources/vlc", get(vlc_command))
        .route(
            "/publish-keys",
            get(list_publish_keys).post(create_publish_key),
        )
        .route("/publish-keys/{id}", delete(delete_publish_key))
        .route("/publish-keys/{id}/enable", post(enable_publish_key))
        .route("/publish-keys/{id}/disable", post(disable_publish_key))
        .route("/shares", get(list_shares).post(create_share))
        .route("/shares/{id}", delete(delete_share))
        .route("/preview/{*path}", post(preview_whep))
        .route("/hls/{*path}", get(preview_hls))
        .route("/mediamtx/restart", post(restart_mediamtx))
        .route("/player/status", get(player_status))
        .route("/player/browse", get(player_browse))
        .route("/player/play", post(player_play))
        .route("/player/pause", post(player_pause))
        .route("/player/resume", post(player_resume))
        .route("/player/seek", post(player_seek))
        .route("/player/stop", post(player_stop))
        .route("/player/monitor", post(player_monitor))
        .fallback(|| async { (StatusCode::NOT_FOUND, "no such API endpoint") })
        .layer(axum::middleware::from_fn(api_timeout))
        .layer(axum::middleware::from_fn(api_access_log))
        .with_state(state.clone());

    Router::new()
        .nest("/api/v1", api)
        .merge(crate::dashboard::router(web_dist))
        .layer(axum::middleware::from_fn(security_headers))
        .layer(axum::middleware::from_fn_with_state(state, guard))
}

// ---------- keeping websites out ----------
//
// The API has no login, so the loopback bind is its boundary - but every
// website open in a browser on this machine is inside it. Two checks keep
// them out:
// - Host: a site that points its own name at 127.0.0.1 (DNS rebinding) would
//   be same-origin with the dashboard, but still sends its own name;
// - Sec-Fetch-Site / Origin: any other site can send requests here without
//   seeing the answer ("stop the player", "delete that key"). Browsers say
//   where a request comes from, and scripts cannot change that.

async fn guard(
    State(state): State<SharedState>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let headers = request.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let problem = if !host_allowed(host) {
        Some("open the dashboard as http://127.0.0.1 or http://localhost; it does not answer to other names")
    } else if request.uri().path().starts_with("/api") && from_another_site(headers, host) {
        Some("requests from other websites are not allowed")
    } else {
        None
    };
    let Some(problem) = problem else {
        return next.run(request).await;
    };
    let ip = request.extensions().get::<ClientIp>().copied();
    if ip.is_none_or(|ip| {
        state
            .access
            .first("guard", ip, problem, Duration::from_secs(60))
    }) {
        tracing::warn!(
            target: "access",
            "dashboard: refused {} {} (Host {host:?}, Origin {:?}): {problem}",
            request.method(), request.uri().path(), request.headers().get(header::ORIGIN)
        );
    }
    (StatusCode::FORBIDDEN, problem).into_response()
}

/// True for the names a browser on this machine uses. The port does not
/// matter: it differs behind `ssh -L` or a Docker port mapping, and a website
/// cannot fake the name in front of it.
fn host_allowed(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let name = match host.rsplit_once(':') {
        Some((name, port))
            if !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && !name.ends_with(':') =>
        {
            name
        }
        _ => host.as_str(),
    };
    matches!(name, "127.0.0.1" | "localhost" | "[::1]" | "::1")
}

/// True if a browser says that this request was made by some other website.
/// Programs like curl send neither header and are welcome.
fn from_another_site(headers: &HeaderMap, host: &str) -> bool {
    let value = |name: HeaderName| headers.get(name).map(|v| v.to_str().unwrap_or("?"));
    match value(HeaderName::from_static("sec-fetch-site")) {
        Some(site) => !matches!(site, "same-origin" | "none"),
        // Browsers from before 2023.
        None => value(header::ORIGIN).is_some_and(|origin| {
            let from = origin
                .strip_prefix("http://")
                .or_else(|| origin.strip_prefix("https://"));
            !from.is_some_and(|from| from.eq_ignore_ascii_case(host))
        }),
    }
}

async fn security_headers(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let api = request.uri().path().starts_with("/api");
    let mut resp = next.run(request).await;
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("x-frame-options", "DENY"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
             img-src 'self' data:; media-src 'self' blob:; worker-src 'self' blob:; base-uri 'none'; \
             form-action 'self'; frame-ancestors 'none'",
        ),
    ] {
        resp.headers_mut().insert(HeaderName::from_static(name), HeaderValue::from_static(value));
    }
    if api {
        // Replies contain keys; they do not belong in a cache on disk.
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    resp
}

async fn api_timeout(request: axum::extract::Request, next: axum::middleware::Next) -> Response {
    match tokio::time::timeout(API_TIMEOUT, next.run(request)).await {
        Ok(resp) => resp,
        Err(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            "this took too long and was given up",
        )
            .into_response(),
    }
}

/// Dashboard access log: changes at info with the caller's address. What the
/// page polls stays at debug so the log remains readable.
async fn api_access_log(
    Extension(ip): Extension<ClientIp>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let start = Instant::now();
    let resp = next.run(request).await;
    let (status, ms) = (resp.status(), start.elapsed().as_millis());
    if method == axum::http::Method::GET {
        tracing::debug!(target: "access", "{method} {path} {status} ip={ip} {ms}ms");
    } else {
        tracing::info!(target: "access", "{method} {path} {status} ip={ip} {ms}ms");
    }
    resp
}

// ---------- status ----------

#[derive(Serialize)]
struct StatusReply {
    version: &'static str,
    /// Problems with the config or a listener, in plain words.
    warnings: Vec<String>,
    mediamtx_reachable: bool,
    mediamtx_error: Option<String>,
    mediamtx_mode: MediaMtxMode,
    /// Running in Docker: there is no screen, and OBS is on the outside.
    in_container: bool,
    /// The stream that relays and the preview follow.
    ingest_live: bool,
    ingest_path: Option<String>,
    /// Everything that is being published right now.
    live_paths: Vec<LivePath>,
    /// Port of the public share listener (shares: /watch/… and /d/…).
    public_port: u16,
    /// What share links start with, e.g. "https://example.com"; null = the
    /// dashboard's own hostname + `public_port`.
    share_base: Option<String>,
    /// True if share links only work on this machine so far.
    shares_local_only: bool,
    /// Viewers per share link (only links somebody is watching).
    share_viewers: HashMap<String, usize>,
    destinations: Vec<DestinationStatus>,
}

#[derive(Serialize)]
struct LivePath {
    path: String,
    /// People watching through share links.
    viewers: usize,
}

#[derive(Serialize)]
struct DestinationStatus {
    #[serde(flatten)]
    destination: Destination,
    /// The URL without anything secret in it.
    shown_url: String,
    state: &'static str,
    last_error: Option<String>,
    logs: Vec<String>,
}

async fn status(State(state): State<SharedState>) -> Json<StatusReply> {
    let cfg = state.config.read().await.clone();
    let live = state.live();
    let managed = cfg.mediamtx.mode == MediaMtxMode::Managed;
    // "It is not running, because ..." beats "it does not answer".
    let mediamtx_error = state.managed.trouble().filter(|_| managed).or(live.error);
    let live_paths = live.streams.iter().map(|p| LivePath {
        path: p.name.clone(),
        viewers: state.viewers.of_stream(&p.name),
    });
    let share_viewers = cfg
        .shares
        .iter()
        .map(|s| (s.id.clone(), state.viewers.of_share(&s.id)))
        .filter(|(_, n)| *n > 0);
    let relays = state.fanout.lock().await;
    let destinations = cfg.destinations.iter().map(|d| {
        let relay = relays.get(&d.id);
        DestinationStatus {
            shown_url: crate::fanout::shown_url(&d.url),
            state: relay.map_or("stopped", |r| r.status.as_str()),
            last_error: relay.and_then(|r| r.last_error.clone()),
            logs: relay.map(|r| r.logs.lines()).unwrap_or_default(),
            destination: d.clone(),
        }
    });
    Json(StatusReply {
        version: env!("CARGO_PKG_VERSION"),
        warnings: state.warnings(),
        mediamtx_reachable: mediamtx_error.is_none(),
        mediamtx_error,
        mediamtx_mode: cfg.mediamtx.mode,
        in_container: crate::platform::in_container(),
        ingest_live: live.source.is_some(),
        live_paths: live_paths.collect(),
        ingest_path: live.source,
        public_port: cfg.server.public_port,
        share_base: cfg.server.share_base_url(),
        shares_local_only: cfg.server.shares_local_only(),
        share_viewers: share_viewers.collect(),
        destinations: destinations.collect(),
    })
}

// ---------- config ----------

async fn get_config(State(state): State<SharedState>) -> Json<Config> {
    Json(state.config.read().await.clone())
}

// ---------- destinations ----------

async fn list_destinations(State(state): State<SharedState>) -> Json<Vec<Destination>> {
    Json(state.config.read().await.destinations.clone())
}

#[derive(Deserialize)]
struct DestinationInput {
    name: String,
    url: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    accept_any_certificate: bool,
}

impl DestinationInput {
    fn checked(self) -> Result<Self, ApiError> {
        let (name, url, key) = (self.name.trim(), self.url.trim(), self.key.trim());
        validate_name(name)?;
        let parsed = url.parse::<reqwest::Url>().ok();
        if !parsed.is_some_and(|u| {
            matches!(u.scheme(), "rtmp" | "rtmps") && u.host_str().is_some_and(|h| !h.is_empty())
        }) {
            return Err(bad_request(
                "the URL must look like rtmp://host/app or rtmps://host/app",
            ));
        }
        if url
            .chars()
            .chain(key.chars())
            .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(bad_request(
                "the URL and the key must not contain spaces or line breaks",
            ));
        }
        Ok(Self {
            name: name.into(),
            url: url.into(),
            key: key.into(),
            ..self
        })
    }
}

fn bad_request(message: impl Into<String>) -> ApiError {
    (StatusCode::BAD_REQUEST, message.into())
}

fn not_found(what: &str) -> ApiError {
    (StatusCode::NOT_FOUND, format!("{what} not found"))
}

/// A live target becomes one segment of the HLS proxy's upstream URL, so it
/// must stay a single path segment: no slashes, no `..`, never an all-dot
/// name (`.` collapses to the media root when the URL is normalized).
fn valid_live_target(target: &str) -> bool {
    !target.is_empty()
        && !target.contains("..")
        && !target.trim_matches('.').is_empty()
        && target
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.~".contains(c))
}

/// Names end up in the log; control characters could forge log lines.
fn validate_name(name: &str) -> Result<(), ApiError> {
    if name.is_empty() || name.chars().count() > 64 {
        return Err(bad_request("the name must have 1 to 64 characters"));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(bad_request("the name must not contain control characters"));
    }
    Ok(())
}

fn slugify(name: &str) -> String {
    let base: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if base.is_empty() {
        "stream".into()
    } else {
        base
    }
}

/// `name`, or `name-2`, `name-3`, ... - whichever nobody uses yet.
fn unique_id(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let base = slugify(name);
    std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|id| !taken(id))
        .expect("endless iterator")
}

async fn create_destination(
    State(state): State<SharedState>,
    Json(input): Json<DestinationInput>,
) -> Result<impl IntoResponse, ApiError> {
    let input = input.checked()?;
    let dest = state
        .edit_config(|cfg| {
            let id = unique_id(&input.name, |id| {
                cfg.destinations.iter().any(|d| d.id == id)
            });
            let dest = Destination {
                id,
                name: input.name,
                url: input.url,
                key: input.key,
                enabled: false,
                accept_any_certificate: input.accept_any_certificate,
            };
            cfg.destinations.push(dest.clone());
            Ok(dest)
        })
        .await?;
    Ok((StatusCode::CREATED, Json(dest)))
}

/// Change one destination and let its relay follow at once.
async fn edit_destination(
    state: &SharedState,
    id: &str,
    change: impl FnOnce(&mut Destination),
) -> Result<Json<Destination>, ApiError> {
    let dest = state
        .edit_config(|cfg| {
            let dest = cfg
                .destinations
                .iter_mut()
                .find(|d| d.id == id)
                .ok_or_else(|| not_found("destination"))?;
            change(dest);
            Ok(dest.clone())
        })
        .await?;
    crate::fanout::check_relays(state).await;
    Ok(Json(dest))
}

async fn update_destination(
    State(state): State<SharedState>,
    Path(id): Path<String>,
    Json(input): Json<DestinationInput>,
) -> Result<Json<Destination>, ApiError> {
    let input = input.checked()?;
    edit_destination(&state, &id, |d| {
        (d.name, d.url, d.key) = (input.name, input.url, input.key);
        d.accept_any_certificate = input.accept_any_certificate;
    })
    .await
}

async fn enable_destination(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<Json<Destination>, ApiError> {
    edit_destination(&state, &id, |d| d.enabled = true).await
}

async fn disable_destination(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<Json<Destination>, ApiError> {
    edit_destination(&state, &id, |d| d.enabled = false).await
}

async fn delete_destination(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .edit_config(|cfg| remove(&mut cfg.destinations, |d| d.id == id, "destination"))
        .await?;
    crate::fanout::check_relays(&state).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Remove and return the one item that matches.
fn remove<T>(list: &mut Vec<T>, wanted: impl Fn(&T) -> bool, what: &str) -> Result<T, ApiError> {
    let at = list
        .iter()
        .position(wanted)
        .ok_or_else(|| not_found(what))?;
    Ok(list.remove(at))
}

// ---------- sources ----------

#[derive(Serialize)]
struct SourcesReply {
    /// What to enter in OBS on this machine: "Server" and "Stream Key".
    obs_url: String,
    obs_key: &'static str,
    /// Whether RTMPS (rtmps:// :1936) is enabled.
    rtmps: bool,
    /// From where a stream key can be used: "local", "network", "internet".
    guest_reach: &'static str,
}

async fn sources(State(state): State<SharedState>) -> Json<SourcesReply> {
    let cfg = state.config.read().await;
    Json(SourcesReply {
        obs_url: cfg.mediamtx.local_ingest_url(),
        obs_key: crate::config::INGEST_PATH,
        rtmps: cfg.mediamtx.tls_enabled(),
        guest_reach: cfg.mediamtx.guest_reach(),
    })
}

#[derive(Deserialize)]
struct VlcParams {
    file: Option<String>,
}

async fn vlc_command(
    State(state): State<SharedState>,
    Query(params): Query<VlcParams>,
) -> Json<serde_json::Value> {
    let cfg = state.config.read().await;
    // VLC runs on this machine, so it always uses the local ingest.
    let url = format!(
        "{}/{}",
        cfg.mediamtx.local_ingest_url(),
        crate::config::INGEST_PATH
    );
    let file = params
        .file
        .unwrap_or_else(|| "C:\\path\\to\\video.mkv".into());
    // -A dummy: no local audio; sout still carries full-volume audio.
    let command = format!(
        "vlc \"{file}\" -A dummy --sout \"#transcode{{vcodec=h264,vb=4000,scale=Auto,acodec=mp4a,ab=128,channels=2,samplerate=44100}}:std{{access=rtmp,mux=flv,url={url}}}\""
    );
    Json(
        serde_json::json!({ "command": command, "note": "VLC plays silently on your PC; the stream gets full-volume audio." }),
    )
}

// ---------- webrtc preview (WHEP proxy) ----------

async fn preview_whep(
    State(state): State<SharedState>,
    Path(rest): Path<String>,
    body: String,
) -> Result<Response, ApiError> {
    // The path goes straight into an upstream URL.
    if !crate::hls::is_stream_path(&rest) {
        return Err(bad_request("invalid stream path"));
    }
    let base = state.config.read().await.mediamtx.local_webrtc_url();
    let request = state
        .http
        .post(format!("{base}/{rest}/whep"))
        .header(header::CONTENT_TYPE, "application/sdp")
        .body(body);
    let bad_gateway = |e| {
        (
            StatusCode::BAD_GATEWAY,
            format!("WebRTC is not available: {e}"),
        )
    };
    let resp = request.send().await.map_err(bad_gateway)?;
    let status = resp.status();
    let answer = resp.text().await.map_err(bad_gateway)?;
    Ok((status, [(header::CONTENT_TYPE, "application/sdp")], answer).into_response())
}

/// HLS for the dashboard preview, on the dashboard's own origin: MediaMTX
/// needs no CORS exception (which would let any website read the stream), and
/// it works in Docker, where MediaMTX's ports are not published.
async fn preview_hls(
    State(state): State<SharedState>,
    Path(rest): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiError> {
    let (path, file) = rest
        .rsplit_once('/')
        .filter(|(path, _)| crate::hls::is_stream_path(path))
        .ok_or_else(|| bad_request("invalid stream path"))?;
    let resp = crate::hls::fetch(&state, path, file, query.as_deref())
        .await
        .ok_or_else(|| not_found("stream"))?;
    let content_type = crate::hls::content_type(&resp);
    Ok(crate::hls::respond(
        content_type,
        axum::body::Body::from_stream(resp.bytes_stream()),
    ))
}

// ---------- mediamtx management ----------

/// Restart MediaMTX, with whatever castbuddy.toml says by now.
async fn restart_mediamtx(State(state): State<SharedState>) -> Result<StatusCode, ApiError> {
    if state.config.read().await.mediamtx.mode != MediaMtxMode::Managed {
        return Err(bad_request(
            "MediaMTX runs on its own here (mode = \"external\"); restart it there",
        ));
    }
    if state.reload_config().await? {
        tracing::info!("picked up the edited config");
        if state.config.read().await.mediamtx.mode != MediaMtxMode::Managed {
            return Err((
                StatusCode::CONFLICT,
                "`mode` was changed; restart CastBuddy to apply that".into(),
            ));
        }
    }
    state.restart_mediamtx().await.map_err(internal)?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- publish (stream) keys ----------

#[derive(Serialize)]
struct PublishKeyReply {
    id: String,
    name: String,
    path: String,
    key: String,
    created: u64,
    enabled: bool,
    /// Ready-made publisher URL with credentials embedded (ffmpeg/VLC etc).
    obs_url: String,
    /// OBS wants the URL split: paste this into Settings → Stream → Server…
    obs_server: String,
    /// …and this into the "Stream Key" field. It carries the credentials as
    /// query args (?user=…&pass=…) because MediaMTX's RTMP auth reads them
    /// ONLY from the playpath query - userinfo in the Server URL and OBS's
    /// "Use authentication" checkbox are both discarded server-side.
    /// Leave OBS's "Use authentication" checkbox OFF.
    obs_key: String,
}

fn key_reply(cfg: &Config, k: &PublishKey) -> PublishKeyReply {
    // Stream keys are for guest publishers over the internet, so they use the
    // public hostname (public-url / public_host) and RTMPS when TLS is on.
    let base = cfg
        .mediamtx
        .public_rtmp_url(cfg.server.public_url_hostname().as_deref());
    let (scheme, hostport) = base.split_once("://").unwrap_or(("rtmp", "127.0.0.1:1935"));
    PublishKeyReply {
        id: k.id.clone(),
        name: k.name.clone(),
        path: k.path.clone(),
        key: k.key.clone(),
        created: k.created,
        enabled: k.enabled,
        // Credentials live in the playpath query: the only channel MediaMTX's
        // RTMP server reads (tcUrl userinfo is dropped; app-embedded queries
        // get mangled into the path).
        obs_url: format!(
            "{scheme}://{hostport}/{}?user={}&pass={}",
            k.path, k.id, k.key
        ),
        obs_server: format!("{scheme}://{hostport}"),
        obs_key: format!("{}?user={}&pass={}", k.path, k.id, k.key),
    }
}

async fn list_publish_keys(State(state): State<SharedState>) -> Json<Vec<PublishKeyReply>> {
    let cfg = state.config.read().await;
    Json(
        cfg.publish_keys
            .iter()
            .map(|k| key_reply(&cfg, k))
            .collect(),
    )
}

#[derive(Deserialize)]
struct PublishKeyInput {
    name: String,
}

/// Pass changed keys on to MediaMTX, or say what a failure to do so means.
async fn keys_changed(state: &SharedState, revoked: Option<&PublishKey>) -> Result<(), ApiError> {
    match state.apply_keys(revoked.map(|k| k.path.as_str())).await {
        Ok(()) => Ok(()),
        // While it is not running nobody can be streaming, and it will start
        // with the new keys.
        Err(e) if revoked.is_none() || state.managed.trouble().is_some() => {
            tracing::warn!("the stream keys take effect once MediaMTX is back: {e}");
            Ok(())
        }
        Err(e) => Err((
            StatusCode::BAD_GATEWAY,
            format!("The key is revoked, but MediaMTX could not be told yet: {e}. If somebody is streaming with it, that goes on until MediaMTX answers again."),
        )),
    }
}

async fn create_publish_key(
    State(state): State<SharedState>,
    Json(input): Json<PublishKeyInput>,
) -> Result<(StatusCode, Json<PublishKeyReply>), ApiError> {
    let name = input.name.trim();
    validate_name(name)?;
    let reply = state
        .edit_config(|cfg| {
            let id = unique_id(name, |id| {
                !crate::mtx_config::is_free_name(id)
                    || cfg.publish_keys.iter().any(|k| k.id == id || k.path == id)
            });
            let key = PublishKey {
                path: id.clone(),
                id,
                name: name.to_string(),
                key: crate::keys::secret(32),
                created: unix_now(),
                enabled: true,
            };
            let reply = key_reply(cfg, &key);
            cfg.publish_keys.push(key);
            Ok(reply)
        })
        .await?;
    keys_changed(&state, None).await?;
    Ok((StatusCode::CREATED, Json(reply)))
}

async fn delete_publish_key(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let key = state
        .edit_config(|cfg| remove(&mut cfg.publish_keys, |k| k.id == id, "key"))
        .await?;
    keys_changed(&state, Some(&key)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_publish_key_enabled(
    state: &SharedState,
    id: &str,
    enabled: bool,
) -> Result<Json<PublishKeyReply>, ApiError> {
    let (key, reply) = state
        .edit_config(|cfg| {
            let key = cfg
                .publish_keys
                .iter_mut()
                .find(|k| k.id == id)
                .ok_or_else(|| not_found("key"))?;
            key.enabled = enabled;
            let key = key.clone();
            let reply = key_reply(cfg, &key);
            Ok((key, reply))
        })
        .await?;
    keys_changed(state, (!enabled).then_some(&key)).await?;
    Ok(Json(reply))
}

async fn enable_publish_key(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<Json<PublishKeyReply>, ApiError> {
    set_publish_key_enabled(&state, &id, true).await
}

async fn disable_publish_key(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<Json<PublishKeyReply>, ApiError> {
    set_publish_key_enabled(&state, &id, false).await
}

// ---------- share links ----------

#[derive(Serialize)]
struct ShareReply {
    id: String,
    name: String,
    kind: String,
    target: String,
    created: u64,
    expires: u64,
    /// URL path on the public listener (the dashboard prefixes host:port).
    path: String,
}

fn share_reply(s: &Share) -> ShareReply {
    ShareReply {
        id: s.id.clone(),
        name: s.name.clone(),
        kind: s.kind.clone(),
        target: s.target.clone(),
        created: s.created,
        expires: s.expires,
        path: s.url_path(),
    }
}

async fn list_shares(State(state): State<SharedState>) -> Json<Vec<ShareReply>> {
    let cfg = state.config.read().await;
    Json(cfg.shares.iter().map(share_reply).collect())
}

#[derive(Deserialize)]
struct ShareInput {
    name: String,
    /// "live" | "file" | "folder"
    kind: String,
    /// MediaMTX path (live) or media_dir-relative path (file/folder).
    target: String,
    /// Unix seconds; 0 = never expires.
    #[serde(default)]
    expires: u64,
}

async fn create_share(
    State(state): State<SharedState>,
    Json(input): Json<ShareInput>,
) -> Result<(StatusCode, Json<ShareReply>), ApiError> {
    let name = input.name.trim().to_string();
    validate_name(&name)?;
    if input.expires != 0 && input.expires <= unix_now() {
        return Err(bad_request(
            "the expiry date must be in the future (0 = never)",
        ));
    }
    let kind = input.kind.trim().to_string();
    let target = input
        .target
        .trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string();
    match kind.as_str() {
        "live" if valid_live_target(&target) => {}
        "live" => return Err(bad_request("this is not a valid stream name")),
        "file" | "folder" => {
            let (root, private) = {
                let cfg = state.config.read().await;
                (
                    PathBuf::from(&cfg.server.media_dir),
                    crate::share::private_files(&cfg, &state.config_path),
                )
            };
            let wanted = target.clone();
            let found = tokio::task::spawn_blocking(move || {
                crate::share::resolve(&root, &wanted, &private).map(|path| path.is_dir())
            });
            match found.await.map_err(internal)? {
                Some(is_dir) if is_dir == (kind == "folder") => {}
                Some(true) => return Err(bad_request("this is a folder, not a file")),
                Some(false) => return Err(bad_request("this is a file, not a folder")),
                None => {
                    return Err(bad_request(
                        "not found in the media folder (hidden files and CastBuddy's own files cannot be shared)",
                    ))
                }
            }
        }
        _ => return Err(bad_request("kind must be live, file or folder")),
    }

    let share = Share {
        id: crate::keys::secret(16),
        name,
        kind,
        target,
        created: unix_now(),
        expires: input.expires,
    };
    let reply = share_reply(&share);
    state
        .edit_config(|cfg| {
            cfg.shares.push(share);
            Ok(())
        })
        .await?;
    Ok((StatusCode::CREATED, Json(reply)))
}

async fn delete_share(
    State(state): State<SharedState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state
        .edit_config(|cfg| remove(&mut cfg.shares, |s| s.id == id, "share link"))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---------- built-in player ----------

async fn player_status(State(state): State<SharedState>) -> Json<crate::player::PlayerStatus> {
    Json(state.player.status().await)
}

// ---------- file browsing (confined to server.media_dir) ----------

const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "mov", "avi", "wmv", "mpg", "mpeg", "ts", "flv", "mp3", "wav",
    "flac", "ogg", "opus", "m4a", "aac",
];

fn is_media_file(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .map(|e| {
            let e = e.to_string_lossy().to_lowercase();
            MEDIA_EXTENSIONS.contains(&e.as_str())
        })
        .unwrap_or(false)
}

#[derive(Deserialize)]
struct BrowseQuery {
    #[serde(default)]
    dir: String,
}

#[derive(Serialize)]
struct BrowseEntry {
    name: String,
    is_dir: bool,
}

#[derive(Serialize)]
struct BrowseReply {
    /// Normalized relative directory ("" = root).
    dir: String,
    parent: Option<String>,
    entries: Vec<BrowseEntry>,
}

async fn player_browse(
    State(state): State<SharedState>,
    Query(q): Query<BrowseQuery>,
) -> Result<Json<BrowseReply>, ApiError> {
    let (media_dir, private) = {
        let cfg = state.config.read().await;
        (
            cfg.server.media_dir.clone(),
            crate::share::private_files(&cfg, &state.config_path),
        )
    };
    tokio::task::spawn_blocking(move || browse(&media_dir, &q.dir, &private))
        .await
        .map_err(internal)?
        .map(Json)
}

fn browse(media_dir: &str, dir: &str, private: &[PathBuf]) -> Result<BrowseReply, ApiError> {
    let root = std::fs::canonicalize(media_dir).map_err(|e| {
        bad_request(format!(
            "the media folder {media_dir:?} cannot be opened: {e}"
        ))
    })?;
    // Normalize the requested path; reject anything parent-escaping.
    let normalized = dir.replace('\\', "/");
    let parts: Vec<&str> = normalized
        .split('/')
        .filter(|c| !matches!(*c, "" | "."))
        .collect();
    if parts.contains(&"..") {
        return Err(bad_request("path escapes the media folder"));
    }
    let current =
        std::fs::canonicalize(root.join(parts.join("/"))).map_err(|_| not_found("folder"))?;
    if !current.starts_with(&root) {
        return Err(bad_request("path escapes the media folder"));
    }
    let dir = parts.join("/");
    let entries = crate::share::list(&root, &dir, &current, private)
        .map_err(|e| bad_request(format!("cannot open the folder: {e}")))?
        .into_iter()
        .filter(|e| e.is_dir || is_media_file(&e.name))
        .map(|e| BrowseEntry {
            name: e.name,
            is_dir: e.is_dir,
        })
        .collect();
    Ok(BrowseReply {
        dir,
        parent: parts.split_last().map(|(_, parent)| parent.join("/")),
        entries,
    })
}

#[derive(Deserialize)]
struct PlayRequest {
    file: String,
    #[serde(default)]
    monitor: bool,
}

/// Resolve `requested` (absolute, or relative to the media root) inside
/// `root`, refusing anything that escapes it. Symlinks are resolved first,
/// so a link pointing outside the root is rejected too. None = reject.
fn confine_to_media(root: &std::path::Path, requested: &str) -> Option<PathBuf> {
    let canon_root = std::fs::canonicalize(root).ok()?;
    // Normalize separators; strip leading slashes so root-relative input can
    // never switch drives through PathBuf::join on Windows.
    let rel = requested
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string();
    let candidate = if std::path::Path::new(requested).is_absolute() {
        PathBuf::from(requested)
    } else {
        canon_root.join(&rel)
    };
    let canon = std::fs::canonicalize(candidate).ok()?;
    (canon.starts_with(&canon_root) && canon.is_file()).then_some(canon)
}

type PlayerReply = Result<Json<crate::player::PlayerStatus>, ApiError>;

fn player_reply(result: Result<crate::player::PlayerStatus, String>) -> PlayerReply {
    result.map(Json).map_err(bad_request)
}

async fn player_play(
    State(state): State<SharedState>,
    Json(req): Json<PlayRequest>,
) -> PlayerReply {
    let (media_dir, tools) = {
        let cfg = state.config.read().await;
        (cfg.server.media_dir.clone(), Tools::new(&cfg))
    };
    // Playback is confined to media_dir: the file browser only produces
    // relative paths, and the API must not trust its callers - an absolute
    // path (or one escaping via `..`/symlink) could otherwise broadcast any
    // file readable by this user.
    let found = tokio::task::spawn_blocking(move || {
        confine_to_media(std::path::Path::new(&media_dir), &req.file)
    });
    let file = found
        .await
        .map_err(internal)?
        .ok_or_else(|| not_found("file (it must be inside the media folder)"))?;
    player_reply(
        state
            .player
            .play(&file.to_string_lossy(), req.monitor, &tools)
            .await,
    )
}

async fn player_pause(State(state): State<SharedState>) -> PlayerReply {
    let tools = Tools::new(&*state.config.read().await);
    player_reply(state.player.set_paused(true, &tools).await)
}

async fn player_resume(State(state): State<SharedState>) -> PlayerReply {
    let tools = Tools::new(&*state.config.read().await);
    player_reply(state.player.set_paused(false, &tools).await)
}

#[derive(Deserialize)]
struct SeekRequest {
    position: f64,
}

async fn player_seek(
    State(state): State<SharedState>,
    Json(req): Json<SeekRequest>,
) -> PlayerReply {
    player_reply(state.player.seek(req.position.max(0.0)).await)
}

async fn player_stop(State(state): State<SharedState>) -> PlayerReply {
    player_reply(state.player.stop().await)
}

#[derive(Deserialize)]
struct MonitorRequest {
    monitor: bool,
}

async fn player_monitor(
    State(state): State<SharedState>,
    Json(req): Json<MonitorRequest>,
) -> PlayerReply {
    let tools = Tools::new(&*state.config.read().await);
    player_reply(state.player.set_monitor(req.monitor, &tools).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_guard_accepts_loopback_only() {
        // Any port: `ssh -L 9000:127.0.0.1:8080` or Docker's "9090:8080".
        for ok in [
            "127.0.0.1:8080",
            "localhost:9000",
            "LOCALHOST",
            "[::1]:8080",
            " 127.0.0.1:8080 ",
            "[::1]",
        ] {
            assert!(host_allowed(ok), "{ok}");
        }
        // DNS rebinding: the browser keeps the attacker's hostname, which
        // resolves to 127.0.0.1 but must never be accepted.
        for bad in [
            "evil.example:8080",
            "127.0.0.1.nip.io:8080",
            "",
            ":8080",
            "localhost.evil.example",
            "192.168.1.5:8080",
            "127.0.0.1:8080:x",
        ] {
            assert!(!host_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn other_websites_are_recognised() {
        let check = |headers: &[(&'static str, &str)]| {
            let headers = headers
                .iter()
                .map(|(k, v)| (HeaderName::from_static(k), v.parse().unwrap()))
                .collect();
            from_another_site(&headers, "127.0.0.1:8080")
        };
        assert!(!check(&[]), "curl");
        assert!(
            !check(&[
                ("sec-fetch-site", "same-origin"),
                ("origin", "http://127.0.0.1:8080")
            ]),
            "the dashboard"
        );
        assert!(
            !check(&[("sec-fetch-site", "none")]),
            "typed into the address bar"
        );
        assert!(
            !check(&[("origin", "http://127.0.0.1:8080")]),
            "the dashboard in an old browser"
        );
        assert!(check(&[("sec-fetch-site", "cross-site")]));
        assert!(
            check(&[("sec-fetch-site", "same-site")]),
            "another local port"
        );
        assert!(check(&[("origin", "https://evil.example")]));
        assert!(check(&[("origin", "null")]), "sandboxed page");
        assert!(check(&[("origin", "http://127.0.0.1:9999")]));
    }

    #[test]
    fn new_keys_never_take_over_a_special_name() {
        let taken = |id: &str| !crate::mtx_config::is_free_name(id) || id == "guest";
        for (name, id) in [
            ("Guest OBS", "guest-obs"),
            ("guest", "guest-2"),
            ("Any", "any-2"),
            ("all", "all-2"),
            ("Player", "player-2"),
            ("INGEST", "ingest-2"),
            ("castbuddy", "castbuddy-2"),
            ("\u{1f3ae}", "stream"),
        ] {
            assert_eq!(unique_id(name, taken), id);
        }
    }

    #[test]
    fn destinations_are_checked() {
        let input = |url: &str, key: &str| DestinationInput {
            name: " YT ".into(),
            url: url.into(),
            key: key.into(),
            accept_any_certificate: false,
        };
        let ok = input(" rtmp://a.rtmp.youtube.com/live2 ", " abcd ")
            .checked()
            .unwrap();
        assert_eq!(
            (ok.name.as_str(), ok.url.as_str(), ok.key.as_str()),
            ("YT", "rtmp://a.rtmp.youtube.com/live2", "abcd")
        );
        for (url, key) in [
            ("http://x/y", ""),
            ("rtmp://", ""),
            ("rtmp:///live", ""),
            ("file:///etc/passwd", ""),
            ("rtmp://host/app", "a b"),
            ("rtmp://host/app", "a\nb"),
        ] {
            assert!(input(url, key).checked().is_err(), "{url} {key:?}");
        }
    }

    #[test]
    fn live_targets_stay_single_segments() {
        // Real MediaMTX path names and the user's own configured ones.
        assert!(valid_live_target("waff"));
        assert!(valid_live_target("player"));
        assert!(valid_live_target("some.stream-1~x"));
        // Traversal / root-collapse attempts.
        assert!(!valid_live_target(""));
        assert!(!valid_live_target("."));
        assert!(!valid_live_target(".."));
        assert!(!valid_live_target("..."));
        assert!(!valid_live_target("a/../b"));
        assert!(!valid_live_target("a/b"));
        assert!(!valid_live_target("a..b"));
        assert!(!valid_live_target("bad name"));
    }

    #[test]
    fn names_reject_control_chars() {
        assert!(validate_name("party stream").is_ok());
        // A newline here would let an operator-supplied name forge a line
        // in the access log.
        assert!(validate_name("bad\nINFO access: fake line").is_err());
        assert!(validate_name("bell\u{7}").is_err());
    }

    #[test]
    fn media_confine_rejects_escapes() {
        let root = std::env::temp_dir();
        assert!(confine_to_media(&root, "../whatever").is_none());
        assert!(confine_to_media(&root, "C:\\Windows\\win.ini").is_none());
        assert!(confine_to_media(&root, "").is_none());
        assert!(confine_to_media(&root, "/").is_none());
    }

    #[test]
    fn media_confine_accepts_files_inside() {
        let root = std::env::temp_dir().canonicalize().unwrap();
        let f = root.join(format!("castbuddy-test-{}.txt", std::process::id()));
        std::fs::write(&f, "x").unwrap();
        let rel = f.file_name().unwrap().to_str().unwrap().to_string();
        let ok = confine_to_media(&root, &rel);
        let _ = std::fs::remove_file(&f);
        assert!(ok.is_some(), "a plain file inside the root must resolve");
    }

    #[test]
    fn the_player_only_offers_what_it_can_play() {
        let root = std::env::temp_dir().join(format!("castbuddy-browse-{}", std::process::id()));
        for folder in ["films", "logs", ".hidden"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in ["b.mp4", "A.mkv", "notes.txt", ".secret.mp4", "films/c.mp4"] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let show = |dir: &str| {
            browse(root.to_str().unwrap(), dir, &[root.join("logs")]).map(|reply| {
                let names: Vec<_> = reply.entries.into_iter().map(|e| e.name).collect();
                (reply.dir, reply.parent, names.join(" "))
            })
        };
        let (top, films) = (show("").unwrap(), show("/films/").unwrap());
        let outside = show("films/../..").is_err() && show("nope").is_err();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(top, (String::new(), None, "films A.mkv b.mp4".into()));
        assert_eq!(films, ("films".into(), Some(String::new()), "c.mp4".into()));
        assert!(
            outside,
            "only folders inside the media folder can be opened"
        );
    }
}
