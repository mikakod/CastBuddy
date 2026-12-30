//! Built-in file player.
//!
//! Pipeline: mpv (encode mode) -> FLV pacer -> ffmpeg -> local MediaMTX
//! ingest path `player`. The fan-out supervisor and the WebRTC preview pick
//! that up like any other source - no special cases.
//!
//! mpv's encode mode (`--o=-`) internally redirects vo/ao to the encoders
//! (`vo=lavc`/`ao=lavc`, `force-window=no`), so a bare encode instance is
//! *silent and headless by construction* - never pass --vo/--ao flags to it
//! (they override the encoder sinks and break encoding).
//!
//! "Monitor locally" is a second, independent mpv instance playing the same
//! file with normal outputs (window + full-volume audio). Transport commands
//! are broadcast to both; a drift check on each status poll keeps the monitor
//! instance within 2s of the stream.
//!
//! mpv encodes as fast as the CPU allows (not realtime), so the pacer task
//! parses FLV tag timestamps and emits at native speed. It rebases its clock
//! after stalls (pause) and seeks, so pause/resume never fast-forwards.
//!
//! Nothing flows during a pause. MediaMTX ends a stream after 10 seconds of
//! silence, so resuming from a longer pause starts the pipeline again.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::config::{Config, PLAYER_PATH};
use crate::platform::{prepare_child, program};
use crate::state::SharedState;

const IPC_TIMEOUT: Duration = Duration::from_millis(1500);
/// Lag beyond which the pacer rebases its realtime clock (pause, seek, stall).
const REBASE_BEHIND_MS: i64 = -250;
const REBASE_AHEAD_MS: i64 = 5_000;
/// No paced output for this long while not paused => pusher is wedged.
const HUNG_PACE_MS: i64 = 15_000;
/// After a longer pause the connection counts as lost. MediaMTX closes it after
/// 10 seconds, and ffmpeg would only notice when it sends the next frame.
const SHORT_PAUSE_MS: i64 = 7_000;
/// Minimum gap between self-heal restarts.
const RESTART_COOLDOWN: Duration = Duration::from_secs(5);
/// How long we let ffmpeg flush after mpv finishes before declaring done.
const FLUSH_GRACE: Duration = Duration::from_secs(10);
/// mpv goes by what is in a file, not by its name: a playlist called movie.mp4
/// would put any other file on this machine, or a website, on the air.
const NO_REFERENCES: &str = "--access-references=no";

/// Where the two mpv instances listen for commands. Whoever can write there
/// controls mpv (which can run programs), so the names are unguessable and on
/// Unix the sockets live in a directory only this user can enter.
struct Ipc {
    encoder: String,
    monitor: String,
    dir: Option<PathBuf>,
}

impl Ipc {
    fn new() -> Self {
        let id = crate::keys::secret(8);
        if cfg!(windows) {
            return Self {
                encoder: format!(r"\\.\pipe\castbuddy-{id}-enc"),
                monitor: format!(r"\\.\pipe\castbuddy-{id}-mon"),
                dir: None,
            };
        }
        let dir = std::env::temp_dir().join(format!("castbuddy-{id}"));
        let socket = |name: &str| dir.join(name).to_string_lossy().into_owned();
        Self {
            encoder: socket("enc.sock"),
            monitor: socket("mon.sock"),
            dir: Some(dir),
        }
    }

    /// Get `endpoint` ready for a new mpv to listen on.
    fn prepare(&self, endpoint: &str) -> Result<(), String> {
        if let Some(dir) = &self.dir {
            crate::files::create_private_dir(dir)
                .map_err(|e| format!("creating {}: {e}", dir.display()))?;
            let _ = std::fs::remove_file(endpoint);
        }
        Ok(())
    }
}

