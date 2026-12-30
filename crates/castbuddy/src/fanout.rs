//! Relays: while something is live, one `ffmpeg -c copy` per enabled
//! destination pushes it there. A relay that fails is retried with growing
//! delays; a stable run resets the delay.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::process::{Child, Command};

use crate::config::Destination;
use crate::state::SharedState;

const LOG_LINES: usize = 200;
const BASE_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// A run at least this long is considered stable -> reset backoff.
const STABLE_AFTER: Duration = Duration::from_secs(60);
/// With a wrong key, some destinations take the connection and hang up a moment
/// later. Only what lasts longer counts as running.
const SETTLED_AFTER: Duration = Duration::from_secs(5);
/// A destination that takes nothing for this long is gone. By itself, ffmpeg
/// can wait for many minutes. (The source is not the reason: MediaMTX ends a
/// stream after 10 seconds without data.)
const SILENCE_LIMIT: Duration = Duration::from_secs(20);
/// How often children are checked on, besides every change of what is live.
const TICK: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Switched off.
    Stopped,
    /// Switched on, but nothing is live to relay.
    Waiting,
    /// Started, but the destination has not taken the stream yet.
    Connecting,
    Running,
    /// Failed; the next try is due soon.
    Backoff,
}

impl Status {
    pub fn as_str(&self) -> &'static str {
        match self {
            Status::Stopped => "stopped",
            Status::Waiting => "waiting",
            Status::Connecting => "connecting",
            Status::Running => "running",
            Status::Backoff => "backoff",
        }
    }
}

/// The last lines a relay had to say, with every key removed.
#[derive(Clone, Default)]
pub struct LogBuffer(Arc<Mutex<VecDeque<String>>>);

impl LogBuffer {
    fn push(&self, line: String) {
        let mut lines = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if lines.len() >= LOG_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    pub fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

/// One running ffmpeg and what it was started with.
struct Relay {
    child: Child,
    source: String,
    started: Instant,
    sent: Arc<Mutex<Sent>>,
    /// The last thing ffmpeg said: the reason, if it fails.
    said: Arc<Mutex<Option<String>>>,
}

/// Where a relay sends to: the URL with the key in it, and whether the server
/// may show any certificate.
type Target = (String, bool);

/// How much went out so far, and when that number last grew.
struct Sent {
    bytes: u64,
    at: Instant,
}

pub struct DestState {
    pub status: Status,
    pub last_error: Option<String>,
    pub logs: LogBuffer,
    /// Where the last attempt went: what `last_error` is about.
    target: Option<Target>,
    relay: Option<Relay>,
    retry_at: Option<Instant>,
    backoff: Duration,
}

impl Default for DestState {
    fn default() -> Self {
        Self {
            status: Status::Stopped,
            last_error: None,
            logs: LogBuffer::default(),
            target: None,
            relay: None,
            retry_at: None,
            backoff: BASE_BACKOFF,
        }
    }
}

impl DestState {
    /// Note something in both the relay's log and ours.
    fn note(&self, name: &str, msg: &str) {
        tracing::info!("relay {name:?}: {msg}");
        self.logs.push(format!("> {msg}"));
    }

    fn failed(&mut self, name: &str, why: String) {
        let wait = self.backoff;
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
        tracing::warn!("relay {name:?}: {why}; next try in {}s", wait.as_secs());
        self.logs
            .push(format!("> {why}; next try in {}s", wait.as_secs()));
        self.last_error = Some(why);
        self.status = Status::Backoff;
        self.retry_at = Some(Instant::now() + wait);
    }

    /// End ffmpeg (if any) and forget about failures.
    fn reset(&mut self, status: Status) {
        self.kill();
        self.status = status;
        self.target = None;
        self.last_error = None;
        self.retry_at = None;
        self.backoff = BASE_BACKOFF;
    }

    pub fn kill(&mut self) {
        if let Some(mut relay) = self.relay.take() {
            let _ = relay.child.start_kill();
        }
    }
}

pub async fn supervisor(state: SharedState) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut live = state.live.subscribe();
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = live.changed() => {}
            _ = state.shutdown.cancelled() => break,
        }
        check_relays(&state).await;
    }
    for relay in state.fanout.lock().await.values_mut() {
        relay.kill();
    }
}

