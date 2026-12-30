//! The public share server: unguessable live watch pages and file/folder
//! downloads on its own listener, so the admin dashboard/API can stay bound
//! to 127.0.0.1 while share links are reachable from elsewhere.
//!
//! Security model:
//! - a request only succeeds if the URL contains a valid, unexpired share id
//!   (128 bits of CSPRNG entropy); revoking a link also ends the downloads
//!   that are already running;
//! - file access is confined to the share's target under `server.media_dir`
//!   (checked after resolving symlinks). Hidden files and CastBuddy's own
//!   (config, keys, logs) are never served, whatever folder is shared;
//! - live pages proxy MediaMTX's HLS endpoint, which listens on localhost;
//! - nothing is loaded from third parties.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{LazyLock, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Extension, Path as UrlPath, RawQuery, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{BoxError, Router};
use bytes::Bytes;
use futures_core::Stream;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::Semaphore;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

use crate::access::{visitor, ClientIp};
use crate::config::{unix_now, Config, Share};
use crate::state::SharedState;

/// Cooldowns for "log the first event, then stay quiet".
const PAGE_COOLDOWN: Duration = Duration::from_secs(300);
const DENY_COOLDOWN: Duration = Duration::from_secs(300);
const FILE_COOLDOWN: Duration = Duration::from_secs(60);

pub fn router(state: SharedState) -> Router {
    Router::new()
        .route("/", get(index))
        // Below /watch/ so that a reverse proxy which only forwards /watch/*
        // and /d/* covers it. Real ids are upper case, so no clash.
        .route("/watch/_assets/{file}", get(asset))
        .route("/watch/{key}", get(watch_page))
        .route(
            "/watch/{key}/",
            get(|UrlPath(key): UrlPath<String>| async move { redirect(&format!("../{key}")) }),
        )
        .route("/watch/{key}/{file}", get(watch_proxy))
        .route("/d/{key}", get(download_root))
        .route("/d/{key}/", get(download_root))
        .route("/d/{key}/{*rest}", get(download_rest))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            rate_limit,
        ))
        .layer(axum::middleware::from_fn(security_headers))
        .with_state(state)
}

/// Token bucket per visitor in front of everything public: keeps a flood (or
/// a broken player) from drowning the machine.
async fn rate_limit(
    State(state): State<SharedState>,
    Extension(ip): Extension<ClientIp>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if state.rate.allow(ip) {
        return next.run(request).await;
    }
    if state.access.first("ratelimit", ip, "", DENY_COOLDOWN) {
        tracing::warn!(target: "access", "share: rate limited ip={ip}");
    }
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, "5")],
        "too many requests - slow down",
    )
        .into_response()
}

async fn security_headers(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let mut resp = next.run(request).await;
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("x-frame-options", "DENY"),
        ("x-robots-tag", "noindex, nofollow"),
    ] {
        resp.headers_mut().insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    resp
}

/// Enough of a key to recognise a link in the log, not enough to use it.
/// Visitors can type anything here, so nothing but letters and digits passes.
fn short(key: &str) -> String {
    let head = key
        .chars()
        .take(8)
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '?' });
    head.chain(
        key.chars()
            .nth(8)
            .map(|_| "...")
            .unwrap_or_default()
            .chars(),
    )
    .collect()
}

/// 404 like everything else (no hint about which part of the URL was wrong),
/// logged at most once per visitor and cooldown.
fn deny(state: &SharedState, ip: ClientIp, key: &str) -> Response {
    if state.access.first("denied", ip, "", DENY_COOLDOWN) {
        tracing::warn!(target: "access", "share: ip={ip} denied unknown/expired key {}", short(key));
    }
    not_found()
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}

/// Every link this server produces is relative: a reverse proxy may serve it
/// below a path of its own, like https://example.com/stream/.
fn redirect(to: &str) -> Response {
    let to: String = to
        .split('/')
        .map(percent_encode)
        .collect::<Vec<_>>()
        .join("/");
    (
        StatusCode::FOUND,
        [
            (header::LOCATION, to),
            (header::CACHE_CONTROL, "no-store".into()),
        ],
    )
        .into_response()
}

