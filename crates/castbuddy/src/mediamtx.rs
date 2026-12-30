//! MediaMTX as seen by the rest of the daemon: a small client for its control
//! API, and the poller that keeps track of what is live.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use anyhow::bail;
use axum::http::{Method, StatusCode};
use serde::Deserialize;
use serde_json::Value;

use crate::config::{
    host_port, join_host_port, MediaMtxConfig, MediaMtxMode, INGEST_PATH, PLAYER_PATH,
};
use crate::mtx_config::ApiAuth;
use crate::state::SharedState;

/// Client for the MediaMTX control API (/v3).
pub struct MediaMtxClient {
    http: reqwest::Client,
    target: RwLock<Target>,
}

#[derive(Clone)]
struct Target {
    base: String,
    auth: Option<ApiAuth>,
}

impl Target {
    fn new(mt: &MediaMtxConfig, auth: Option<ApiAuth>) -> Self {
        let written = mt.api_url.trim().parse::<reqwest::Url>().ok();
        let base = match written.filter(|_| mt.mode == MediaMtxMode::External) {
            // Somebody else decides where it is, maybe below a path or on the
            // usual web ports.
            Some(mut url) => {
                let _ = (url.set_username(""), url.set_password(None));
                url.as_str().trim_end_matches('/').to_string()
            }
            // The generated config makes MediaMTX listen here.
            None => {
                let (host, port) = host_port(&mt.api_url, 9997);
                format!("http://{}", join_host_port(&host, port))
            }
        };
        Self { base, auth }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PathInfo {
    pub name: String,
    pub ready: bool,
    /// When the stream started, RFC 3339.
    pub ready_time: Option<String>,
    /// The connected publisher.
    pub source: Option<Source>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Source {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
}

impl Source {
    /// Collection this connection lives in, e.g. `rtmpConn` -> `rtmpconns`.
    fn collection(&self) -> Option<String> {
        let known = self.kind.ends_with("Conn") || self.kind.ends_with("Session");
        (known && !self.id.is_empty()).then(|| format!("{}s", self.kind.to_ascii_lowercase()))
    }
}

impl PathInfo {
    /// True while a publisher is attached and its tracks are known.
    pub fn is_publishing(&self) -> bool {
        self.ready && self.source.as_ref().is_some_and(|s| !s.id.is_empty())
    }
}

impl MediaMtxClient {
    pub fn new(http: reqwest::Client, mt: &MediaMtxConfig) -> Self {
        let auth = match mt.mode {
            MediaMtxMode::Managed => Some(ApiAuth::random()),
            MediaMtxMode::External => ApiAuth::from_url(&mt.api_url),
        };
        Self {
            http,
            target: RwLock::new(Target::new(mt, auth)),
        }
    }

    /// Credentials this daemon uses. None = external MediaMTX without any.
    pub fn auth(&self) -> Option<ApiAuth> {
        self.target().auth
    }

    /// Follow a changed `api_url`.
    pub fn retarget(&self, mt: &MediaMtxConfig) {
        let auth = self.auth();
        *self.target.write().unwrap_or_else(|e| e.into_inner()) = Target::new(mt, auth);
    }

    fn target(&self) -> Target {
        self.target
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<reqwest::Response> {
        let Target { base, auth } = self.target();
        let mut req = self.http.request(method, format!("{base}{path}"));
        if let Some(auth) = auth {
            req = req.basic_auth(auth.user, Some(auth.pass));
        }
        if let Some(body) = body {
            req = req.json(&body);
        }
        let resp = match req.send().await {
            Ok(resp) => resp,
            Err(e) if e.is_connect() => bail!("MediaMTX does not answer at {base}"),
            Err(e) => bail!("MediaMTX at {base}: {}", root_cause(&e)),
        };
        match resp.status() {
            s if s.is_success() => Ok(resp),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                bail!("a MediaMTX that does not belong to this CastBuddy answers at {base}")
            }
            s => {
                let text = resp.text().await.unwrap_or_default();
                bail!(
                    "MediaMTX answered {s}: {}",
                    text.chars().take(200).collect::<String>()
                )
            }
        }
    }

    pub async fn paths(&self) -> anyhow::Result<Vec<PathInfo>> {
        #[derive(Deserialize)]
        struct List {
            #[serde(default)]
            items: Vec<PathInfo>,
        }
        let list: List = self
            .call(Method::GET, "/v3/paths/list?itemsPerPage=1000", None)
            .await?
            .json()
            .await?;
        Ok(list.items)
    }

    /// The user database MediaMTX works with right now.
    pub async fn users(&self) -> anyhow::Result<Value> {
        let mut config: Value = self
            .call(Method::GET, "/v3/config/global/get", None)
            .await?
            .json()
            .await?;
        Ok(config["authInternalUsers"].take())
    }

    /// Replace the user database at runtime: no restart, publishers stay
    /// connected.
    pub async fn patch_auth(&self, users: Vec<Value>) -> anyhow::Result<()> {
        let body = serde_json::json!({ "authInternalUsers": users });
        self.call(Method::PATCH, "/v3/config/global/patch", Some(body))
            .await?;
        Ok(())
    }

    /// Disconnect whoever publishes to `path`. MediaMTX checks credentials
    /// only when a connection starts, so revoking a key alone would let a
    /// running stream go on forever. True = somebody was disconnected.
    pub async fn kick_publisher(&self, path: &str) -> anyhow::Result<bool> {
        let mut kicked = false;
        // Encoders reconnect at once; make sure they meet the new rules.
        for _ in 0..5 {
            let source = self
                .paths()
                .await?
                .into_iter()
                .find(|p| p.name == path)
                .and_then(|p| p.source);
            let Some((source, collection)) = source
                .and_then(|s| Some((s.collection()?, s)))
                .map(|(c, s)| (s, c))
            else {
                break;
            };
            self.call(
                Method::POST,
                &format!("/v3/{collection}/kick/{}", source.id),
                None,
            )
            .await?;
            kicked = true;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Ok(kicked)
    }

    /// Address a publisher connects from.
    async fn publisher_ip(&self, source: &Source) -> Option<String> {
        let path = format!("/v3/{}/get/{}", source.collection()?, source.id);
        let conn: Value = self
            .call(Method::GET, &path, None)
            .await
            .ok()?
            .json()
            .await
            .ok()?;
        let addr = conn.get("remoteAddr")?.as_str()?;
        Some(
            addr.parse::<SocketAddr>()
                .map_or_else(|_| addr.to_string(), |a| a.ip().to_canonical().to_string()),
        )
    }
}

/// The innermost reason; reqwest's own message only repeats the URL.
fn root_cause(e: &dyn std::error::Error) -> String {
    let mut cause = e;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

// ---------- what is live right now ----------

/// Snapshot of the last poll. Everything that wants to know what is live
/// (dashboard, relays) reads this instead of asking MediaMTX itself.
#[derive(Debug, Clone, Default)]
pub struct Live {
    /// Why MediaMTX could not be asked; None = it answered.
    pub error: Option<String>,
    /// Streams being published.
    pub streams: Vec<PathInfo>,
    /// The one relays and the preview follow.
    pub source: Option<String>,
}

/// Which stream gets relayed. Our own (`ingest`, `player`) always win over a
/// guest's, and among equals the one already on air stays there: nobody can
/// take over a running relay by starting to stream as well.
pub fn pick_source(streams: &[PathInfo], current: Option<&str>) -> Option<String> {
    let own = |p: &PathInfo| p.name == INGEST_PATH || p.name == PLAYER_PATH;
    streams
        .iter()
        .min_by_key(|p| {
            (
                !own(p),
                current != Some(p.name.as_str()),
                p.name != INGEST_PATH,
                p.ready_time.clone(),
                p.name.clone(),
            )
        })
        .map(|p| p.name.clone())
}

const POLL: Duration = Duration::from_secs(2);

/// Poll MediaMTX, publish the result as `state.live`, and log who starts and
/// stops streaming (transitions only, so the log stays short).
pub async fn poller(state: SharedState) {
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut on_air: HashMap<String, (Instant, String)> = HashMap::new();
    let mut was_down = false;
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = state.poll_now.notified() => {}
            _ = state.shutdown.cancelled() => return,
        }
        state.viewers.sweep();
        let streams = match state.mediamtx.paths().await {
            Ok(paths) => paths
                .into_iter()
                .filter(PathInfo::is_publishing)
                .collect::<Vec<_>>(),
            Err(e) => {
                if !std::mem::replace(&mut was_down, true) {
                    tracing::warn!("{e:#}");
                }
                state
                    .live
                    .send_modify(|live| live.error = Some(format!("{e:#}")));
                continue;
            }
        };
        if std::mem::take(&mut was_down) {
            tracing::info!("MediaMTX answers again");
        }
        state.keep_keys_known().await;

        on_air.retain(|name, (since, _)| {
            let still = streams.iter().any(|p| p.name == *name);
            if !still {
                tracing::info!(
                    target: "access",
                    "stream ended: path={name} duration={}", human_secs(since.elapsed().as_secs())
                );
            }
            still
        });
        for p in &streams {
            let source = p.source.clone().unwrap_or_default();
            // A different connection on the same path is a new publisher.
            if on_air.get(&p.name).is_some_and(|(_, id)| *id == source.id) {
                continue;
            }
            let ip = state.mediamtx.publisher_ip(&source).await;
            tracing::info!(
                target: "access",
                "stream started: path={} publisher={} via={}",
                p.name, ip.as_deref().unwrap_or("unknown"), source.kind
            );
            on_air.insert(p.name.clone(), (Instant::now(), source.id));
        }

        state.live.send_modify(|live| {
            let source = pick_source(&streams, live.source.as_deref());
            *live = Live {
                error: None,
                streams,
                source,
            };
        });
    }
}

pub fn human_secs(s: u64) -> String {
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{}s", s / 60, s % 60),
        _ => format!("{}h{}m", s / 3600, (s % 3600) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(names: &[&str]) -> Vec<PathInfo> {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| PathInfo {
                name: name.to_string(),
                ready: true,
                ready_time: Some(format!("2026-01-01T00:00:0{i}Z")),
                source: Some(Source {
                    kind: "rtmpConn".into(),
                    id: format!("id{i}"),
                }),
            })
            .collect()
    }

    #[test]
    fn a_guest_never_takes_over_a_running_relay() {
        let pick = |names: &[&str], current| pick_source(&live(names), current);
        assert_eq!(pick(&[], None), None);
        assert_eq!(
            pick(&["guest", "ingest"], Some("ingest")),
            Some("ingest".into())
        );
        assert_eq!(
            pick(&["guest", "player"], Some("player")),
            Some("player".into())
        );
        // The owner going live does take over from a guest.
        assert_eq!(
            pick(&["guest", "ingest"], Some("guest")),
            Some("ingest".into())
        );
        // Whatever is on air stays on air among equals ...
        assert_eq!(
            pick(&["ingest", "player"], Some("player")),
            Some("player".into())
        );
        assert_eq!(pick(&["anna", "ben"], Some("ben")), Some("ben".into()));
        // ... otherwise ingest first, then whoever started first.
        assert_eq!(pick(&["player", "ingest"], None), Some("ingest".into()));
        assert_eq!(pick(&["zoe", "anna"], Some("gone")), Some("zoe".into()));
    }

    #[test]
    fn mediamtx_replies_are_understood() {
        let p: PathInfo = serde_json::from_str(
            r#"{"name":"guest","ready":true,"readyTime":"2026-12-30T02:00:00Z","tracks":["H264"],
                "source":{"type":"rtmpsConn","id":"ab-1"},"readers":[{"type":"hlsMuxer"}],"bytesReceived":5}"#,
        )
        .unwrap();
        assert!(p.is_publishing());
        assert_eq!(
            p.source.unwrap().collection().as_deref(),
            Some("rtmpsconns")
        );
        let idle: PathInfo =
            serde_json::from_str(r#"{"name":"x","ready":false,"source":null}"#).unwrap();
        assert!(!idle.is_publishing());
        let web = Source {
            kind: "webRTCSession".into(),
            id: "1".into(),
        };
        assert_eq!(web.collection().as_deref(), Some("webrtcsessions"));
        // A source MediaMTX pulls itself is not a connection to kick.
        assert_eq!(
            Source {
                kind: "rpiCameraSource".into(),
                id: "1".into()
            }
            .collection(),
            None
        );
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(
            (human_secs(59), human_secs(61), human_secs(3700)),
            ("59s".into(), "1m1s".into(), "1h1m".into())
        );
    }
}
