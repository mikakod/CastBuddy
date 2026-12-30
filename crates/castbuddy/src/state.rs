//! Everything the parts of the daemon share.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use axum::http::StatusCode;
use tokio::sync::{watch, Mutex, Notify, RwLock};
use tokio_util::sync::CancellationToken;

use crate::access::{AccessLog, RateLimiter, TrustedProxies, SHARE_LIMIT};
use crate::config::Config;
use crate::fanout::DestState;
use crate::local_tls::LocalTls;
use crate::managed::Managed;
use crate::mediamtx::{Live, MediaMtxClient};
use crate::player::Player;

/// Status code and a message for the dashboard.
pub type ApiError = (StatusCode, String);

pub struct AppState {
    /// The settings in force: `[server]` as it was when CastBuddy started,
    /// `[mediamtx]` as it was when MediaMTX did. Only the lists that the
    /// dashboard edits change in between.
    pub config: RwLock<Config>,
    pub config_path: PathBuf,
    /// Also serializes writers.
    file: Mutex<File>,
    /// What is wrong with the config file, for the dashboard.
    problems: StdMutex<Vec<String>>,
    /// Why share links do not work, if they do not.
    share_error: Option<String>,
    /// Requests to MediaMTX's API: short, and never allowed to hang.
    pub http: reqwest::Client,
    /// Media proxied to viewers: no overall deadline (a slow phone may take
    /// its time over a segment), only a stalled upstream is given up on.
    pub stream_http: reqwest::Client,
    pub mediamtx: MediaMtxClient,
    pub managed: Managed,
    /// What MediaMTX's web ports identify themselves with (managed mode).
    pub web_tls: LocalTls,
    /// Stream key changes that MediaMTX does not know about yet.
    pub key_changes: Mutex<KeyChanges>,
    /// What is being published right now.
    pub live: watch::Sender<Live>,
    /// Refresh `live` without waiting for the next poll.
    pub poll_now: Notify,
    pub fanout: Mutex<HashMap<String, DestState>>,
    pub player: Player,
    /// Dedup for the access log.
    pub access: AccessLog,
    /// Requests per visitor on the public share listener.
    pub rate: RateLimiter,
    pub proxies: TrustedProxies,
    /// Ends running downloads when their link is revoked.
    pub open_shares: crate::share::OpenShares,
    /// Who is watching through share links.
    pub viewers: crate::share::Viewers,
    /// Cancelled once, when the daemon is told to stop.
    pub shutdown: CancellationToken,
}

/// The config file as last read or written.
#[derive(Clone)]
struct File {
    text: String,
    config: Config,
}

#[derive(Default)]
pub struct KeyChanges {
    pub pending: bool,
    /// Paths of revoked keys whose publisher may still be connected.
    pub cut_off: BTreeSet<String>,
}

pub type SharedState = Arc<AppState>;

impl AppState {
    pub fn new(
        config: Config,
        config_path: PathBuf,
        config_text: String,
        share_error: Option<String>,
    ) -> SharedState {
        // Every upstream is MediaMTX, normally on loopback: short timeouts are
        // safe, and a system-wide HTTP proxy has no business in between.
        let web_tls = LocalTls::new();
        let own = reqwest::Certificate::from_der(&web_tls.certificate).expect("a certificate");
        let client = || {
            reqwest::Client::builder()
                .no_proxy()
                .add_root_certificate(own.clone())
                .connect_timeout(Duration::from_secs(3))
                .pool_max_idle_per_host(32)
                .tcp_keepalive(Duration::from_secs(30))
                .user_agent(concat!("CastBuddy/", env!("CARGO_PKG_VERSION")))
        };
        let http = client()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("reqwest client");
        let stream_http = client()
            .read_timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client");
        let open_shares = crate::share::OpenShares::default();
        open_shares.follow(&config);
        Arc::new(Self {
            problems: StdMutex::new(config.problems(&config_text)),
            share_error,
            mediamtx: MediaMtxClient::new(http.clone(), &config.mediamtx),
            proxies: TrustedProxies::new(&config.server.trusted_proxies),
            config: RwLock::new(config.clone()),
            config_path,
            file: Mutex::new(File {
                text: config_text,
                config,
            }),
            http,
            stream_http,
            managed: Managed::new(),
            web_tls,
            key_changes: Default::default(),
            live: watch::Sender::new(Live::default()),
            poll_now: Notify::new(),
            fanout: Mutex::new(HashMap::new()),
            player: Player::new(),
            access: AccessLog::default(),
            rate: RateLimiter::new(SHARE_LIMIT),
            open_shares,
            viewers: Default::default(),
            shutdown: CancellationToken::new(),
        })
    }