/// The public root says what this server is and what it records. Keep it true
/// to the implementation.
async fn index() -> &'static str {
    "CastBuddy share server\n\
     \n\
     Shares are private links issued by the server owner:\n\
     /watch/<key> plays streams, /d/<key> delivers files. Without a valid\n\
     link there is nothing to see here.\n\
     \n\
     Privacy: unless the owner turned it off, opening a share link records\n\
     your IP address, the time and what was opened in this server's log, for\n\
     troubleshooting and against abuse. Your address is also kept in memory\n\
     for a short while to limit the request rate. No cookies, no tracking,\n\
     nothing is loaded from or sent to third parties.\n"
}

/// The share behind `key`, if it exists, has not expired and is of a kind
/// that `kinds` allows.
async fn find_share(state: &SharedState, key: &str, kinds: &[&str]) -> Option<Share> {
    let cfg = state.config.read().await;
    cfg.shares
        .iter()
        .find(|s| s.id == key && !s.is_expired() && kinds.contains(&s.kind.as_str()))
        .cloned()
}

// ---------- ending what a revoked link started ----------

/// The links that exist, each with a token that ends its running downloads.
#[derive(Default)]
pub struct OpenShares(Mutex<HashMap<String, CancellationToken>>);

impl OpenShares {
    /// None = the link was revoked while the request was being worked on.
    fn token(&self, id: &str) -> Option<CancellationToken> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    /// Learn about new links and end everything that belongs to removed ones.
    pub fn follow(&self, cfg: &Config) {
        let mut open = self.0.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|id, token| {
            let exists = cfg.shares.iter().any(|s| s.id == *id);
            if !exists {
                token.cancel();
            }
            exists
        });
        for share in &cfg.shares {
            open.entry(share.id.clone()).or_default();
        }
    }
}

/// Response body that breaks off when the link is revoked or expires.
struct Revocable<S> {
    inner: S,
    over: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

fn revocable<S, E>(state: &SharedState, share: &Share, inner: S) -> Body
where
    S: Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
    E: Into<BoxError> + 'static,
{
    let token = state.open_shares.token(&share.id);
    let left =
        (share.expires != 0).then(|| Duration::from_secs(share.expires.saturating_sub(unix_now())));
    let over = async move {
        match (token, left) {
            (Some(token), Some(left)) => drop(tokio::time::timeout(left, token.cancelled()).await),
            (Some(token), None) => token.cancelled().await,
            (None, _) => {}
        }
    };
    Body::from_stream(Revocable {
        inner,
        over: Some(Box::pin(over)),
    })
}

impl<S, E> Stream for Revocable<S>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
    E: Into<BoxError>,
{
    type Item = Result<Bytes, BoxError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.over.as_mut().map(|over| over.as_mut().poll(cx)) {
            Some(Poll::Pending) => Pin::new(&mut this.inner).poll_next(cx).map_err(Into::into),
            Some(Poll::Ready(())) => {
                this.over = None;
                Poll::Ready(Some(Err("the link was revoked or has expired".into())))
            }
            None => Poll::Ready(None),
        }
    }
}

// ---------- live watch pages ----------

const WATCH_HTML: &str = include_str!("../assets/watch.html");
/// Only our own files; `blob:` is what hls.js feeds the video from.
const WATCH_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
                         media-src 'self' blob:; worker-src blob:; base-uri 'none'; form-action 'none'; \
                         frame-ancestors 'none'";

/// (file name, content type, content). hls.js is Apache-2.0 licensed, see
/// assets/hls.LICENSE.txt, and the exact file from the npm package.
const ASSETS: [(&str, &str, &[u8]); 4] = [
    (
        "watch.css",
        "text/css; charset=utf-8",
        include_bytes!("../assets/watch.css"),
    ),
    (
        "watch.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../assets/watch.js"),
    ),
    (
        "hls.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../assets/hls.min.js"),
    ),
    (
        "hls.LICENSE.txt",
        "text/plain; charset=utf-8",
        include_bytes!("../assets/hls.LICENSE.txt"),
    ),
];

/// The watch page with asset links (relative to /watch/) that change whenever
/// the content does, so browsers can keep the files for good.
static WATCH_PAGE: LazyLock<String> = LazyLock::new(|| {
    ASSETS
        .iter()
        .fold(WATCH_HTML.to_string(), |page, (name, _, content)| {
            let url = format!("_assets/{name}?v={}", crate::keys::fingerprint(content));
            page.replace(&format!("{{{{{name}}}}}"), &url)
        })
});

