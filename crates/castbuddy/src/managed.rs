//! Managed mode: run MediaMTX as a child process and keep it running.

use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::access::{Allowance, Bucket};
use crate::config::{Config, MediaMtxMode};
use crate::mtx_config::{self, ApiAuth, Version};
use crate::state::{AppState, KeyChanges, SharedState};

const FIRST_RETRY: Duration = Duration::from_secs(1);
const MAX_RETRY: Duration = Duration::from_secs(60);
/// A run at least this long counts as healthy and resets the retry delay.
const STABLE_AFTER: Duration = Duration::from_secs(60);
/// How long MediaMTX may take until its API answers.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Lines of MediaMTX that go into our log. It writes some for every connection
/// a stranger makes, and filling the disk is not for strangers to decide.
const LOG_LIMIT: Allowance = Allowance {
    rate: 1.0,
    burst: 1000.0,
};

pub struct Managed {
    inner: Mutex<Inner>,
    /// Why MediaMTX is not running, for the dashboard.
    trouble: StdMutex<Option<String>>,
}

struct Inner {
    child: Option<Child>,
    /// False before the first start and during shutdown.
    wanted: bool,
    started: Instant,
    retry_at: Option<Instant>,
    retry_after: Duration,
}

impl Managed {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                child: None,
                wanted: false,
                started: Instant::now(),
                retry_at: None,
                retry_after: FIRST_RETRY,
            }),
            trouble: StdMutex::new(None),
        }
    }

    pub fn trouble(&self) -> Option<String> {
        self.trouble
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Remember what is wrong. True = this is news.
    fn set_trouble(&self, what: Option<String>) -> bool {
        let mut trouble = self.trouble.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::replace(&mut *trouble, what.clone()) != what
    }
}

impl AppState {
    /// (Re)start MediaMTX with a freshly generated config and wait until it
    /// answers. If that fails the supervisor keeps trying; the error says why.
    pub async fn restart_mediamtx(&self) -> Result<(), String> {
        let mut inner = self.managed.inner.lock().await;
        // Wait for the old process to be gone: its ports are needed.
        if let Some(mut child) = inner.child.take() {
            let _ = child.kill().await;
            self.nothing_is_live();
        }
        inner.wanted = true;
        inner.retry_after = FIRST_RETRY;
        self.launch(&mut inner).await
    }

    pub async fn stop_mediamtx(&self) {
        let mut inner = self.managed.inner.lock().await;
        inner.wanted = false;
        if let Some(mut child) = inner.child.take() {
            let _ = child.kill().await;
            tracing::info!("MediaMTX stopped");
        }
    }

    /// All streams ended together with MediaMTX.
    fn nothing_is_live(&self) {
        self.live.send_modify(|live| {
            live.streams.clear();
            live.source = None;
        });
    }

    async fn launch(&self, inner: &mut Inner) -> Result<(), String> {
        let result = self.try_launch(inner).await;
        match &result {
            Ok(()) => {
                self.managed.set_trouble(None);
                inner.retry_at = None;
            }
            Err(why) => {
                if self.managed.set_trouble(Some(why.clone())) {
                    tracing::error!("MediaMTX is not running: {why}");
                }
                inner.retry_at = Some(Instant::now() + inner.retry_after);
                inner.retry_after = (inner.retry_after * 2).min(MAX_RETRY);
            }
        }
        self.poll_now.notify_one();
        result
    }

    /// Generate MediaMTX's config file for the installed version, which is
    /// returned if the binary tells it.
    pub async fn write_mediamtx_config(&self, cfg: &Config) -> Result<Option<Version>, String> {
        let version = installed_version(&cfg.mediamtx.binary).await?;
        let auth = self.mediamtx.auth().unwrap_or_else(ApiAuth::random);
        let path = &cfg.mediamtx.config_path;
        crate::files::write_private(
            std::path::Path::new(path),
            &mtx_config::render(cfg, version, &auth),
        )
        .map_err(|e| format!("cannot write {path}: {e}"))?;
        Ok(version)
    }

    /// Tell MediaMTX about changed stream keys, right now and for its next
    /// start, and end the stream on the path of a key that was `revoked`.
    /// Everybody else's streams go on. What fails is made up for by the
    /// poller as soon as MediaMTX answers again.
    pub async fn apply_keys(&self, revoked: Option<&str>) -> Result<(), String> {
        let mut todo = self.key_changes.lock().await;
        todo.pending = true;
        todo.cut_off.extend(revoked.map(String::from));
        self.settle_keys(&mut todo).await
    }