    pub fn live(&self) -> Live {
        self.live.borrow().clone()
    }

    /// Everything that needs the operator's attention, in plain words.
    pub fn warnings(&self) -> Vec<String> {
        let problems = self.problems.lock().unwrap_or_else(|e| e.into_inner());
        self.share_error
            .iter()
            .chain(problems.iter())
            .cloned()
            .collect()
    }

    /// Change destinations, stream keys or share links: apply `change` to a
    /// copy, write that to disk, and only then let the rest of the daemon see
    /// it. If the file was edited by hand in the meantime, those edits are
    /// picked up, not overwritten.
    pub async fn edit_config<T>(
        &self,
        change: impl FnOnce(&mut Config) -> Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        let mut known = self.file.lock().await;
        let mut file = self.read_file(&known).await?;
        let mut config = self.config.read().await.clone();
        config.take_lists(&file.config);
        let out = change(&mut config)?;
        file.config.take_lists(&config);
        file.text = crate::config_text::merge(&file.text, &file.config).map_err(internal)?;
        crate::files::write_private(&self.config_path, &file.text)
            .map_err(|e| internal(format!("cannot save {}: {e}", self.config_path.display())))?;
        *known = file;
        self.adopt(&known, false).await;
        Ok(out)
    }

    /// Pick up edits made to the config file by hand and return what it says.
    pub async fn reload_config(&self) -> Result<Config, ApiError> {
        let mut known = self.file.lock().await;
        let file = self.read_file(&known).await?;
        if file.text != known.text {
            tracing::info!("picked up the edited config");
            for problem in file.config.problems(&file.text) {
                tracing::warn!("config: {problem}");
            }
            *known = file;
            self.adopt(&known, false).await;
        }
        Ok(known.config.clone())
    }

    /// The settings for a new start of MediaMTX: from now on, those in the
    /// file are in force.
    pub async fn config_for_mediamtx(&self) -> Config {
        let file = self.file.lock().await;
        self.adopt(&file, true).await;
        self.config.read().await.clone()
    }

    async fn adopt(&self, file: &File, mediamtx_too: bool) {
        let mut config = self.config.read().await.clone();
        config.take_lists(&file.config);
        // Who runs MediaMTX is settled when CastBuddy starts.
        if mediamtx_too && file.config.mediamtx.mode == config.mediamtx.mode {
            config.mediamtx = file.config.mediamtx.clone();
        }
        let mut problems = file.config.problems(&file.text);
        problems.extend(config.waiting_for(&file.config).map(String::from));
        *self.problems.lock().unwrap_or_else(|e| e.into_inner()) = problems;
        self.open_shares.follow(&config);
        *self.config.write().await = config;
    }