async fn asset(UrlPath(file): UrlPath<String>) -> Response {
    match ASSETS.iter().find(|(name, _, _)| *name == file) {
        Some((_, content_type, content)) => (
            [
                (header::CONTENT_TYPE, *content_type),
                (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            ],
            *content,
        )
            .into_response(),
        None => not_found(),
    }
}

async fn watch_page(
    State(state): State<SharedState>,
    Extension(ip): Extension<ClientIp>,
    UrlPath(key): UrlPath<String>,
) -> Response {
    let Some(share) = find_share(&state, &key, &["live"]).await else {
        return deny(&state, ip, &key);
    };
    if state.access.first("watch-page", ip, &key, PAGE_COOLDOWN) {
        tracing::info!(target: "access", "share: ip={ip} opened watch {:?} ({})", share.name, short(&key));
    }
    let page = WATCH_PAGE.replace("{{title}}", &html_escape(&share.name));
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, WATCH_CSP),
        ],
        Html(page),
    )
        .into_response()
}

async fn watch_proxy(
    State(state): State<SharedState>,
    Extension(ip): Extension<ClientIp>,
    UrlPath((key, file)): UrlPath<(String, String)>,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(share) = find_share(&state, &key, &["live"]).await else {
        return deny(&state, ip, &key);
    };
    // Defense in depth: live targets are validated at creation, but the
    // config file is hand-editable - never let `..` or an all-dot name
    // reach the upstream URL.
    if !crate::hls::is_stream_path(&share.target) {
        return not_found();
    }
    let Some(resp) = crate::hls::fetch(&state, &share.target, &file, query.as_deref()).await else {
        return not_found();
    };
    let session = crate::hls::session_of(query.as_deref());
    if state.viewers.seen(&share, ip, session) {
        tracing::info!(target: "access", "share: ip={ip} watching {:?} ({})", share.name, short(&key));
    }
    let content_type = crate::hls::content_type(&resp);
    crate::hls::respond(content_type, revocable(&state, &share, resp.bytes_stream()))
}

/// Who is watching through share links right now. MediaMTX cannot tell: to
/// it, everybody is CastBuddy.
#[derive(Default)]
pub struct Viewers(Mutex<HashMap<(String, std::net::IpAddr), Watching>>);

struct Watching {
    ip: ClientIp,
    share: Share,
    since: Instant,
    /// Player session -> last request. Several people can share an address.
    sessions: HashMap<String, Instant>,
}

impl Viewers {
    /// Players ask for something several times a second.
    const GONE_AFTER: Duration = Duration::from_secs(15);
    const MAX_SESSIONS: usize = 100;

    /// A media request was answered. True = this visitor just started.
    fn seen(&self, share: &Share, ip: ClientIp, session: &str) -> bool {
        let now = Instant::now();
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut new = false;
        let watching = map
            .entry((share.id.clone(), visitor(ip.0)))
            .or_insert_with(|| {
                new = true;
                Watching {
                    ip,
                    share: share.clone(),
                    since: now,
                    sessions: HashMap::new(),
                }
            });
        if watching.sessions.len() < Self::MAX_SESSIONS || watching.sessions.contains_key(session) {
            watching.sessions.insert(session.to_string(), now);
        }
        new
    }

    /// Forget (and log) everybody who left.
    pub fn sweep(&self) {
        let now = Instant::now();
        self.0.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, w| {
            w.sessions.retain(|_, last| now.duration_since(*last) < Self::GONE_AFTER);
            if w.sessions.is_empty() {
                let secs = now.duration_since(w.since).saturating_sub(Self::GONE_AFTER).as_secs();
                tracing::info!(
                    target: "access",
                    "share: ip={} stopped watching {:?} after {}", w.ip, w.share.name, crate::mediamtx::human_secs(secs)
                );
            }
            !w.sessions.is_empty()
        });
    }

    /// Viewers of one link.
    pub fn of_share(&self, id: &str) -> usize {
        self.count(|share| share.id == id)
    }

    /// Viewers of one stream, over all links to it.
    pub fn of_stream(&self, path: &str) -> usize {
        self.count(|share| share.target == path)
    }

    fn count(&self, wanted: impl Fn(&Share) -> bool) -> usize {
        let map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // The request for the first playlist has no session yet; it only
        // counts while there is nothing else.
        map.values()
            .filter(|w| wanted(&w.share))
            .map(|w| w.sessions.keys().filter(|s| !s.is_empty()).count().max(1))
            .sum()
    }
}