/// Bring every relay in line with the config and with what is live.
pub async fn check_relays(state: &SharedState) {
    // First the lock, then the config: whoever comes last sees the latest one.
    let mut relays = state.fanout.lock().await;
    let (destinations, pull_from, ffmpeg) = {
        let cfg = state.config.read().await;
        (
            cfg.destinations.clone(),
            cfg.mediamtx.local_ingest_url(),
            cfg.server.ffmpeg.clone(),
        )
    };
    let live = state.live();

    relays.retain(|id, relay| {
        let keep = destinations.iter().any(|d| d.id == *id);
        if !keep {
            relay.kill();
        }
        keep
    });

    for dest in &destinations {
        let st = relays.entry(dest.id.clone()).or_default();
        if !dest.enabled {
            if st.status != Status::Stopped {
                st.note(&dest.name, "switched off");
                st.reset(Status::Stopped);
            }
            continue;
        }

        // Did ffmpeg end by itself?
        if let Some(relay) = st.relay.as_mut() {
            let ended = match relay.child.try_wait() {
                Ok(None) => None,
                Ok(Some(status)) => Some(status.to_string()),
                Err(e) => Some(e.to_string()),
            };
            if let Some(status) = ended {
                if relay.started.elapsed() >= STABLE_AFTER {
                    st.backoff = BASE_BACKOFF;
                }
                let said = relay.said.lock().unwrap_or_else(|e| e.into_inner()).take();
                st.relay = None;
                // The stream itself ending also ends ffmpeg; not a failure.
                if live.error.is_none() && live.source.is_some() {
                    st.failed(&dest.name, said.unwrap_or(status));
                }
            }
        }

        // While MediaMTX cannot be asked, running relays stay as they are:
        // if the stream really is gone, ffmpeg notices by itself.
        let source = match (&live.error, &live.source) {
            (Some(_), _) if st.relay.is_some() => continue,
            (None, Some(source)) => source.as_str(),
            _ => {
                if st.relay.is_some() {
                    st.note(&dest.name, "the stream ended");
                }
                if st.status != Status::Waiting {
                    st.reset(Status::Waiting);
                }
                continue;
            }
        };

        // Edited: try at once, even if the last attempt has just failed.
        let target = (dest.target_url(), dest.accept_any_certificate);
        if st.target.as_ref().is_some_and(|t| *t != target) {
            st.note(&dest.name, "destination was edited, reconnecting");
            st.reset(Status::Waiting);
        }
        if let Some(relay) = &st.relay {
            if relay.source == source {
                let (started, silent) = {
                    let sent = relay.sent.lock().unwrap_or_else(|e| e.into_inner());
                    (sent.bytes > 0, sent.at.elapsed())
                };
                if silent > SILENCE_LIMIT {
                    st.kill();
                    st.failed(&dest.name, "the destination does not respond".into());
                } else if st.status == Status::Connecting
                    && started
                    && relay.started.elapsed() >= SETTLED_AFTER
                {
                    st.status = Status::Running;
                    st.last_error = None;
                }
                continue;
            }
            st.note(&dest.name, &format!("switching to `{source}`"));
            st.reset(Status::Waiting);
        }
        if st.retry_at.is_none_or(|t| Instant::now() >= t) {
            spawn(
                st,
                dest,
                &format!("{pull_from}/{source}"),
                source,
                &target,
                &ffmpeg,
            );
            st.target = Some(target);
        }
    }
}