impl Drop for Ipc {
    fn drop(&mut self) {
        if let Some(dir) = &self.dir {
            for socket in [&self.encoder, &self.monitor] {
                let _ = std::fs::remove_file(socket);
            }
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Where to publish and which programs to use.
pub struct Tools {
    rtmp_base: String,
    ffmpeg: String,
    mpv: String,
}

impl Tools {
    pub fn new(cfg: &Config) -> Self {
        Self {
            rtmp_base: cfg.mediamtx.local_ingest_url(),
            ffmpeg: cfg.server.ffmpeg.clone(),
            mpv: cfg.server.mpv.clone(),
        }
    }
}

/// How the pacer of the current pipeline is doing.
struct Flow {
    /// Last time it moved data.
    moved_ms: AtomicI64,
    /// ffmpeg took no more data. That ends mpv as well, and must not be
    /// mistaken for a problem with the file.
    broke_off: AtomicBool,
}

impl Default for Flow {
    fn default() -> Self {
        Self {
            moved_ms: AtomicI64::new(now_ms()),
            broke_off: AtomicBool::new(false),
        }
    }
}

impl Flow {
    fn silent_ms(&self) -> i64 {
        now_ms() - self.moved_ms.load(Ordering::SeqCst)
    }

    fn broke_off(&self) -> bool {
        self.broke_off.load(Ordering::SeqCst)
    }
}

/// The last thing a helper process complained about.
type LastLine = Arc<StdMutex<Option<String>>>;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PlayerStatus {
    pub active: bool,
    pub source: Option<String>,
    pub title: Option<String>,
    pub paused: bool,
    pub time_pos: f64,
    pub duration: Option<f64>,
    /// Local playback audible/visible on this machine.
    pub monitor: bool,
    pub error: Option<String>,
}

#[derive(Default)]
struct Inner {
    encoder: Option<Child>,
    monitor: Option<Child>,
    ffmpeg: Option<Child>,
    flow: Arc<Flow>,
    encoder_dead_since: Option<Instant>,
    last_restart: Option<Instant>,
    /// Why mpv / ffmpeg gave up, in their own words.
    encoder_says: LastLine,
    ffmpeg_says: LastLine,
    status: PlayerStatus,
}

pub struct Player {
    inner: Mutex<Inner>,
    ipc: Ipc,
}

impl Player {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            ipc: Ipc::new(),
        }
    }

    /// Start (or restart) playing a local file.
    pub async fn play(
        &self,
        file: &str,
        monitor: bool,
        tools: &Tools,
    ) -> Result<PlayerStatus, String> {
        if !Path::new(file).is_file() {
            return Err(format!("file not found: {file}"));
        }
        let mut inner = self.inner.lock().await;
        kill_children(&mut inner);
        inner.status = PlayerStatus {
            source: Some(file.to_string()),
            title: Some(title_of(file)),
            monitor,
            ..Default::default()
        };
        if let Err(e) = spawn_pipeline(&mut inner, &self.ipc, file, 0.0, tools).await {
            kill_children(&mut inner);
            inner.status.active = false;
            inner.status.error = Some(e.clone());
            return Err(e);
        }
        inner.status.active = true;
        if monitor {
            if let Err(e) = spawn_monitor(&mut inner, &self.ipc, file, 0.0, false, &tools.mpv).await
            {
                tracing::warn!("player: local monitor failed to start: {e}");
                inner.status.monitor = false;
                inner.status.error = Some(format!("monitor unavailable: {e}"));
            }
        }
        tracing::info!("player: playing {file:?} (monitor={monitor})");
        Ok(inner.status.clone())
    }

    pub async fn status(&self) -> PlayerStatus {
        let mut inner = self.inner.lock().await;
        if inner.status.active && !child_exited(&mut inner.encoder) {
            if let Ok(props) = ipc_query(&self.ipc.encoder).await {
                if let Some(v) = props.time_pos {
                    inner.status.time_pos = v;
                }
                if props.duration.is_some() {
                    inner.status.duration = props.duration;
                }
                if props.title.is_some() {
                    inner.status.title = props.title;
                }
                if let Some(p) = props.paused {
                    inner.status.paused = p;
                }
            }
            // Monitor instance: reap if the user closed its window.
            if child_exited(&mut inner.monitor) {
                if let Some(mut c) = inner.monitor.take() {
                    let _ = c.start_kill();
                }
                inner.status.monitor = false;
            }
            // Drift check: keep the local monitor within 2s of the stream.
            if inner.status.monitor && !inner.status.paused {
                if let Some(mon) = ipc_data(&self.ipc.monitor, "time-pos").await {
                    if let (Some(mon_pos), stream_pos) = (mon.as_f64(), inner.status.time_pos) {
                        if (mon_pos - stream_pos).abs() > 2.0 {
                            let _ = ipc_command(
                                &self.ipc.monitor,
                                &[
                                    serde_json::json!("seek"),
                                    serde_json::json!(stream_pos),
                                    serde_json::json!("absolute"),
                                ],
                            )
                            .await;
                            tracing::debug!(
                                "player: monitor drift {mon_pos:.1} -> {stream_pos:.1}"
                            );
                        }
                    }
                }
            }
        }
        inner.status.clone()
    }

    pub async fn set_paused(&self, paused: bool, tools: &Tools) -> Result<PlayerStatus, String> {
        let mut inner = self.inner.lock().await;
        require_active(&inner)?;
        let lost = inner.flow.silent_ms() > SHORT_PAUSE_MS
            || child_exited(&mut inner.encoder)
            || child_exited(&mut inner.ffmpeg);
        if !paused && inner.status.paused && lost {
            self.restart(&mut inner, tools).await?;
        } else {
            ipc_command(
                &self.ipc.encoder,
                &[
                    serde_json::json!("set_property"),
                    serde_json::json!("pause"),
                    serde_json::json!(paused),
                ],
            )
            .await?;
        }
        if inner.monitor.is_some() {
            let _ = ipc_command(
                &self.ipc.monitor,
                &[
                    serde_json::json!("set_property"),
                    serde_json::json!("pause"),
                    serde_json::json!(paused),
                ],
            )
            .await;
        }
        inner.status.paused = paused;
        Ok(inner.status.clone())
    }

    pub async fn seek(&self, position: f64) -> Result<PlayerStatus, String> {
        let mut inner = self.inner.lock().await;
        require_active(&inner)?;
        // If the stream broke off during a pause, resuming starts it from here.
        if !(inner.status.paused && child_exited(&mut inner.encoder)) {
            ipc_command(
                &self.ipc.encoder,
                &[
                    serde_json::json!("seek"),
                    serde_json::json!(position),
                    serde_json::json!("absolute"),
                ],
            )
            .await?;
        }
        if inner.monitor.is_some() {
            let _ = ipc_command(
                &self.ipc.monitor,
                &[
                    serde_json::json!("seek"),
                    serde_json::json!(position),
                    serde_json::json!("absolute"),
                ],
            )
            .await;
        }
        inner.status.time_pos = position;
        Ok(inner.status.clone())
    }

    pub async fn stop(&self) -> Result<PlayerStatus, String> {
        let mut inner = self.inner.lock().await;
        kill_children(&mut inner);
        inner.status = PlayerStatus::default();
        tracing::info!("player: stopped");
        Ok(inner.status.clone())
    }

    /// Toggle local monitoring while playing. The stream pipeline is
    /// untouched - the monitor instance is independent, so this is seamless.
    pub async fn set_monitor(&self, monitor: bool, tools: &Tools) -> Result<PlayerStatus, String> {
        let mut inner = self.inner.lock().await;
        if inner.status.monitor == monitor {
            return Ok(inner.status.clone());
        }
        let playing = inner.status.active && !child_exited(&mut inner.encoder);
        if !playing {
            inner.status.monitor = monitor;
            return Ok(inner.status.clone());
        }
        if monitor {
            let file = inner
                .status
                .source
                .clone()
                .ok_or_else(|| "no source".to_string())?;
            let pos = ipc_data(&self.ipc.encoder, "time-pos")
                .await
                .and_then(|v| v.as_f64())
                .unwrap_or(inner.status.time_pos);
            let paused = ipc_data(&self.ipc.encoder, "pause")
                .await
                .and_then(|v| v.as_bool())
                .unwrap_or(inner.status.paused);
            spawn_monitor(&mut inner, &self.ipc, &file, pos, paused, &tools.mpv).await?;
            inner.status.monitor = true;
            tracing::info!("player: monitor on at {pos:.1}s (paused={paused})");
        } else {
            if let Some(mut c) = inner.monitor.take() {
                let _ = c.start_kill();
            }
            inner.status.monitor = false;
            tracing::info!("player: monitor off");
        }
        Ok(inner.status.clone())
    }

    /// Start the stream again where it is now.
    async fn restart(&self, inner: &mut Inner, tools: &Tools) -> Result<(), String> {
        let file = inner.status.source.clone().ok_or("nothing is playing")?;
        if let Some(pos) = self.position().await {
            inner.status.time_pos = pos;
        }
        let pos = inner.status.time_pos;
        kill_main(inner);
        spawn_pipeline(inner, &self.ipc, &file, pos, tools).await?;
        inner.status.paused = false;
        tracing::info!("player: starting again at {pos:.1}s");
        Ok(())
    }

    async fn position(&self) -> Option<f64> {
        ipc_data(&self.ipc.encoder, "time-pos").await?.as_f64()
    }

    /// Watchdog tick: reap a finished playback, self-heal a broken pusher.
    pub async fn supervise(&self, tools: &Tools) {
        let mut inner = self.inner.lock().await;
        if !inner.status.active {
            return;
        }

        // mpv exited: normal end-of-file (let ffmpeg flush) or a crash.
        let broke_off = inner.flow.broke_off();
        if !broke_off && child_exited(&mut inner.encoder) {
            let flushed = child_exited(&mut inner.ffmpeg);
            let timed_out = inner
                .encoder_dead_since
                .is_some_and(|t| t.elapsed() > FLUSH_GRACE);
            if flushed || timed_out {
                let status = inner
                    .encoder
                    .as_mut()
                    .and_then(|c| c.try_wait().ok().flatten());
                let title = inner.status.title.clone().unwrap_or_default();
                let said = take(&inner.encoder_says)
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default();
                kill_children(&mut inner);
                inner.status = PlayerStatus::default();
                // mpv writes no messages in encode mode; its exit code tells.
                let failed = match status {
                    Some(s) if s.success() => None,
                    Some(s) if s.code() == Some(2) => {
                        Some("the file is damaged or not a supported format".into())
                    }
                    Some(s) => Some(format!("mpv stopped with {s}")),
                    None => None,
                };
                if let Some(why) = failed {
                    tracing::warn!("player: {title:?} failed: {why}{said}");
                    inner.status.error = Some(format!("{title}: {why}{said}"));
                } else {
                    tracing::info!("player: playback finished");
                }
            } else {
                inner.encoder_dead_since.get_or_insert(Instant::now());
            }
            return;
        }

        // Is the pusher healthy?
        let silent_ms = inner.flow.silent_ms();
        let ff_gone = broke_off || child_exited(&mut inner.ffmpeg);
        if !ff_gone && silent_ms < HUNG_PACE_MS {
            inner.encoder_dead_since = None;
            // Kept up to date here, because nobody may have the dashboard open.
            if let Some(pos) = self.position().await {
                inner.status.time_pos = pos;
            }
            // Back to normal after a restart that held for a while.
            if inner
                .last_restart
                .is_some_and(|t| t.elapsed() > RESTART_COOLDOWN)
            {
                inner.last_restart = None;
                inner.status.error = None;
            }
            return;
        }

        // Silence is normal while paused, and so is that MediaMTX hangs up.
        if inner.status.paused {
            return;
        }
        if inner
            .last_restart
            .is_some_and(|t| t.elapsed() < RESTART_COOLDOWN)
        {
            return;
        }
        tracing::warn!(
            "player: the stream broke off (ffmpeg_gone={ff_gone}, silent for {}s)",
            silent_ms / 1000
        );
        let reason = take(&inner.ffmpeg_says);
        match self.restart(&mut inner, tools).await {
            Ok(()) => {
                inner.status.error = Some(format!(
                    "the stream broke off, reconnecting{}",
                    reason.map(|r| format!(" ({r})")).unwrap_or_default()
                ));
                inner.last_restart = Some(Instant::now());
            }
            Err(e) => {
                tracing::warn!("player: restart failed: {e}");
                kill_children(&mut inner);
                inner.status = PlayerStatus {
                    error: Some(format!("pipeline restart failed: {e}")),
                    ..Default::default()
                };
            }
        }
    }
}

/// Background watchdog; started from main next to the fan-out supervisor.
pub async fn watchdog(state: SharedState) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = state.shutdown.cancelled() => break,
        }
        let tools = Tools::new(&*state.config.read().await);
        state.player.supervise(&tools).await;
    }
    kill_children(&mut *state.player.inner.lock().await);
}