// ---------- file / folder downloads ----------

async fn download_root(
    State(state): State<SharedState>,
    Extension(ip): Extension<ClientIp>,
    UrlPath(key): UrlPath<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    match find_share(&state, &key, &["live", "file", "folder"]).await {
        // A live share opened as /d/<key> just forwards to the watch page.
        Some(share) if share.kind == "live" => {
            let up = if uri.path().ends_with('/') {
                "../.."
            } else {
                ".."
            };
            redirect(&format!("{up}/watch/{key}"))
        }
        Some(share) if share.kind == "folder" && !uri.path().ends_with('/') => {
            redirect(&format!("{key}/"))
        }
        Some(share) => deliver(&state, ip, &share, "", &headers).await,
        None => deny(&state, ip, &key),
    }
}

async fn download_rest(
    State(state): State<SharedState>,
    Extension(ip): Extension<ClientIp>,
    UrlPath((key, rest)): UrlPath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match find_share(&state, &key, &["file", "folder"]).await {
        // /d/<key>/<name>: the same file, with a name players can work with.
        Some(share) if share.kind == "file" => {
            match share.target.rsplit('/').next() == Some(rest.as_str()) {
                true => deliver(&state, ip, &share, "", &headers).await,
                false => not_found(),
            }
        }
        Some(share) => deliver(&state, ip, &share, &rest, &headers).await,
        None => deny(&state, ip, &key),
    }
}

/// Send the file, or list the folder, at `rest` inside the share. "" is its
/// top; folders end in a slash, which is what the links on their page need.
async fn deliver(
    state: &SharedState,
    ip: ClientIp,
    share: &Share,
    rest: &str,
    headers: &HeaderMap,
) -> Response {
    let (root, private) = {
        let cfg = state.config.read().await;
        (
            PathBuf::from(&cfg.server.media_dir),
            private_files(&cfg, &state.config_path),
        )
    };
    let target = share.target.trim_matches('/');
    let rel = match (target, rest.trim_end_matches('/')) {
        ("", rest) => rest.to_string(),
        (target, "") => target.to_string(),
        (target, rest) => format!("{target}/{rest}"),
    };
    // Disk access can take a while (sleeping drives, network shares); keep it
    // off the threads that serve everybody else.
    let (wanted, own) = (rel.clone(), private.clone());
    let base = root.clone();
    let found = tokio::task::spawn_blocking(move || {
        let path = resolve(&base, &wanted, &own)?;
        let kind = std::fs::metadata(&path).ok()?;
        // Nothing else: opening a named pipe would wait forever.
        (kind.is_dir() || kind.is_file()).then_some((path, kind.is_dir()))
    })
    .await;

    let first = |kind| {
        state
            .access
            .first(kind, ip, &format!("{}/{rel}", share.id), FILE_COOLDOWN)
    };
    match found {
        Ok(Some((_, true))) if !rest.is_empty() && !rest.ends_with('/') => {
            redirect(&format!("{}/", rest.rsplit('/').next().unwrap_or_default()))
        }
        Ok(Some((dir, true))) if share.kind == "folder" => {
            if first("listing") {
                tracing::info!(target: "access", "share: ip={ip} browse {:?} {rel:?}", share.name);
            }
            // One at a time: a single visitor who keeps asking for a big folder
            // must not use up the computer that is streaming.
            static TURN: Semaphore = Semaphore::const_new(1);
            let turn = TURN.acquire().await;
            let (share, rest) = (share.clone(), rest.to_string());
            let page = tokio::task::spawn_blocking(move || {
                let _turn = turn;
                let entries = list(&root, &rel, &dir, &private).ok()?;
                Some(listing_page(&share, &rest, &entries))
            });
            page.await.ok().flatten().unwrap_or_else(not_found)
        }
        Ok(Some((path, false))) => {
            // Players fetch one file in many pieces; one line is enough.
            if first("download") {
                tracing::info!(target: "access", "share: ip={ip} download {:?} {rel:?}", share.name);
            }
            serve_file(state, share, &path, headers).await
        }
        _ => not_found(),
    }
}