fn spawn(
    st: &mut DestState,
    dest: &Destination,
    input: &str,
    source: &str,
    target: &Target,
    ffmpeg: &str,
) {
    let mut cmd = Command::new(crate::platform::program(ffmpeg));
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "warning"])
        .args(["-progress", "pipe:1"])
        .args([
            "-i",
            input,
            "-c",
            "copy",
            "-f",
            "flv",
            "-flvflags",
            "no_duration_filesize",
        ])
        .args(certificate_options(target))
        .arg(&target.0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    crate::platform::prepare_child(&mut cmd);

    match cmd.spawn() {
        Ok(mut child) => {
            let sent = Arc::new(Mutex::new(Sent {
                bytes: 0,
                at: Instant::now(),
            }));
            if let Some(stdout) = child.stdout.take() {
                let sent = sent.clone();
                tokio::spawn(async move {
                    crate::platform::each_line(stdout, |line| {
                        let Some(bytes) = bytes_sent(line) else {
                            return;
                        };
                        let mut sent = sent.lock().unwrap_or_else(|e| e.into_inner());
                        if bytes > sent.bytes {
                            *sent = Sent {
                                bytes,
                                at: Instant::now(),
                            };
                        }
                    })
                    .await;
                });
            }
            let said = Arc::new(Mutex::new(None));
            if let Some(stderr) = child.stderr.take() {
                let (logs, secrets, said) = (st.logs.clone(), secrets(dest), said.clone());
                tokio::spawn(async move {
                    // ffmpeg ends with "Input/output error" for nearly everything;
                    // what it said about the certificate before is the reason.
                    let mut untrusted = false;
                    crate::platform::each_line(stderr, |line| {
                        let line = redact(line, &secrets);
                        untrusted |= is_about_certificate(&line);
                        *said.lock().unwrap_or_else(|e| e.into_inner()) = Some(if untrusted {
                            UNTRUSTED.into()
                        } else {
                            line.clone()
                        });
                        logs.push(line);
                    })
                    .await;
                });
            }
            st.note(
                &dest.name,
                &format!("relaying `{source}` to {}", shown_url(&dest.url)),
            );
            st.relay = Some(Relay {
                child,
                source: source.into(),
                started: Instant::now(),
                sent,
                said,
            });
            // The last error stays visible until this attempt works.
            st.status = Status::Connecting;
            st.retry_at = None;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => st.failed(
            &dest.name,
            format!("`{ffmpeg}` was not found; install ffmpeg or set `ffmpeg` under [server]"),
        ),
        Err(e) => st.failed(&dest.name, format!("ffmpeg cannot be started: {e}")),
    }
}

const UNTRUSTED: &str = "nothing was sent: this server cannot prove who it is \
    (its certificate is not trusted). If it is your own server, edit this \
    destination and accept any certificate";

/// Older ffmpeg versions send to whoever answers, and only the certificate
/// tells the real server from somebody in between who wants the stream key.
/// Newer ones refuse self-signed certificates unless told otherwise.
fn certificate_options((url, accept_any): &Target) -> Vec<&'static str> {
    let encrypted = url
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("rtmps://"));
    match (encrypted, accept_any) {
        (false, _) => vec![],
        (true, true) => vec!["-tls_verify", "0"],
        (true, false) => {
            let mut options = vec!["-tls_verify", "1"];
            // Builds with OpenSSL do not look for this file by themselves.
            if let Some(file) = crate::platform::trusted_authorities() {
                options.extend(["-ca_file", file]);
            }
            options
        }
    }
}

/// Does this line of ffmpeg's say that the server's certificate is not good
/// enough? OpenSSL, GnuTLS and Windows (as a number) each have their own words.
fn is_about_certificate(line: &str) -> bool {
    [
        "certificate verify failed",
        "certificate failed verification",
        "certificate's owner does not match",
        "0x80090322",
        "0x80090325",
        "0x80090327",
        "0x80090328",
    ]
    .iter()
    .any(|words| line.contains(words))
}

/// From ffmpeg's `-progress` lines. More than 0 means that the destination has
/// accepted the connection.
fn bytes_sent(line: &str) -> Option<u64> {
    line.strip_prefix("total_size=")?.trim().parse().ok()
}

// ---------- keeping keys out of logs ----------

/// Split `rtmp://host/app/KEY?x=y` into the harmless part and the rest, which
/// is a key if there is one.
fn split_url(url: &str) -> (&str, &str) {
    let host_at = url.find("://").map_or(0, |i| i + 3);
    let end = url[host_at..]
        .match_indices(['/', '?'])
        .find(|(i, sep)| *sep == "?" || url[host_at..host_at + i].contains('/'))
        .map_or(url.len(), |(i, _)| host_at + i);
    url.split_at(end)
}

/// A destination URL that is safe to show: `rtmp://host/app/***`.
pub fn shown_url(url: &str) -> String {
    let (base, rest) = split_url(url.trim());
    // user:password@host
    let base = match (base.find("://"), base.rfind('@')) {
        (Some(scheme), Some(at)) if at > scheme => {
            format!("{}***{}", &base[..scheme + 3], &base[at..])
        }
        _ => base.to_string(),
    };
    match rest.trim_matches('/') {
        "" => base,
        _ => format!("{base}/***"),
    }
}