/// Take the last complaint, if any.
fn take(says: &LastLine) -> Option<String> {
    says.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn require_active(inner: &Inner) -> Result<(), String> {
    if inner.status.active {
        Ok(())
    } else {
        Err("nothing is playing".into())
    }
}

fn title_of(file: &str) -> String {
    Path::new(file)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| file.to_string())
}

/// Kill the stream pipeline (encoder + pusher), keep the local monitor.
fn kill_main(inner: &mut Inner) {
    if let Some(mut c) = inner.encoder.take() {
        let _ = c.start_kill();
    }
    if let Some(mut c) = inner.ffmpeg.take() {
        let _ = c.start_kill();
    }
    inner.encoder_dead_since = None;
}

fn kill_children(inner: &mut Inner) {
    kill_main(inner);
    if let Some(mut c) = inner.monitor.take() {
        let _ = c.start_kill();
    }
    inner.last_restart = None;
    inner.encoder_dead_since = None;
}

/// True if the child process has exited (non-blocking); no child = dead.
fn child_exited(child: &mut Option<Child>) -> bool {
    match child {
        Some(c) => matches!(c.try_wait(), Ok(Some(_))),
        None => true,
    }
}

/// Spawn the stream pipeline: encoder mpv -> pacer -> ffmpeg -> MediaMTX.
async fn spawn_pipeline(
    inner: &mut Inner,
    ipc: &Ipc,
    file: &str,
    start: f64,
    tools: &Tools,
) -> Result<(), String> {
    let target = format!("{}/{PLAYER_PATH}", tools.rtmp_base.trim_end_matches('/'));
    (inner.flow, inner.encoder_says, inner.ffmpeg_says) = Default::default();

    // --- ffmpeg: remux the paced FLV into the local RTMP ingest ---
    // No -re: the pacer owns realtime pacing.
    let mut ff = Command::new(program(&tools.ffmpeg));
    ff.args([
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "warning",
        "-i",
        "pipe:0",
        "-c",
        "copy",
        "-f",
        "flv",
        "-flvflags",
        "no_duration_filesize",
        &target,
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    prepare_child(&mut ff);
    let mut ffmpeg = ff
        .spawn()
        .map_err(|e| cannot_run("ffmpeg", &tools.ffmpeg, &e))?;
    let ff_stdin = ffmpeg
        .stdin
        .take()
        .ok_or_else(|| "ffmpeg stdin missing".to_string())?;
    if let Some(stderr) = ffmpeg.stderr.take() {
        tokio::spawn(tag_log("ffmpeg", stderr, inner.ffmpeg_says.clone()));
    }

    // --- encoder mpv: silent + headless by construction (encode mode). ---
    ipc.prepare(&ipc.encoder)?;
    let mut mp = Command::new(program(&tools.mpv));
    // NOTE: this mpv build only accepts the --option=value form for
    // input-ipc-server; the space form writes "Error parsing commandline
    // option" to stdout (= our FLV pipe) and exits 1.
    //
    // tune=zerolatency: no B-frames, no lookahead, no sync-delay - keeps the
    // stream WebRTC-playable (MediaMTX refuses H264 with B-frames) and cuts
    // encode latency. g=60: 2s keyframe interval at 30fps so HLS segments
    // and preview joins stay fast. scenecut=0 via x264-params: scene-cut
    // IDRs land at random offsets and make HLS segments vary in length
    // (gohlslib then raises the target duration mid-session - its own
    // warning says strict iOS/AVPro-class clients error on that), so the
    // GOP stays mechanically periodic. scenecut is an x264 param, not a
    // libavcodec option - bare `scenecut=0` in ovcopts is silently ignored.
    mp.args([
        "--no-config",
        "--no-terminal",
        "--msg-level=all=warn",
        NO_REFERENCES,
        &format!("--input-ipc-server={}", ipc.encoder),
        "--o=-",
        "--of=flv",
        "--ovc=libx264",
        "--ovcopts=preset=veryfast,tune=zerolatency,g=60,x264-params=scenecut=0",
        "--oac=aac",
        "--vf-append=format=yuv420p",
    ]);
    if start > 0.2 {
        mp.arg(format!("--start={start}"));
    }
    mp.arg("--").arg(file);
    mp.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    prepare_child(&mut mp);
    let mut encoder = match mp.spawn() {
        Ok(c) => c,
        Err(e) => {
            let mut ffmpeg = ffmpeg;
            let _ = ffmpeg.start_kill();
            return Err(cannot_run("mpv", &tools.mpv, &e));
        }
    };
    let mpv_stdout = match encoder.stdout.take() {
        Some(s) => s,
        None => {
            let mut encoder = encoder;
            let _ = encoder.start_kill();
            let mut ffmpeg = ffmpeg;
            let _ = ffmpeg.start_kill();
            return Err("mpv stdout missing".into());
        }
    };
    if let Some(stderr) = encoder.stderr.take() {
        tokio::spawn(tag_log("encoder", stderr, inner.encoder_says.clone()));
    }

    tokio::spawn(pacer(mpv_stdout, ff_stdin, inner.flow.clone()));

    inner.encoder = Some(encoder);
    inner.ffmpeg = Some(ffmpeg);
    inner.encoder_dead_since = None;
    Ok(())
}

/// Spawn the local monitor instance (normal playback: window + audio),
/// positioned to match the stream.
async fn spawn_monitor(
    inner: &mut Inner,
    ipc: &Ipc,
    file: &str,
    pos: f64,
    paused: bool,
    mpv_bin: &str,
) -> Result<(), String> {
    ipc.prepare(&ipc.monitor)?;
    let mut cmd = Command::new(program(mpv_bin));
    cmd.args([
        "--no-config",
        "--no-terminal",
        "--msg-level=all=warn",
        NO_REFERENCES,
        &format!("--input-ipc-server={}", ipc.monitor),
    ]);
    if pos > 0.2 {
        cmd.arg(format!("--start={pos}"));
    }
    if paused {
        cmd.arg("--pause");
    }
    cmd.arg("--").arg(file);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    prepare_child(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| cannot_run("mpv", mpv_bin, &e))?;
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(tag_log("monitor", stderr, LastLine::default()));
    }
    inner.monitor = Some(child);
    Ok(())
}

async fn tag_log(tag: &'static str, stream: impl tokio::io::AsyncRead + Unpin, last: LastLine) {
    crate::platform::each_line(stream, |line| {
        tracing::warn!(target: "player", "{tag}: {line}");
        if !line.trim().is_empty() {
            *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(line.trim().to_string());
        }
    })
    .await;
}

fn cannot_run(what: &str, binary: &str, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => {
            format!("`{binary}` was not found; install {what} or set `{what}` under [server]")
        }
        _ => format!("{what} cannot be started: {e}"),
    }
}