/// CastBuddy's own files. They hold keys, password hashes and visitor
/// addresses and stay here even if the folder they are in is shared.
pub fn private_files(cfg: &Config, config_path: &Path) -> Vec<PathBuf> {
    let mut files = vec![
        config_path.to_path_buf(),
        crate::files::tmp_name(config_path),
        PathBuf::from("logs"),
    ];
    let generated = std::iter::once(cfg.mediamtx.config_path.clone())
        .chain(cfg.mediamtx.web_tls_files())
        .map(PathBuf::from);
    files.extend(generated.flat_map(|path| [crate::files::tmp_name(&path), path]));
    if !cfg.mediamtx.tls_key.trim().is_empty() {
        files.push(cfg.mediamtx.tls_key.trim().into());
    }
    // Created by MediaMTX versions that ran with MoQ enabled.
    files.push("auto.key".into());
    files
}

/// Something that is equal for two names of the same file, whatever links or
/// upper/lower case they use.
#[cfg(unix)]
fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

#[cfg(not(unix))]
fn file_id(path: &Path) -> Option<String> {
    std::fs::canonicalize(path)
        .ok()
        .map(|p| p.to_string_lossy().to_lowercase())
}

/// The same without asking the disk again, for something that is not a link
/// and whose `path` starts with a resolved folder.
#[cfg(unix)]
fn known_id(_path: &Path, meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn known_id(path: &Path, _meta: &std::fs::Metadata) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Backups and copies of the config are as secret as the original.
fn is_config(name: &str) -> bool {
    let name = name.to_lowercase();
    name.starts_with("castbuddy") && name.contains(".toml")
}

/// Resolve `rel` under `root`. None = does not exist, leads outside `root`
/// (also through a symlink), is hidden, or is one of the `private` files.
pub fn resolve(root: &Path, rel: &str, private: &[PathBuf]) -> Option<PathBuf> {
    // `\` and `:` are separators and drive letters / streams on Windows, but
    // part of ordinary names elsewhere.
    let special = |c: &str| cfg!(windows) && c.contains(['\\', ':']);
    if !rel.is_empty()
        && rel
            .split('/')
            .any(|c| c.is_empty() || c.starts_with('.') || special(c))
    {
        return None;
    }
    let root = std::fs::canonicalize(root).ok()?;
    let path =
        std::fs::canonicalize(root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))).ok()?;
    if !path.starts_with(&root) {
        return None;
    }
    if is_config(&path.file_name().unwrap_or_default().to_string_lossy()) {
        return None;
    }
    let private: Vec<_> = private.iter().filter_map(|p| file_id(p)).collect();
    let is_private = path
        .ancestors()
        .filter_map(file_id)
        .any(|id| private.contains(&id));
    (!is_private).then_some(path)
}

pub struct Entry {
    pub name: String,
    pub is_dir: bool,
    size: u64,
}

/// Content of the folder `dir`, which is `rel` resolved: whatever `resolve`
/// would hand out, folders first. Folders can have thousands of files, hence
/// the short check for everything that is not a link.
pub fn list(
    root: &Path,
    rel: &str,
    dir: &Path,
    private: &[PathBuf],
) -> std::io::Result<Vec<Entry>> {
    let own: Vec<_> = private.iter().filter_map(|p| file_id(p)).collect();
    // `known_id` relies on this: Windows has several ways to write one path.
    let dir = std::fs::canonicalize(dir)?;
    let mut entries: Vec<Entry> = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let mut meta = entry.metadata().ok()?;
            if meta.is_symlink() {
                let inside = format!("{rel}/{name}");
                let path = resolve(root, inside.trim_start_matches('/'), private)?;
                meta = std::fs::metadata(path).ok()?;
            } else if name.starts_with('.')
                || is_config(&name)
                || own.contains(&known_id(&entry.path(), &meta))
            {
                return None;
            }
            (meta.is_dir() || meta.is_file()).then(|| Entry {
                name,
                is_dir: meta.is_dir(),
                size: meta.len(),
            })
        })
        .collect();
    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
    Ok(entries)
}

/// `rest` = where in the share we are; "" is its top.
fn listing_page(share: &Share, rest: &str, entries: &[Entry]) -> Response {
    let mut rows = String::new();
    if !rest.is_empty() {
        rows += "<li><a href=\"../\">../</a></li>\n";
    }
    for e in entries {
        // The "./" keeps a name like "a:b" from being read as a protocol.
        let (href, name) = (
            format!("./{}", percent_encode(&e.name)),
            html_escape(&e.name),
        );
        rows += &match e.is_dir {
            true => format!("<li><a href=\"{href}/\">{name}/</a></li>\n"),
            false => format!(
                "<li><a href=\"{href}\">{name}</a><span>{}</span></li>\n",
                format_size(e.size)
            ),
        };
    }
    if entries.is_empty() {
        rows += "<li><span>(empty folder)</span></li>\n";
    }
    let title = html_escape(format!("{}/{rest}", share.name).trim_end_matches('/'));
    let page = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} - CastBuddy</title>
