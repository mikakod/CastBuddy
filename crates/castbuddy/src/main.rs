#![deny(unsafe_code)]

mod access;
mod api;
mod config;
mod config_text;
mod dashboard;
mod fanout;
mod files;
mod hls;
mod keys;
mod local_tls;
mod managed;
mod mediamtx;
mod mtx_config;
mod platform;
mod player;
mod server;
mod share;
mod state;

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::config::{join_host_port, Config, MediaMtxMode};
use crate::server::Limits;

const HELP: &str = "\
Private stream server with share links, relays and a built-in player.

Usage: castbuddy [CONFIG]

  CONFIG         config file, created on first run (default: castbuddy.toml)
  -h, --help     show this help
  -V, --version  show the version

Docs: https://github.com/mikakod/CastBuddy";

fn main() -> std::process::ExitCode {
    let Err(e) = start() else {
        return std::process::ExitCode::SUCCESS;
    };
    eprintln!("Error: {e:?}");
    if platform::owns_console_window() {
        eprintln!("\nPress Enter to close this window.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    std::process::ExitCode::FAILURE
}

fn start() -> anyhow::Result<()> {
    let config_path = match std::env::args().nth(1).as_deref() {
        Some("-h" | "--help") => {
            println!("CastBuddy {}\n{HELP}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("-V" | "--version") => {
            println!("castbuddy {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some(flag) if flag.starts_with('-') => anyhow::bail!("unknown option {flag}, try --help"),
        Some(path) => PathBuf::from(path),
        None => PathBuf::from("castbuddy.toml"),
    };
    let runtime = tokio::runtime::Runtime::new()?;
    let result = runtime.block_on(run(config_path));
    // Do not wait for file reads that are still under way.
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

async fn run(config_path: PathBuf) -> anyhow::Result<()> {
    let (cfg, text) = Config::load_or_create(&config_path)?;

    // The guard must outlive the subscriber or the file writer dies silently.
    let _log_guard = init_logging(cfg.server.enable_logging);
    tracing::info!(
        "CastBuddy {} using {}",
        env!("CARGO_PKG_VERSION"),
        config_path.display()
    );
    if files::make_private(&config_path) {
        tracing::info!(
            "{} holds your keys; other users can no longer read it",
            config_path.display()
        );
    }
    platform::tie_children_to_this_process();

    // Claim the ports before anything else: a second CastBuddy started by
    // accident must not get as far as touching the first one's MediaMTX.
    let dashboard = listen(&cfg.server.bind, cfg.server.port)
        .await
        .inspect_err(|e| tracing::error!("{e:#}"))?;
    let (shares, share_error) = match listen(&cfg.server.public_bind, cfg.server.public_port).await
    {
        Ok(listener) => (Some(listener), None),
        Err(e) => (None, Some(format!("Share links do not work: {e:#}"))),
    };

    let state = state::AppState::new(cfg.clone(), config_path, text, share_error);
    for warning in state.warnings() {
        tracing::warn!("{warning}");
    }
    tokio::spawn(stop_on_signal(state.shutdown.clone()));

    if cfg.mediamtx.mode == MediaMtxMode::Managed {
        // On failure the supervisor keeps trying and the dashboard says why.
        let _ = state.restart_mediamtx().await;
    }
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(managed::supervisor(state.clone()));
    tasks.spawn(mediamtx::poller(state.clone()));
    tasks.spawn(fanout::supervisor(state.clone()));
    tasks.spawn(player::watchdog(state.clone()));
    tasks.spawn(delete_old_logs(
        cfg.server.log_retention_days,
        state.shutdown.clone(),
    ));

    // A proxied stream needs a second connection, to MediaMTX.
    let total = (platform::raise_open_file_limit().saturating_sub(200) / 3).clamp(64, 2048);
    if let Some(listener) = shares {
        tracing::info!("share links on http://{}", listener.local_addr()?);
        let limits = Limits {
            total,
            per_visitor: total / 4,
        };
        tasks.spawn(server::serve(
            listener,
            share::router(state.clone()),
            limits,
            state.clone(),
        ));
    }
    tracing::info!("dashboard on http://{}", dashboard.local_addr()?);
    let app = api::router(state.clone(), &cfg.server.web_dist);
    tasks.spawn(server::serve(
        dashboard,
        app,
        Limits {
            total: 256,
            per_visitor: 256,
        },
        state.clone(),
    ));

    state.shutdown.cancelled().await;
    let _ = tokio::time::timeout(Duration::from_secs(4), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    state.stop_mediamtx().await;
    tracing::info!("bye");
    Ok(())
}

async fn listen(host: &str, port: u16) -> anyhow::Result<TcpListener> {
    let addr = join_host_port(host, port);
    TcpListener::bind(&addr).await.map_err(|e| {
        anyhow::anyhow!("cannot listen on {addr}: {e}. Is CastBuddy, or something else on that port, already running?")
    })
}

const LOG_DIR: &str = "logs";
const LOG_NAME: &str = "castbuddy.log";

/// Stdout plus a file per day under `logs/`, so troubleshooting survives a
/// closed terminal.
///
/// Without `access_log`, the `access` target and MediaMTX's own output are
/// off - the only two places a visitor's IP can end up in a record. Lifecycle
/// logs keep flowing, and enforcement (rate limits, key checks) never
/// depended on logging.
fn init_logging(access_log: bool) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    use tracing_subscriber::fmt::writer::{BoxMakeWriter, MakeWriterExt};

    let _ = files::create_private_dir(Path::new(LOG_DIR));
    let files = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix(LOG_NAME)
        .build(LOG_DIR);
    let (writer, guard, failed) = match files {
        Ok(files) => {
            let (file, guard) = tracing_appender::non_blocking(files);
            (
                BoxMakeWriter::new(std::io::stdout.and(file)),
                Some(guard),
                None,
            )
        }
        Err(e) => (BoxMakeWriter::new(std::io::stdout), None, Some(e)),
    };
    tracing_subscriber::fmt()
        // Plain text: greppable with Select-String / grep.
        .with_ansi(false)
        .with_env_filter(log_filter(
            std::env::var("RUST_LOG").ok().as_deref(),
            access_log,
        ))
        .with_writer(writer)
        .init();
    if let Some(e) = failed {
        tracing::warn!("logging to the console only, cannot write to logs/: {e}");
    }
    guard
}

/// The log holds visitor addresses, which must not pile up forever. Goes by
/// age and not by the number of files: with one start a month, thirty of them
/// would cover years. `keep_days` 0 = never delete anything.
async fn delete_old_logs(keep_days: usize, shutdown: CancellationToken) {
    if keep_days == 0 {
        return;
    }
    let max_age = Duration::from_secs(keep_days as u64 * 24 * 60 * 60);
    let mut tick = tokio::time::interval(Duration::from_secs(60 * 60));
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = shutdown.cancelled() => return,
        }
        for file in old_logs(Path::new(LOG_DIR), max_age) {
            match std::fs::remove_file(&file) {
                Ok(()) => tracing::info!("deleted {}: older than {keep_days} days", file.display()),
                Err(e) => tracing::warn!("cannot delete {}: {e}", file.display()),
            }
        }
    }
}

/// Our own log files in `dir` that were last written to before `max_age`.
fn old_logs(dir: &Path, max_age: Duration) -> Vec<PathBuf> {
    let is_old = |entry: &std::fs::DirEntry| {
        let ours = entry.file_name().to_string_lossy().starts_with(LOG_NAME);
        let modified = entry
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok());
        ours && modified
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > max_age)
    };
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(is_old)
        .map(|e| e.path())
        .collect()
}

/// RUST_LOG (if set and valid) decides how much is logged, but switching the
/// access log off always has the last word.
fn log_filter(rust_log: Option<&str>, access_log: bool) -> tracing_subscriber::EnvFilter {
    let privacy = if access_log {
        ""
    } else {
        ",access=off,mediamtx=off"
    };
    rust_log
        .into_iter()
        .chain(["info"])
        .find_map(|base| tracing_subscriber::EnvFilter::try_new(format!("{base}{privacy}")).ok())
        .expect("the default filter is valid")
}

/// Stop in an orderly way on the first signal, at once on the second.
async fn stop_on_signal(shutdown: CancellationToken) {
    stop_signal().await;
    tracing::info!("stopping (once more to force it)");
    shutdown.cancel();
    stop_signal().await;
    std::process::exit(130);
}

#[cfg(unix)]
async fn stop_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate()).expect("cannot handle SIGTERM");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}