// ---------- FLV realtime pacer ----------
//
// mpv encodes as fast as the CPU allows. We walk FLV tags, derive each tag's
// timestamp, and emit at native speed. The clock rebases when a timestamp is
// far behind (pause/stall/seek-back) or far ahead (seek-forward), so content
// always flows at 1x and never fast-forwards after a pause.
//
// Output is GATED until the first audio/video tag exists: publishing the bare
// FLV header during mpv's startup warmup makes MediaMTX declare the path
// "ready" while no media flows, so players connecting in that window create
// gap-filled HLS sessions (EXT-X-GAP, 1s->2s segment flips, orphaned segment
// 404s) that leave VLC and other strict clients silent or broken.

fn pace(epoch: &mut Option<i64>, ts: i64) -> Duration {
    let now = now_ms();
    match *epoch {
        None => {
            *epoch = Some(now - ts);
            Duration::ZERO
        }
        Some(ep) => {
            let delay = (ep + ts) - now;
            if !(REBASE_BEHIND_MS..=REBASE_AHEAD_MS).contains(&delay) {
                *epoch = Some(now - ts);
                Duration::ZERO
            } else if delay > 0 {
                Duration::from_millis(delay as u64)
            } else {
                Duration::ZERO
            }
        }
    }
}

async fn pacer(mut stdout: ChildStdout, mut stdin: ChildStdin, flow: Arc<Flow>) {
    let mut buf: Vec<u8> = Vec::with_capacity(128 * 1024);
    let mut tmp = vec![0u8; 64 * 1024];
    // FLV header: stage 0 = read the fixed 9 bytes (holds dataOffset),
    // stage 1 = read the full header, stage 2 = tags.
    let mut header_stage: u8 = 0;
    let mut header_size: usize = 9;
    let mut epoch: Option<i64> = None;
    let mut total: usize = 0;
    // Bytes held behind the media gate (FLV header + pre-roll tags).
    let mut pending: Vec<u8> = Vec::new();
    let mut released = false;

    'read: loop {
        let n = match stdout.read(&mut tmp).await {
            Ok(0) | Err(_) => break 'read,
            Ok(n) => n,
        };
        total += n;
        buf.extend_from_slice(&tmp[..n]);

        'drain: loop {
            if header_stage < 2 {
                if header_stage == 0 {
                    if buf.len() < 9 {
                        break 'drain;
                    }
                    if buf.len() >= 3 && &buf[..3] != b"FLV" {
                        let text = String::from_utf8_lossy(&buf[..buf.len().min(200)]);
                        tracing::warn!("pacer: stdout is not FLV, first bytes: {text:?}");
                    }
                    let off = u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]) as usize;
                    if (9..=4096).contains(&off) {
                        header_size = off;
                    }
                    header_stage = 1;
                    continue 'drain;
                }
                if buf.len() < header_size {
                    break 'drain;
                }
                // Queue the FLV header behind the media gate - without it the
                // downstream probe rejects the stream, and sending it alone
                // would make MediaMTX announce an empty path (see pacer note).
                pending.extend_from_slice(&buf[..header_size]);
                buf.drain(..header_size);
                header_stage = 2;
                continue 'drain;
            }
            // PreviousTagSize (4) + tag header (11).
            if buf.len() < 15 {
                break 'drain;
            }
            let tag = 4usize;
            let data_size = ((buf[tag + 1] as usize) << 16)
                | ((buf[tag + 2] as usize) << 8)
                | (buf[tag + 3] as usize);
            // FLV timestamp = UI24 big-endian, extended byte on top.
            let ts = ((buf[tag + 4] as i64) << 16)
                | ((buf[tag + 5] as i64) << 8)
                | (buf[tag + 6] as i64)
                | ((buf[tag + 7] as i64) << 24);
            let total = 15 + data_size;
            if buf.len() < total {
                break 'drain;
            }

            if !released {
                let tag_type = buf[tag];
                if tag_type != 8 && tag_type != 9 {
                    // Pre-roll (metadata etc.): queue it behind the gate so
                    // the stream still opens with a proper header.
                    pending.extend_from_slice(&buf[..total]);
                    buf.drain(..total);
                    continue 'drain;
                }
                // First audio/video tag: open the gate and flush the head.
                // ffmpeg only connects to MediaMTX after this point, so eager
                // players can no longer latch onto a half-empty timeline.
                let queued = pending.len();
                if stdin.write_all(&pending).await.is_err() {
                    flow.broke_off.store(true, Ordering::SeqCst);
                    break 'read;
                }
                pending.clear();
                released = true;
                tracing::info!(
                    target: "player",
                    "pacer: media started, released {queued} gated bytes"
                );
            }
            let wait = pace(&mut epoch, ts);
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            if stdin.write_all(&buf[..total]).await.is_err() {
                flow.broke_off.store(true, Ordering::SeqCst);
                break 'read;
            }
            flow.moved_ms.store(now_ms(), Ordering::SeqCst);
            buf.drain(..total);
        }
    }
    let _ = stdin.shutdown().await;
    tracing::info!(target: "player", "pacer exiting ({total} bytes relayed)");
}