    /// What the file says now, or what is `known` if there is none anymore.
    async fn read_file(&self, known: &File) -> Result<File, ApiError> {
        let text = match tokio::fs::read_to_string(&self.config_path).await {
            Ok(text) if text != known.text => text,
            Ok(_) => return Ok(known.clone()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(known.clone()),
            Err(e) => {
                return Err(internal(format!(
                    "reading {}: {e}",
                    self.config_path.display()
                )))
            }
        };
        // Saving over a file with a typo in it would throw the edits away.
        let config = Config::parse(&text).map_err(|e| {
            (
                StatusCode::CONFLICT,
                format!(
                    "{} was edited but is not valid, fix it first: {e:#}",
                    self.config_path.display()
                ),
            )
        })?;
        Ok(File { text, config })
    }
}

pub fn internal(e: impl std::fmt::Display) -> ApiError {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_state(name: &str) -> SharedState {
        let path = std::env::temp_dir().join(format!(
            "castbuddy-state-{}-{name}.toml",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let (cfg, text) = Config::load_or_create(&path).unwrap();
        AppState::new(cfg, path, text, None)
    }

    fn add_link(cfg: &mut Config) -> Result<(), ApiError> {
        cfg.shares.push(crate::config::Share {
            id: "NEW".into(),
            name: "n".into(),
            kind: "live".into(),
            target: "ingest".into(),
            expires: 0,
            created: 0,
        });
        Ok(())
    }

    #[tokio::test]
    async fn hand_edits_survive_changes_from_the_dashboard() {
        let state = temp_state("merge");
        let edited = std::fs::read_to_string(&state.config_path)
            .unwrap()
            .replace(
                "strict = false",
                "strict = true # since the party\ntypo = 1",
            );
        std::fs::write(&state.config_path, edited).unwrap();
        assert!(state.warnings().is_empty());
        state.edit_config(add_link).await.unwrap();
        let text = std::fs::read_to_string(&state.config_path).unwrap();
        let on_disk = Config::parse(&text).unwrap();
        assert!(on_disk.mediamtx.strict && on_disk.shares.len() == 1);
        assert!(text.contains("# since the party"), "comments survive too");
        assert!(
            state.warnings()[0].contains("typo"),
            "{:?}",
            state.warnings()
        );
        std::fs::write(&state.config_path, text.replace("typo = 1", "")).unwrap();
        state.reload_config().await.unwrap();
        state.config_for_mediamtx().await;
        assert!(state.warnings().is_empty(), "{:?}", state.warnings());
        std::fs::remove_file(&state.config_path).unwrap();
    }

    /// MediaMTX goes on with what it was started with, so everything that talks
    /// to it has to do the same.
    #[tokio::test]
    async fn edited_settings_wait_for_a_restart() {
        let state = temp_state("wait");
        let edit = |from: &str, to: &str| {
            let text = std::fs::read_to_string(&state.config_path).unwrap();
            assert!(text.contains(from), "{from}");
            std::fs::write(&state.config_path, text.replace(from, to)).unwrap();
        };
        let port = |config: &Config| config.mediamtx.rtmp_port();
        edit("127.0.0.1:1935", "127.0.0.1:2935");
        state.edit_config(add_link).await.unwrap();
        assert_eq!(port(&*state.config.read().await), 1935);
        assert_eq!(state.config.read().await.shares.len(), 1);
        assert_eq!(state.warnings().len(), 1);
        assert!(state.warnings()[0].contains("Restart MediaMTX"));
        assert_eq!(port(&state.config_for_mediamtx().await), 2935);
        assert!(state.warnings().is_empty());

        // These two are settled for as long as CastBuddy runs.
        edit("public_port = 49989", "public_port = 50000");
        edit("mode = \"managed\"", "mode = \"external\"");
        assert_eq!(
            state.reload_config().await.unwrap().mediamtx.mode,
            crate::config::MediaMtxMode::External
        );
        let config = state.config_for_mediamtx().await;
        assert_eq!(config.server.public_port, 49989);
        assert_eq!(config.mediamtx.mode, crate::config::MediaMtxMode::Managed);
        assert!(state.warnings()[0].contains("restart CastBuddy"));
        std::fs::remove_file(&state.config_path).unwrap();
    }

    #[tokio::test]
    async fn a_broken_config_file_is_never_overwritten() {
        let state = temp_state("broken");
        std::fs::write(&state.config_path, "[server\nport = 1").unwrap();
        let (status, message) = state.edit_config(add_link).await.unwrap_err();
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(message.contains("fix it first"), "{message}");
        assert_eq!(
            std::fs::read_to_string(&state.config_path).unwrap(),
            "[server\nport = 1"
        );
        assert!(
            state.config.read().await.shares.is_empty(),
            "nothing changed in memory either"
        );
        std::fs::remove_file(&state.config_path).unwrap();
    }

    #[tokio::test]
    async fn a_failed_change_changes_nothing() {
        let state = temp_state("failed");
        let before = std::fs::read_to_string(&state.config_path).unwrap();
        let result: Result<(), _> = state
            .edit_config(|cfg| {
                add_link(cfg)?;
                Err((StatusCode::NOT_FOUND, "no".into()))
            })
            .await;
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&state.config_path).unwrap(), before);
        assert!(state.config.read().await.shares.is_empty());
        std::fs::remove_file(&state.config_path).unwrap();
    }
}