    /// Called whenever MediaMTX answers: catch up on changes it missed. One
    /// that is not ours (external mode) also forgets the keys each time it
    /// restarts, which can be over before anybody notices.
    pub async fn keep_keys_known(&self) {
        let mut todo = self.key_changes.lock().await;
        if !todo.pending {
            let cfg = self.config.read().await.clone();
            if cfg.mediamtx.mode == MediaMtxMode::Managed || cfg.publish_keys.is_empty() {
                return;
            }
            let wanted = mtx_config::auth_users(&cfg, self.mediamtx.auth().as_ref());
            todo.pending = self
                .mediamtx
                .users()
                .await
                .is_ok_and(|users| !mtx_config::same_users(&wanted, &users));
        }
        if todo.pending {
            match self.settle_keys(&mut todo).await {
                Ok(()) => tracing::info!("passed the stream keys on to MediaMTX"),
                Err(e) => tracing::debug!("stream keys still not passed on: {e}"),
            }
        }
    }

    async fn settle_keys(&self, todo: &mut KeyChanges) -> Result<(), String> {
        let cfg = self.config.read().await.clone();
        if cfg.mediamtx.mode == MediaMtxMode::Managed {
            // MediaMTX watches this file; in strict mode it also adds the path.
            self.write_mediamtx_config(&cfg).await?;
        }
        let users = mtx_config::auth_users(&cfg, self.mediamtx.auth().as_ref());
        self.mediamtx
            .patch_auth(users)
            .await
            .map_err(|e| format!("{e:#}"))?;
        while let Some(path) = todo.cut_off.first().cloned() {
            if self
                .mediamtx
                .kick_publisher(&path)
                .await
                .map_err(|e| format!("{e:#}"))?
            {
                tracing::info!("disconnected the publisher on `{path}`: the key was revoked");
            }
            todo.cut_off.remove(&path);
        }
        todo.pending = false;
        self.poll_now.notify_one();
        Ok(())
    }

    async fn try_launch(&self, inner: &mut Inner) -> Result<(), String> {
        let cfg = self.config_for_mediamtx().await;
        let binary = cfg.mediamtx.binary.as_str();
        self.web_tls.save(&cfg.mediamtx)?;
        let version = self.write_mediamtx_config(&cfg).await?;
        self.mediamtx.retarget(&cfg.mediamtx);

        let mut cmd = Command::new(crate::platform::program(binary));
        cmd.arg(&cfg.mediamtx.config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        crate::platform::prepare_child(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| cannot_run(binary, &e))?;
        let last_error = Arc::new(StdMutex::new(None));
        if let Some(out) = child.stdout.take() {
            tokio::spawn(log_pipe(out, last_error.clone()));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(log_pipe(err, last_error.clone()));
        }

        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                // Let the pipe deliver the reason.
                tokio::time::sleep(Duration::from_millis(100)).await;
                let reason = last_error.lock().unwrap_or_else(|e| e.into_inner()).take();
                return Err(
                    reason.map_or_else(|| format!("it stopped at once ({status})"), explain)
                );
            }
            if self.mediamtx.paths().await.is_ok() {
                break;
            }
            if Instant::now() > deadline {
                tracing::warn!("MediaMTX is running but its API does not answer yet");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tracing::info!(
            "MediaMTX {}started ({binary})",
            version.map(|v| format!("{v} ")).unwrap_or_default()
        );
        inner.child = Some(child);
        inner.started = Instant::now();
        Ok(())
    }
}

/// Bring MediaMTX back whenever it is not running but should be.
pub async fn supervisor(state: SharedState) {
    if state.config.read().await.mediamtx.mode != MediaMtxMode::Managed {
        return;
    }
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = state.shutdown.cancelled() => return,
        }
        let mut inner = state.managed.inner.lock().await;
        if !inner.wanted || state.shutdown.is_cancelled() {
            continue;
        }
        if let Some(child) = inner.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    tracing::error!("MediaMTX stopped unexpectedly ({status}), restarting it");
                    state.nothing_is_live();
                    inner.child = None;
                    inner.retry_at = Some(Instant::now() + inner.retry_after);
                    inner.retry_after = (inner.retry_after * 2).min(MAX_RETRY);
                }
                Ok(None) => {
                    if inner.started.elapsed() > STABLE_AFTER {
                        inner.retry_after = FIRST_RETRY;
                    }
                    continue;
                }
                Err(e) => {
                    tracing::warn!("cannot check on MediaMTX: {e}");
                    continue;
                }
            }
        }
        if inner.retry_at.is_none_or(|t| Instant::now() >= t) {
            let _ = state.launch(&mut inner).await;
        }
    }
}