/// Closing the console window, logging off and shutting down count too:
/// Windows gives the process a few seconds to clean up.
#[cfg(windows)]
async fn stop_signal() {
    use tokio::signal::windows;
    let mut brk = windows::ctrl_break().expect("cannot handle Ctrl+Break");
    let mut close = windows::ctrl_close().expect("cannot handle closing the window");
    let mut logoff = windows::ctrl_logoff().expect("cannot handle logging off");
    let mut down = windows::ctrl_shutdown().expect("cannot handle shutdown");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = brk.recv() => {}
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = down.recv() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_old_logs_are_deleted() {
        let dir = std::env::temp_dir().join(format!("castbuddy-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("castbuddy.log.dir")).unwrap();
        let days = |n: u64| std::time::SystemTime::now() - Duration::from_secs(n * 24 * 60 * 60);
        for (name, age) in [
            ("castbuddy.log.2026-01-01", 31),
            ("castbuddy.log.2026-01-02", 29),
            ("castbuddy.log", 400),
            ("notes.txt", 400),
        ] {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            file.set_modified(days(age)).unwrap();
        }
        let mut old = old_logs(&dir, Duration::from_secs(30 * 24 * 60 * 60));
        old.sort();
        assert_eq!(
            old,
            [
                dir.join("castbuddy.log"),
                dir.join("castbuddy.log.2026-01-01")
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn switching_the_access_log_off_always_wins() {
        for rust_log in [
            None,
            Some("debug"),
            Some("info,access=trace"),
            Some("castbuddy=inof,=bad"),
        ] {
            let off = log_filter(rust_log, false).to_string();
            assert!(
                off.contains("access=off") && off.contains("mediamtx=off"),
                "{rust_log:?} -> {off}"
            );
            assert!(!off.contains("access=trace"), "{off}");
        }
        assert_eq!(log_filter(None, true).to_string(), "info");
        assert_eq!(
            log_filter(Some("=bad"), true).to_string(),
            "info",
            "a typo does not silence the log"
        );
    }
}