<style>
  body {{ margin: 0 auto; max-width: 760px; padding: 24px; background: #0b0d10; color: #e6e9ee; font-family: system-ui, sans-serif; }}
  h1 {{ font-size: 18px; font-weight: 600; word-break: break-word; }}
  ul {{ list-style: none; padding: 0; }}
  li {{ padding: 10px; border-bottom: 1px solid #1c2128; display: flex; justify-content: space-between; gap: 12px; }}
  a {{ color: #7cc7ff; text-decoration: none; word-break: break-word; }}
  a:hover {{ text-decoration: underline; }}
  span {{ color: #8b949e; font-size: 12px; white-space: nowrap; }}
</style>
</head>
<body>
<h1>{title}</h1>
<ul>
{rows}</ul>
</body>
</html>
"#
    );
    // No scripts at all; the inline style is ours.
    const CSP: &str =
        "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; \
                       frame-ancestors 'none'";
    (
        [
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, CSP),
        ],
        Html(page),
    )
        .into_response()
}

/// Send a file, in whole or the part that was asked for. Interrupted
/// downloads can be resumed as long as the file stays the same.
async fn serve_file(
    state: &SharedState,
    share: &Share,
    path: &Path,
    headers: &HeaderMap,
) -> Response {
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return not_found();
    };
    let Ok(meta) = file.metadata().await else {
        return not_found();
    };
    let len = meta.len();
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    let etag = format!("\"{:x}-{len:x}\"", modified.unwrap_or_default().as_nanos());
    let asked = |name: HeaderName| headers.get(name).and_then(|v| v.to_str().ok());

    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let content_type = content_type_for(path);
    // Media plays in the browser; anything else is saved. Either way it gets
    // its real name instead of the key in the URL.
    let how = if content_type == "application/octet-stream" {
        "attachment"
    } else {
        "inline"
    };
    let common = [
        (header::ETAG, etag.clone()),
        // May be stored, but only used after asking whether the link is
        // still valid.
        (header::CACHE_CONTROL, "private, no-cache".to_string()),
        (header::ACCEPT_RANGES, "bytes".to_string()),
        (header::CONTENT_TYPE, content_type.to_string()),
        (
            header::CONTENT_DISPOSITION,
            format!("{how}; filename*=UTF-8''{}", percent_encode(&name)),
        ),
    ];

    if asked(header::IF_NONE_MATCH).is_some_and(|tags| tags.split(',').any(|t| t.trim() == etag)) {
        return (StatusCode::NOT_MODIFIED, common).into_response();
    }
    // A part only makes sense if it belongs to the version the client has.
    let same_file = asked(header::IF_RANGE).is_none_or(|tag| tag == etag);
    let range = asked(header::RANGE)
        .filter(|_| same_file)
        .map_or(Span::All, |r| parse_range(r, len));
    let (status, start, count) = match range {
        Span::All => (StatusCode::OK, 0, len),
        Span::Part(start, end) => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        Span::Unsatisfiable => {
            let range = [(header::CONTENT_RANGE, format!("bytes */{len}"))];
            return (StatusCode::RANGE_NOT_SATISFIABLE, range).into_response();
        }
    };
    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return not_found();
    }
    let body = revocable(
        state,
        share,
        ReaderStream::with_capacity(file.take(count), 64 * 1024),
    );
    let mut resp = (
        status,
        common,
        [(header::CONTENT_LENGTH, count.to_string())],
        body,
    )
        .into_response();
    if status == StatusCode::PARTIAL_CONTENT {
        let range = format!("bytes {start}-{}/{len}", start + count - 1);
        resp.headers_mut().insert(
            header::CONTENT_RANGE,
            HeaderValue::try_from(range).expect("ASCII"),
        );
    }
    resp
}

/// The part of a file a `Range` header asks for; both ends inclusive.
#[derive(Debug, PartialEq)]
enum Span {
    All,
    Part(u64, u64),
    Unsatisfiable,
}

/// `bytes=start-end`, `bytes=start-` or `bytes=-last`. Anything else
/// (several ranges, nonsense) gets the whole file, as the standard allows.
fn parse_range(header: &str, len: u64) -> Span {
    let Some((from, to)) = header
        .trim()
        .strip_prefix("bytes=")
        .and_then(|r| r.split_once('-'))
    else {
        return Span::All;
    };
    match (from.parse::<u64>(), to.parse::<u64>()) {
        (Ok(from), Ok(to)) if from > to => Span::All,
        (Ok(from), Ok(to)) if from < len => Span::Part(from, to.min(len - 1)),
        (Ok(from), Err(_)) if to.is_empty() && from < len => Span::Part(from, len - 1),
        (Err(_), Ok(last)) if from.is_empty() && last > 0 && len > 0 => {
            Span::Part(len.saturating_sub(last), len - 1)
        }
        (Ok(_), Ok(_)) => Span::Unsatisfiable,
        (Ok(_), Err(_)) if to.is_empty() => Span::Unsatisfiable,
        (Err(_), Ok(_)) if from.is_empty() => Span::Unsatisfiable,
        _ => Span::All,
    }
}

/// Only types a browser cannot be tricked into running. Everything else
/// (HTML and SVG included) is offered as a download.
fn content_type_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" | "mov" | "gifv" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "ts" => "video/mp2t",
        "avi" => "video/x-msvideo",
        "mpg" | "mpeg" => "video/mpeg",
        "ogv" => "video/ogg",
        "m3u8" => "application/vnd.apple.mpegurl",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "txt" | "srt" | "vtt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=0-99", 1000), Span::Part(0, 99));
        assert_eq!(parse_range("bytes=100-", 1000), Span::Part(100, 999));
        assert_eq!(parse_range("bytes=900-5000", 1000), Span::Part(900, 999));
        assert_eq!(parse_range("bytes=-500", 1000), Span::Part(500, 999));
        assert_eq!(parse_range("bytes=-5000", 1000), Span::Part(0, 999));
        for bad in ["bytes=1000-", "bytes=1000-1001", "bytes=-0"] {
            assert_eq!(parse_range(bad, 1000), Span::Unsatisfiable, "{bad}");
        }
        assert_eq!(parse_range("bytes=0-", 0), Span::Unsatisfiable);
        for ignored in [
            "bytes=5-3",
            "bytes=0-99,200-299",
            "items=0-1",
            "bytes=-",
            "bytes=a-b",
            "bytes=1-x",
        ] {
            assert_eq!(parse_range(ignored, 1000), Span::All, "{ignored}");
        }
    }

    #[test]
    fn url_and_html_encoding() {
        assert_eq!(percent_encode("a b"), "a%20b");
        assert_eq!(
            redirect("../a b/\u{e4}").headers()[header::LOCATION],
            "../a%20b/%C3%A4"
        );
        assert_eq!(html_escape("<b>&'"), "&lt;b&gt;&amp;&#39;");
    }

    #[test]
    fn visitor_input_cannot_forge_or_break_log_lines() {
        assert_eq!(short("K7WQ2M8XABCDEFGH"), "K7WQ2M8X...");
        assert_eq!(short("abc"), "abc");
        // Used to panic: the 8th byte is in the middle of a character.
        assert_eq!(short("aaaaaaa\u{e9}xx"), "aaaaaaa?...");
        assert_eq!(short("\nINFO fake"), "?INFO?fa...");
    }

    #[test]
    fn the_watch_page_loads_nothing_from_elsewhere() {
        assert!(
            !WATCH_PAGE.contains("{{watch") && !WATCH_PAGE.contains("{{hls"),
            "{}",
            *WATCH_PAGE
        );
        assert!(
            !WATCH_PAGE.contains("://"),
            "third-party resource in the watch page"
        );
        assert_eq!(
            WATCH_PAGE.matches("\"_assets/").count(),
            3,
            "relative, for proxies with a path of their own"
        );
        // Inline code would be blocked by the page's own policy.
        assert!(!WATCH_PAGE.contains("<style") && !WATCH_PAGE.contains("<script>"));
    }

    fn library(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("castbuddy-share-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["media/party", "logs", ".git"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for file in [
            "castbuddy.toml",
            "Castbuddy.toml.bak",
            "mediamtx.generated.yml",
            "mediamtx.generated.yml.key",
            "key.pem",
            "logs/castbuddy.log",
            ".git/config",
            ".env",
            "movie.mp4",
            "media/party/night.mp4",
        ] {
            std::fs::write(dir.join(file), "x").unwrap();
        }
        dir
    }

    #[test]
    fn own_files_are_never_handed_out() {
        let dir = library("private");
        let mut cfg = Config::default();
        cfg.mediamtx.config_path = dir.join("mediamtx.generated.yml").to_string_lossy().into();
        cfg.mediamtx.tls_key = dir.join("key.pem").to_string_lossy().into();
        let mut private = private_files(&cfg, &dir.join("castbuddy.toml"));
        private.push(dir.join("logs")); // relative to the working directory in real life
        for ok in ["", "movie.mp4", "media", "media/party/night.mp4"] {
            assert!(resolve(&dir, ok, &private).is_some(), "{ok:?}");
        }
        for secret in [
            "castbuddy.toml",
            "Castbuddy.toml.bak",
            "mediamtx.generated.yml",
            "mediamtx.generated.yml.key",
            "key.pem",
            "logs",
            "logs/castbuddy.log",
            ".git/config",
            ".env",
            "media/../castbuddy.toml",
            "media//party",
            "..",
            "/etc/passwd",
            "media\\party",
            "C:/x",
            "nope.mp4",
        ] {
            assert!(
                resolve(&dir, secret, &private).is_none(),
                "{secret:?} must not be served"
            );
        }
        let names: Vec<String> = list(&dir, "", &dir, &private)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["media", "movie.mp4"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_do_not_lead_outside() {
        let dir = library("links");
        std::os::unix::fs::symlink("/etc/passwd", dir.join("media/out")).unwrap();
        std::os::unix::fs::symlink(dir.join("castbuddy.toml"), dir.join("media/harmless.txt"))
            .unwrap();
        std::fs::hard_link(dir.join("key.pem"), dir.join("media/hard.txt")).unwrap();
        std::os::unix::fs::symlink(dir.join("movie.mp4"), dir.join("media/fine.mp4")).unwrap();
        let private = [dir.join("castbuddy.toml"), dir.join("key.pem")];
        for bad in ["media/out", "media/harmless.txt", "media/hard.txt"] {
            assert!(resolve(&dir, bad, &private).is_none(), "{bad}");
        }
        assert!(resolve(&dir, "media/fine.mp4", &private).is_some());
        let names: Vec<String> = list(&dir, "media", &dir.join("media"), &private)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(
            names,
            ["party", "fine.mp4"],
            "only what can be opened is listed"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn viewers_are_counted_per_session_and_address() {
        let viewers = Viewers::default();
        let share = |id: &str| Share {
            id: id.into(),
            name: "n".into(),
            kind: "live".into(),
            target: "ingest".into(),
            expires: 0,
            created: 0,
        };
        let ip = |s: &str| ClientIp(s.parse().unwrap());
        assert!(
            viewers.seen(&share("A"), ip("192.0.2.1"), ""),
            "first request starts a visit"
        );
        assert_eq!(viewers.of_share("A"), 1);
        assert!(!viewers.seen(&share("A"), ip("192.0.2.1"), "s1"));
        assert_eq!(viewers.of_share("A"), 1);
        viewers.seen(&share("A"), ip("192.0.2.1"), "s2"); // same household
        viewers.seen(&share("B"), ip("192.0.2.9"), "s3");
        assert_eq!(
            (
                viewers.of_share("A"),
                viewers.of_share("B"),
                viewers.of_stream("ingest")
            ),
            (2, 1, 3)
        );
        viewers.sweep();
        assert_eq!(viewers.of_stream("ingest"), 3, "nobody left yet");
    }

    #[test]
    fn revoking_a_link_ends_what_it_started() {
        let open = OpenShares::default();
        let mut cfg = Config::default();
        for id in ["KEEP", "GONE"] {
            cfg.shares.push(Share {
                id: id.into(),
                name: "n".into(),
                kind: "file".into(),
                target: "x".into(),
                expires: 0,
                created: 0,
            });
        }
        open.follow(&cfg);
        let (kept, revoked) = (open.token("KEEP").unwrap(), open.token("GONE").unwrap());
        cfg.shares.pop();
        open.follow(&cfg);
        assert!(revoked.is_cancelled() && !kept.is_cancelled());
        assert!(
            open.token("GONE").is_none(),
            "too late for a request that was still being worked on"
        );
    }
}