/// Ask the binary for its version. Ok(None) = it runs but does not say.
async fn installed_version(binary: &str) -> Result<Option<Version>, String> {
    let mut cmd = Command::new(crate::platform::program(binary));
    cmd.arg("--version").stdin(Stdio::null()).kill_on_drop(true);
    crate::platform::prepare_child(&mut cmd);
    match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
        Ok(Ok(out)) => Ok(Version::parse(&String::from_utf8_lossy(&out.stdout))),
        Ok(Err(e)) => Err(cannot_run(binary, &e)),
        Err(_) => Ok(None),
    }
}

fn cannot_run(binary: &str, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => format!(
            "`{binary}` was not found. Install MediaMTX (github.com/bluenviron/mediamtx/releases) \
             or set `binary` under [mediamtx] to its location"
        ),
        _ => format!("`{binary}` cannot be started: {e}"),
    }
}

/// Add what to do about it to the errors people actually run into.
fn explain(raw: String) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("address already in use")
        || lower.contains("only one usage of each socket address")
    {
        format!("{raw} - another program uses that port, often a second CastBuddy or MediaMTX. Close it and this fixes itself")
    } else if lower.contains("unknown field") {
        format!("{raw} - this MediaMTX version is not supported, please update it")
    } else {
        raw
    }
}

/// Pass MediaMTX's output on to our log and keep the last fatal message.
async fn log_pipe(
    stream: impl tokio::io::AsyncRead + Unpin,
    last_error: Arc<StdMutex<Option<String>>>,
) {
    let (mut left, mut skipped) = (Bucket::full(LOG_LIMIT), 0);
    crate::platform::each_line(stream, |line| {
        let level = log_level(line);
        // Messages about one connection start with its component; what brings
        // the whole process down does not.
        if let Some(("ERR", text)) = level.filter(|(_, text)| !text.starts_with('[')) {
            *last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.to_string());
        }
        if !left.take(LOG_LIMIT) {
            skipped += 1;
            return;
        }
        if skipped > 0 {
            tracing::warn!(target: "mediamtx", "({skipped} lines left out, there are too many)");
            skipped = 0;
        }
        match level {
            Some(("ERR", _)) => tracing::error!(target: "mediamtx", "{line}"),
            Some(("WAR", _)) => tracing::warn!(target: "mediamtx", "{line}"),
            _ => tracing::info!(target: "mediamtx", "{line}"),
        }
    })
    .await;
}

/// `2026/12/30 02:17:33 ERR message` or `ERR: message` -> ("ERR", "message").
fn log_level(line: &str) -> Option<(&'static str, &str)> {
    ["ERR", "WAR"].into_iter().find_map(|level| {
        let (before, text) = line.split_once(level)?;
        let is_level = before
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '/' | ':' | ' ' | '.'));
        is_level.then(|| (level, text.trim_start_matches([':', ' '])))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mediamtx_errors_are_recognised() {
        assert_eq!(
            log_level(
                "2026/12/30 02:17:33 ERR listen tcp 127.0.0.1:1935: bind: address already in use"
            ),
            Some((
                "ERR",
                "listen tcp 127.0.0.1:1935: bind: address already in use"
            ))
        );
        assert_eq!(
            log_level("ERR: json: unknown field \"moq\""),
            Some(("ERR", "json: unknown field \"moq\""))
        );
        assert_eq!(
            log_level("2026/12/30 02:17:33 INF [RTMP] listener opened"),
            None
        );
        // "ERR" inside a message is not a level.
        assert_eq!(
            log_level("2026/12/30 02:17:33 INF path FERRY created"),
            None
        );
    }

    #[test]
    fn common_errors_say_what_to_do() {
        for raw in [
            "listen tcp 127.0.0.1:1935: bind: address already in use",
            "listen tcp 127.0.0.1:1935: bind: Only one usage of each socket address (protocol/network address/port) is normally permitted.",
        ] {
            assert!(explain(raw.into()).contains("another program uses that port"));
        }
        assert_eq!(explain("something else".into()), "something else");
    }

    #[tokio::test]
    async fn a_missing_binary_is_explained() {
        let e = installed_version("castbuddy-no-such-binary")
            .await
            .unwrap_err();
        assert!(e.contains("was not found") && e.contains("binary"), "{e}");
    }
}