// ---------- mpv JSON IPC ----------

struct Query {
    time_pos: Option<f64>,
    duration: Option<f64>,
    title: Option<String>,
    paused: Option<bool>,
}

async fn ipc_query(pipe: &str) -> Result<Query, String> {
    let time_pos = ipc_data(pipe, "time-pos").await.and_then(|v| v.as_f64());
    let duration = ipc_data(pipe, "duration").await.and_then(|v| v.as_f64());
    let title = ipc_data(pipe, "media-title")
        .await
        .and_then(|v| v.as_str().map(String::from));
    let paused = ipc_data(pipe, "pause").await.and_then(|v| v.as_bool());
    Ok(Query {
        time_pos,
        duration,
        title,
        paused,
    })
}

async fn ipc_data(pipe: &str, prop: &str) -> Option<serde_json::Value> {
    let resp = ipc_command(
        pipe,
        &[serde_json::json!("get_property"), serde_json::json!(prop)],
    )
    .await
    .ok()?;
    resp.get("data").cloned()
}

async fn ipc_command(pipe: &str, args: &[serde_json::Value]) -> Result<serde_json::Value, String> {
    let cmd = serde_json::json!({ "command": args });
    match tokio::time::timeout(IPC_TIMEOUT, ipc_roundtrip(pipe, cmd)).await {
        Ok(r) => r,
        Err(_) => Err("mpv IPC timed out".into()),
    }
}