/// Everything in a destination that lets others stream in the user's name.
fn secrets(dest: &Destination) -> Vec<String> {
    let url = dest.url.trim();
    let (base, rest) = split_url(url);
    let userinfo = base
        .split_once("://")
        .and_then(|(_, host)| Some(host.rsplit_once('@')?.0));
    let mut all: Vec<String> = [
        dest.key.trim().trim_matches('/'),
        rest.trim_matches(['/', '?']),
    ]
    .into_iter()
    .chain(userinfo)
    // `key?bandwidthtest=true`: the key alone is a secret too.
    .flat_map(|s| [s, s.split('?').next().unwrap_or(s)])
    .filter(|s| s.len() >= 3)
    .map(String::from)
    .collect();
    all.sort_by_key(|s| std::cmp::Reverse(s.len()));
    all.dedup();
    all
}

fn redact(line: &str, secrets: &[String]) -> String {
    secrets.iter().fold(line.to_string(), |line, secret| {
        line.replace(secret.as_str(), "***")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dest(url: &str, key: &str) -> Destination {
        Destination {
            id: "d".into(),
            name: "D".into(),
            url: url.into(),
            key: key.into(),
            enabled: true,
            accept_any_certificate: false,
        }
    }

    #[test]
    fn encrypted_destinations_have_to_prove_who_they_are() {
        let options = |url: &str, any| certificate_options(&(url.to_string(), any));
        assert!(options("rtmp://live.twitch.tv/app", false).is_empty());
        assert!(options("rtmp://x", true).is_empty());
        for url in ["rtmps://a.rtmps.youtube.com:443/live2/KEY", "RTMPS://a/b"] {
            assert_eq!(options(url, false)[..2], ["-tls_verify", "1"], "{url}");
            assert_eq!(options(url, true), ["-tls_verify", "0"], "{url}");
        }
        for line in [
            "[tls @ 0x5614] error:0A000086:SSL routines::certificate verify failed",
            "[tls @ 0x562f] The certificate's owner does not match hostname a.example",
            "[tls @ 0x555a] Peer certificate failed verification",
            "[tls @ 0000] Creating security context failed (0x80090325)",
        ] {
            assert!(is_about_certificate(line), "{line}");
        }
        assert!(!is_about_certificate(
            "Error opening output files: Input/output error"
        ));
    }

    #[test]
    fn progress_lines_tell_how_much_went_out() {
        assert_eq!(bytes_sent("total_size=1048576"), Some(1_048_576));
        for line in ["total_size=N/A", "speed=1.0x", ""] {
            assert_eq!(bytes_sent(line), None, "{line}");
        }
    }

    #[test]
    fn urls_are_shown_without_their_key() {
        for (url, shown) in [
            (
                "rtmp://a.rtmp.youtube.com/live2",
                "rtmp://a.rtmp.youtube.com/live2",
            ),
            (
                "rtmp://a.rtmp.youtube.com/live2/",
                "rtmp://a.rtmp.youtube.com/live2",
            ),
            (
                "rtmp://a.rtmp.youtube.com/live2/abcd-efgh",
                "rtmp://a.rtmp.youtube.com/live2/***",
            ),
            (
                "rtmps://live.example:443/app?key=abc",
                "rtmps://live.example:443/app/***",
            ),
            ("rtmp://bob:pw@host/app", "rtmp://***@host/app"),
            ("rtmp://host", "rtmp://host"),
        ] {
            assert_eq!(shown_url(url), shown);
        }
    }

    #[test]
    fn keys_never_reach_a_log_line() {
        for d in [
            dest("rtmp://host/live2", "SECRET-1234?bandwidthtest=true"),
            dest("rtmp://host/live2/SECRET-1234", ""),
            dest("rtmp://host/live2?key=SECRET-1234", ""),
            dest("rtmp://me:SECRET-1234@host/live2", "other"),
        ] {
            let secrets = secrets(&d);
            for line in [
                format!(
                    "[out#0/flv @ 0x1] Error opening output {}: Connection refused",
                    d.target_url()
                ),
                "[rtmp @ 0x1] Server error: SECRET-1234 is not live"
                    .replace("SECRET-1234", secrets.last().unwrap()),
            ] {
                let shown = redact(&line, &secrets);
                assert!(!shown.contains("SECRET-1234"), "{shown}");
                assert!(
                    shown.contains("rror"),
                    "the message itself stays readable: {shown}"
                );
            }
        }
    }
}