/// mpv creates its IPC endpoint asynchronously right after spawn; retry
/// briefly, but fail fast once it is clear there is no server at all.
#[cfg(windows)]
async fn ipc_connect(
    pipe: &str,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, String> {
    use tokio::net::windows::named_pipe::ClientOptions;
    let mut last = None;
    for _ in 0..10 {
        match ClientOptions::new().open(pipe) {
            Ok(c) => return Ok(c),
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
    Err(format!(
        "mpv IPC pipe not available: {}",
        last.map(|e| e.to_string()).unwrap_or_default()
    ))
}

#[cfg(unix)]
async fn ipc_connect(pipe: &str) -> Result<tokio::net::UnixStream, String> {
    let mut last = None;
    for _ in 0..10 {
        match tokio::net::UnixStream::connect(pipe).await {
            Ok(s) => return Ok(s),
            Err(e) => {
                last = Some(e);
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
    Err(format!(
        "mpv IPC socket not available: {}",
        last.map(|e| e.to_string()).unwrap_or_default()
    ))
}

async fn ipc_roundtrip(pipe: &str, cmd: serde_json::Value) -> Result<serde_json::Value, String> {
    let mut stream = ipc_connect(pipe).await?;
    write_read(&mut stream, cmd).await
}

async fn write_read<S>(stream: &mut S, cmd: serde_json::Value) -> Result<serde_json::Value, String>
where
    S: AsyncReadExt + AsyncWriteExt + Unpin,
{
    let mut line = cmd.to_string();
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("IPC write: {e}"))?;
    let mut reader = BufReader::new(stream);
    // Skip unsolicited events, stop at the first real response.
    for _ in 0..16 {
        let mut resp = String::new();
        let n = reader
            .read_line(&mut resp)
            .await
            .map_err(|e| format!("IPC read: {e}"))?;
        if n == 0 {
            return Err("IPC closed".into());
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(resp.trim()) else {
            continue;
        };
        if val.get("event").is_some() {
            continue;
        }
        let err = val.get("error").and_then(|e| e.as_str()).unwrap_or("");
        if err.is_empty() || err == "success" {
            return Ok(val);
        }
        return Err(format!("mpv: {err}"));
    }
    Err("IPC: too many events, no response".into())
}
