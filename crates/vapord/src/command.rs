// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Starts and stops `vapord`, the Vapor daemon.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use crate::http::serve_tcp_with_auth_and_shutdown;
#[cfg(unix)]
use crate::http::serve_unix_with_auth_and_shutdown;
use crate::rex_client::CliRexClient;
use crate::state::DaemonState;
use tokio::sync::watch;
use vapor_core::RoutingPolicy;
use vapor_providers::host_identity::load_or_create_host_id;

const DEFAULT_LISTEN: &str = "127.0.0.1:7845";
const DEFAULT_REAPER_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_PROBE_INTERVAL_SECS: u64 = 180;
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
struct CliConfig {
    state: Option<PathBuf>,
    socket: Option<PathBuf>,
    auth_token: Option<String>,
    listen: Option<SocketAddr>,
    probe_interval_secs: Option<u64>,
    show_version: bool,
    reset_hook: Option<String>,
    show_help: bool,
}

fn parse_args<I>(args: I) -> Result<CliConfig, String>
where
    I: IntoIterator<Item = String>,
{
    let mut cfg = CliConfig::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--help" | "-h" => cfg.show_help = true,
            "--version" | "-V" => cfg.show_version = true,
            "--listen" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--listen requires an <addr> argument".to_string())?;
                let addr = val
                    .parse::<SocketAddr>()
                    .map_err(|err| format!("invalid --listen address '{val}': {err}"))?;
                cfg.listen = Some(addr);
            }
            "--socket" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--socket requires a <path> argument".to_string())?;
                cfg.socket = Some(PathBuf::from(val));
            }
            "--state" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--state requires a <path> argument".to_string())?;
                cfg.state = Some(PathBuf::from(val));
            }
            "--reset-hook" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--reset-hook requires a <cmd> argument".to_string())?;
                cfg.reset_hook = Some(val);
            }
            "--probe-interval-secs" => {
                let val = iter.next().ok_or_else(|| {
                    "--probe-interval-secs requires a <secs> argument".to_string()
                })?;
                let secs = val
                    .parse::<u64>()
                    .map_err(|err| format!("invalid --probe-interval-secs '{val}': {err}"))?;
                cfg.probe_interval_secs = Some(secs);
            }
            "--auth-token" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--auth-token requires a <token> argument".to_string())?;
                cfg.auth_token = Some(val);
            }
            // An installed service can still start the daemon with these, and an update in
            // place starts it again with the same ones. What they turned on is gone.
            "--relay" | "--relay-content" | "--sync" => {}
            value if value.starts_with("--relay-content=") => {}
            "--relay-url" | "--relay-token" | "--plugins-dir" => drop(iter.next()),
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }
    Ok(cfg)
}

/// A service installed by an earlier release passes options of features that are gone. The last
/// ones here are what 0.7.84 wrote for a computer that was linked to the cloud.
#[test]
fn options_of_removed_features_are_accepted_and_change_nothing() {
    let parse = |args: &[&str]| parse_args(args.iter().map(|arg| arg.to_string()));
    let config = parse(&[
        "--relay",
        "--relay-content=v1:0123",
        "--sync",
        "--relay-content",
        "--relay-url",
        "https://relay.invalid",
        "--relay-token",
        "fixture",
        "--plugins-dir",
        "/old/plugins",
        "--socket",
        "/tmp/vapor.sock",
    ])
    .unwrap();
    assert_eq!(config.socket, Some("/tmp/vapor.sock".into()));
    assert!(config.listen.is_none() && config.auth_token.is_none());
    let content = format!("--relay-content={}", "0a".repeat(32));
    let service = ["--listen", "127.0.0.1:7845", "--state", "/pool.json"];
    let linked = parse(&[&service[..], &["--relay", &content]].concat()).unwrap();
    assert_eq!(linked.listen, parse(&service).unwrap().listen);
    assert!(linked.listen.is_some());
    assert_eq!(linked.state, Some("/pool.json".into()));
    assert!(parse(&["--unknown"]).is_err());
}

fn print_help() {
    println!(
        "vapord {VERSION} - Vapor pool coordinator daemon\n\n\
         USAGE:\n    \
             vapord [OPTIONS]\n\n\
         OPTIONS:\n    \
             --listen <addr>      TCP bind address (default: {DEFAULT_LISTEN} when --socket is not set)\n    \
             --socket <path>      Unix domain socket path\n    \
             --state <path>                Optional JSON file for atomic pool persistence (e.g. pool.json)\n    \
             --reset-hook <cmd>            Shell command spawned on ResetEligible events\n    \
             --probe-interval-secs <secs>  Background usage probe interval in seconds (default: {DEFAULT_PROBE_INTERVAL_SECS}, 0 disables)\n    \
             --auth-token <token>          Require Authorization: Bearer <token> on /v1/* endpoints (env: VAPOR_AUTH_TOKEN)\n    \
             -h, --help                    Print help\n    \
             -V, --version                 Print version"
    );
}

/// The signals that stop the daemon or start it again. Each handler is registered when its
/// function is called, before the daemon serves anything, so a SIGTERM that arrives as soon
/// as the socket answers reaches the shutdown path instead of the default action, which kills
/// the process before it persists and removes its socket. The returned future ends at the
/// first signal.
#[cfg(unix)]
mod shutdown {
    use std::future::Future;
    use tokio::signal::unix::{SignalKind, signal};

    fn arrives(kind: SignalKind) -> impl Future<Output = ()> + Send {
        let mut heard = signal(kind).ok();
        async move {
            match heard.as_mut() {
                Some(signal) => drop(signal.recv().await),
                None => std::future::pending().await,
            }
        }
    }

    pub(super) fn stop() -> impl Future<Output = ()> + Send {
        let terminated = arrives(SignalKind::terminate());
        let interrupted = arrives(SignalKind::interrupt());
        async move {
            tokio::select! {
                () = terminated => {}
                () = interrupted => {}
            }
        }
    }

    /// SIGUSR2 asks the daemon to start its command again in its own place:
    /// [`vapor_events::RESTART_IN_PLACE_FEATURE`]. A closing terminal sends SIGHUP, also to a
    /// daemon that somebody started there by hand.
    pub(super) fn start_again() -> impl Future<Output = ()> + Send {
        arrives(SignalKind::user_defined2())
    }

    #[cfg(test)]
    mod tests {
        use crate::update::{RESTART_EXIT, SUPERVISOR_ENV, SYSTEMD_MAIN_ENV};
        use nix::sys::signal::{Signal, raise};

        const CHILD: &str = "VAPORD_SHUTDOWN_SIGNAL_CHILD";

        /// A signal raised right after the calls, before a future is first polled, still
        /// ends its own future: the handler was in place. Run in a child copy of the test
        /// binary, since without a handler the signal ends the process, or is ignored, as
        /// SIGUSR2 by a daemon that started in the place of another.
        #[test]
        #[ignore = "after the timed run: re-runs this binary as a child (scripts/long-tests.sh)"]
        fn a_signal_right_after_registration_reaches_the_shutdown_path() {
            const NAME: &str = "command::shutdown::tests::a_signal_right_after_registration_reaches_the_shutdown_path";
            if let Ok(signal) = std::env::var(CHILD) {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let heard = runtime.block_on(async {
                    let (stop, start_again) = (super::stop(), super::start_again());
                    raise(signal.parse::<Signal>().unwrap()).unwrap();
                    tokio::select! {
                        () = stop => 42,
                        () = start_again => 43,
                        () = tokio::time::sleep(std::time::Duration::from_secs(5)) => 1,
                    }
                });
                std::process::exit(heard);
            }
            for (signal, heard) in [("SIGTERM", 42), ("SIGINT", 42), ("SIGUSR2", 43)] {
                let out = std::process::Command::new("/bin/sh")
                    .args(["-c", "trap '' USR2; exec \"$0\" \"$@\""])
                    .arg(std::env::current_exe().unwrap())
                    .args(["--exact", NAME, "--include-ignored", "--test-threads=1"])
                    .env(CHILD, signal)
                    .stdin(std::process::Stdio::null())
                    .output()
                    .unwrap();
                let said = String::from_utf8_lossy(&out.stderr);
                assert_eq!(out.status.code(), Some(heard), "{signal}: {said}");
            }
        }

        // [screen.restart]
        /// Whoever stops a daemon while it ends its work to start again doesn't want the next
        /// one. The last look finds a stop that came before it. A later one ends the process.
        #[test]
        #[ignore = "after the timed run: re-runs this binary as a child (scripts/long-tests.sh)"]
        fn a_stop_in_the_last_moments_of_a_restart_ends_the_daemon() {
            const NAME: &str =
                "command::shutdown::tests::a_stop_in_the_last_moments_of_a_restart_ends_the_daemon";
            const LATER: &str = "nobody stopped it so far";
            if let Ok(part) = std::env::var(CHILD) {
                let late = part.starts_with("late ");
                let signal: Signal = part.trim_start_matches("late ").parse().unwrap();
                let runtime = tokio::runtime::Runtime::new().unwrap();
                let stopped = runtime.block_on(async {
                    let stop = super::stop();
                    if !late {
                        raise(signal).unwrap();
                    }
                    crate::command::stopped_meanwhile(stop).await
                });
                if late && !stopped {
                    println!("{LATER}");
                    raise(signal).unwrap();
                }
                std::process::exit(if stopped && !late { 42 } else { 1 });
            }
            let late = i32::from(RESTART_EXIT);
            for signal in ["SIGTERM", "SIGINT"] {
                for (part, manager, code) in [
                    (signal.to_owned(), "", 42),
                    (format!("late {signal}"), "", 0),
                    (format!("late {signal}"), "systemd", late),
                ] {
                    let out = std::process::Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", NAME, "--include-ignored", "--nocapture"])
                        .env(CHILD, &part)
                        .env(SUPERVISOR_ENV, manager)
                        .env_remove(SYSTEMD_MAIN_ENV)
                        .stdin(std::process::Stdio::null())
                        .output()
                        .unwrap();
                    let said = String::from_utf8_lossy(&out.stdout);
                    assert_eq!(out.status.code(), Some(code), "{part}: {said}");
                    assert_eq!(said.contains(LATER), code != 42, "{part}: {said}");
                }
            }
        }
    }
}

#[cfg(not(unix))]
mod shutdown {
    pub(super) fn stop() -> impl std::future::Future<Output = ()> + Send {
        async {
            let _ = tokio::signal::ctrl_c().await;
        }
    }

    pub(super) fn start_again() -> impl std::future::Future<Output = ()> + Send {
        std::future::pending()
    }
}

/// Serves until a stop signal (`Ok(false)`) or until the daemon should start its command
/// again, which can lead to another release by then (`Ok(true)`).
async fn run(mut cfg: CliConfig) -> Result<bool, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is required for stable host identity".to_string())?;
    let profile =
        vapor_os::private_file::profile::acquire(&home, cfg.state.as_deref()).map_err(|err| {
            match err.kind() {
                std::io::ErrorKind::ResourceBusy => err.to_string(),
                _ => format!("cannot open a private, unlocked Vapor profile: {err}"),
            }
        })?;
    let host_id = load_or_create_host_id(&home)
        .map_err(|err| format!("failed to initialize host identity: {err}"))?;
    let listen_addr = match (cfg.listen, &cfg.socket) {
        (Some(addr), _) => Some(addr),
        (None, None) => Some(
            DEFAULT_LISTEN
                .parse::<SocketAddr>()
                .expect("default listen addr is valid"),
        ),
        (None, Some(_)) => None,
    };

    let auth_token = cfg
        .auth_token
        .take()
        .or_else(|| std::env::var("VAPOR_AUTH_TOKEN").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if listen_addr.is_some_and(|addr| !addr.ip().is_loopback()) && auth_token.is_none() {
        return Err("non-loopback listeners require VAPOR_AUTH_TOKEN or --auth-token".to_string());
    }

    // Before anything is bound or served: see `shutdown`.
    let mut stop = std::pin::pin!(shutdown::stop());
    let start_again = shutdown::start_again();

    // Up to 0.7.84, a daemon doesn't take the lock on its database. While one runs at this
    // address, the start ends here, before it opens that database.
    let tcp_bound = if let Some(addr) = listen_addr {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|err| format!("failed to bind TCP {addr}: {err}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|err| format!("failed to read local TCP addr: {err}"))?;
        Some((listener, local_addr))
    } else {
        None
    };

    #[cfg(unix)]
    let unix_bound = if let Some(socket_path) = cfg.socket {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "failed to create socket parent directory {}: {err}",
                    parent.display()
                )
            })?;
        }
        if socket_path.exists() {
            let _ = std::fs::remove_file(&socket_path);
        }
        let listener = tokio::net::UnixListener::bind(&socket_path).map_err(|err| {
            format!(
                "failed to bind Unix socket {}: {err}",
                socket_path.display()
            )
        })?;
        Some((listener, socket_path))
    } else {
        None
    };

    #[cfg(not(unix))]
    if cfg.socket.is_some() {
        return Err("--socket is only supported on Unix platforms".to_string());
    }

    // Pass VAPOR_DAEMON_URL to Rex-spawned panes whenever vapord is bound to a non-default
    // TCP address or a Unix domain socket.
    #[cfg(unix)]
    let custom_daemon_url = if let Some((_, ref socket_path)) = unix_bound {
        Some(format!("unix://{}", socket_path.display()))
    } else if let Some((_, local_addr)) = tcp_bound {
        (local_addr.to_string() != DEFAULT_LISTEN).then(|| format!("http://{local_addr}"))
    } else {
        None
    };
    #[cfg(not(unix))]
    let custom_daemon_url = tcp_bound.as_ref().and_then(|(_, local_addr)| {
        (local_addr.to_string() != DEFAULT_LISTEN).then(|| format!("http://{local_addr}"))
    });

    let address = custom_daemon_url.clone();
    let runs = format!(
        "Vapor {VERSION} already runs at {} as process {}.",
        address.unwrap_or_else(|| format!("http://{DEFAULT_LISTEN}")),
        std::process::id()
    );
    if let Err(err) = profile.announce(&runs) {
        eprintln!("vapord: failed to write what runs into the lock file: {err}");
    }

    let mut state =
        DaemonState::load_for_host(RoutingPolicy::default(), cfg.state, cfg.reset_hook, host_id)
            .map_err(|err| format!("failed to initialize daemon state: {err}"))?;
    let reader = state.clone();
    if let Ok(Err(why)) = crate::blocking::run(move || crate::home::models::import(&reader)).await {
        eprintln!("vapord: could not import new session defaults. {why}");
    }
    state.find_claude_folder().await;
    if let Some(url) = custom_daemon_url {
        state = state.with_rex_client(Arc::new(CliRexClient::new().with_daemon_url(url)));
    }

    // The local token for /v2 writes is replaced at each start.
    match state.issue_local_token() {
        Ok(None) if profile.requires_local_token() => {
            return Err("the private daemon profile must have a local token".into());
        }
        Err(err) if profile.requires_local_token() => {
            return Err(format!("failed to issue a private local token: {err}"));
        }
        Err(err) => eprintln!("vapord: failed to write the local token: {err}"),
        Ok(_) => {}
    }
    // Pool and session state live outside the store's transactions, so a crash can
    // leave the event log and the loaded state apart. Record what differs.
    if let Err(err) = state.reconcile_event_log().await {
        eprintln!("vapord: failed to reconcile the event log: {err}");
    }
    let summaries =
        crate::spawn_background(crate::prompt_history::automatic::worker(state.clone()));
    let retention = crate::events_v2::spawn_retention(state.clone());
    let wal_checkpoint = crate::events_v2::spawn_wal_checkpoint(state.clone());
    let notification_clock = state.start_notifications();
    let disk_watch = crate::spawn_background(crate::home::disk::run(state.clone()));
    let network_watch = crate::spawn_background(crate::presence::watch(state.clone()));
    // Sessions that ended with a machine restart left tasks whose process ids now belong
    // to other programs; settle those before anything reads the task list.
    if let Err(err) = state.reap_reused_pids().await {
        eprintln!("vapord: failed to settle sessions left over from before a restart: {err}");
    }
    if let Err(err) = state.recall_wrappers() {
        crate::home::reclaim::missing_wrappers(&state);
        eprintln!("vapord: could not read back which sessions run: {err}");
    }
    let reclaim = crate::spawn_background(crate::home::reclaim::run(state.clone()));
    let mission_supervisor = state.spawn_mission_supervisor();
    let landing_supervisor = state.spawn_landing_supervisor();
    let monitor_supervisor = state.spawn_monitor_supervisor();
    let shepherd_supervisor = state.spawn_pr_shepherd_supervisor();
    let reaper = state.spawn_reaper(DEFAULT_REAPER_INTERVAL);
    let panes = state.spawn_pane_sync();
    let browser = state.start_browser_needs();
    crate::awake::start(&state);
    crate::standstill::watch(&state);
    crate::spawn_background(crate::home::projects::keep(state.clone()));
    let probe_interval_secs = cfg
        .probe_interval_secs
        .unwrap_or(DEFAULT_PROBE_INTERVAL_SECS);
    if probe_interval_secs > 0 {
        let initial_probe_state = state.clone();
        crate::spawn_background(async move {
            if initial_probe_state.allow_subscriptions().is_ok()
                && let Err(err) = initial_probe_state.probe_local_usage().await
            {
                eprintln!("vapord: initial background usage probe failed: {err}");
            }
        });
        crate::spawn_background(crate::home::models::keep_fresh(state.clone()));
        crate::spawn_background(crate::client_update::keep(state.clone()));
    }
    let prober = (probe_interval_secs > 0)
        .then(|| state.spawn_prober(Duration::from_secs(probe_interval_secs)));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let mut server_handles = Vec::new();

    if let Some((listener, local_addr)) = tcp_bound {
        eprintln!("vapord {VERSION} listening on http://{local_addr}");

        let state_clone = state.clone();
        let token_clone = auth_token.clone();
        let mut rx = shutdown_rx.clone();
        server_handles.push(crate::spawn_background(async move {
            serve_tcp_with_auth_and_shutdown(listener, state_clone, token_clone, async move {
                let _ = rx.changed().await;
            })
            .await
        }));
    }

    #[cfg(unix)]
    let socket_cleanup_path = if let Some((listener, socket_path)) = unix_bound {
        eprintln!(
            "vapord {VERSION} listening on unix://{}",
            socket_path.display()
        );

        let state_clone = state.clone();
        let token_clone = auth_token.clone();
        let mut rx = shutdown_rx.clone();
        server_handles.push(crate::spawn_background(async move {
            serve_unix_with_auth_and_shutdown(listener, state_clone, token_clone, async move {
                let _ = rx.changed().await;
            })
            .await
        }));
        Some(socket_path)
    } else {
        None
    };

    // Listeners are bound and their serving tasks have been started.
    if !server_handles.is_empty() {
        crate::update::daemon_ready();
        if let Some(recorder) = vapor_telemetry::global() {
            recorder.record(vapor_telemetry::Event::FeatureUsed(
                vapor_telemetry::Feature::ServiceReady,
                vapor_telemetry::ResultCode::Ready,
                None,
            ));
        }
    }
    let telemetry_sender =
        crate::telemetry::spawn_flusher(shutdown_rx.clone(), !server_handles.is_empty());
    let restart = Arc::new(tokio::sync::Notify::new());
    let updates = crate::update::spawn(state.clone(), restart.clone(), shutdown_rx.clone());
    let restarting = tokio::select! {
        () = &mut stop => false,
        () = start_again => true,
        () = restart.notified() => true,
    };
    eprintln!("vapord shutting down...");
    // The next daemon has to ask the system again. This takes a moment, beside the rest.
    let bridge = (restarting || crate::update::under_service())
        .then(|| crate::blocking::run(vapor_os::keep_awake::IdleInhibitor::bridge));
    updates.abort();
    let _ = shutdown_tx.send(true);
    summaries.abort();
    mission_supervisor.abort();
    landing_supervisor.abort();
    monitor_supervisor.abort();
    shepherd_supervisor.abort();
    retention.abort();
    if let Some(sender) = telemetry_sender {
        sender.abort();
    }
    reclaim.abort();
    disk_watch.abort();
    network_watch.abort();
    notification_clock.abort();
    reaper.abort();
    panes.abort();
    state.rex_link().close();
    if let Some(browser) = browser {
        browser.abort();
    }
    if let Some(prober) = prober {
        prober.abort();
    }

    let servers = async {
        for handle in server_handles {
            match handle.await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => eprintln!("vapord server error: {err}"),
                Err(err) => eprintln!("vapord server task panicked: {err}"),
            }
        }
    };
    if tokio::time::timeout(REQUESTS_END, servers).await.is_err() {
        eprintln!("vapord: some requests were still open at shutdown");
    }

    if let Err(err) = state.persist_tasks().await {
        eprintln!("vapord: failed to persist session state: {err}");
    }
    if let Err(err) = state.persist().await {
        eprintln!("vapord: failed to persist state on shutdown: {err}");
    }
    state.event_log().close();
    if tokio::time::timeout(THREADS_END, wal_checkpoint)
        .await
        .is_err()
    {
        eprintln!("vapord: WAL checkpoint did not finish before shutdown");
    }
    final_checkpoint(&state).await;

    #[cfg(unix)]
    if let Some(path) = socket_cleanup_path {
        let _ = std::fs::remove_file(path);
    }
    if let Some(bridge) = bridge {
        let _ = bridge.await;
    }

    // Threads that still run may write. The system gives the lock back when the process ends
    // or becomes the next daemon.
    std::mem::forget(profile);
    Ok(restarting && !stopped_meanwhile(stop).await)
}

async fn final_checkpoint(state: &DaemonState) {
    if let Some(db) = state.vapor_store_if_open()
        && let Ok(Err(err)) = crate::blocking::run(move || {
            // [field.project] The listener closes the event log before it
            // drains requests. Their replies can outlive the checkpointer.
            vapor_store::field::stats::flush(&db);
            db.checkpoint_passive()
        })
        .await
    {
        eprintln!("vapord: final WAL checkpoint failed: {err}");
    }
}

// [field.project] An HTTP request can return after the listener closes the
// event log. Hold a competing write to leave its count pending without a timer.
#[tokio::test]
async fn final_checkpoint_saves_a_field_reply_after_the_event_log_closes() {
    use vapor_proto::field::{Action, Board};
    use vapor_store::field::{Author, stats};

    let dir = crate::TempDir::new("late-field-reply");
    let state =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
            .unwrap();
    let handle = crate::events_v2::spawn_wal_checkpoint(state.clone());
    state.event_log().close();
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .unwrap()
        .unwrap();
    let db = state.vapor_store().unwrap();
    let path = state.database_path().unwrap();
    let other = vapor_store::sqlite_ffi::open_raw_for_tests(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let board = Board::default();
    let bytes = serde_json::to_vec(&board).unwrap().len();
    stats::record(
        &db,
        "project",
        stats::Client::Vapor(Author::Person),
        &Action::Read(Default::default()),
        Some((&board, bytes)),
        1,
        Duration::ZERO,
    );
    assert_eq!(stats::pending(&db), stats::enabled());
    other.execute_batch("ROLLBACK").unwrap();
    final_checkpoint(&state).await;
    assert!(!stats::pending(&db));

    // A report on the original handle would also include buffered counts.
    let report = vapor_store::VaporStore::field_local(
        &path,
        "project",
        None,
        Action::Stats {
            days: 1,
            storage: false,
        },
        || 1,
    )
    .unwrap()
    .stats
    .unwrap();
    assert_eq!(report.total.calls, u64::from(stats::enabled()));
    assert_eq!(
        report.total.response_bytes,
        report.total.calls * bytes as u64
    );
}

/// Whether someone stopped the daemon, as `vapor daemon stop` does, while it ended its work to
/// start again. This is the last look: a stop that comes later ends the process itself.
async fn stopped_meanwhile(stop: impl Future<Output = ()>) -> bool {
    crate::update::end_when_stopped();
    let moment = Duration::from_millis(1);
    tokio::time::timeout(moment, stop).await.is_ok()
}

/// Until the next daemon starts, every session is without one. So this one doesn't wait for
/// a usage reading, which can take most of a minute, nor for a request that wants to see it.
const REQUESTS_END: Duration = Duration::from_secs(3);
/// By now everything is stored. A manager that thinks needs a moment to end its client.
const THREADS_END: Duration = Duration::from_secs(2);

pub fn run_from_env() -> ExitCode {
    let runtime = tokio::runtime::Runtime::new().expect("a runtime");
    let ended = runtime.block_on(run_to_end());
    runtime.shutdown_timeout(THREADS_END);
    ended.unwrap_or_else(crate::update::restart_process)
}

/// The status to exit with, or none when the daemon should start its command again.
async fn run_to_end() -> Option<ExitCode> {
    let cfg = match parse_args(std::env::args().skip(1)) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("error: {err}\nRun `vapord --help` for usage.");
            return Some(ExitCode::from(2));
        }
    };

    if cfg.show_help {
        print_help();
        return Some(ExitCode::SUCCESS);
    }

    if cfg.show_version {
        println!("vapord {VERSION}");
        return Some(ExitCode::SUCCESS);
    }

    vapor_os::process::clear_inherited();
    crate::telemetry::init();
    let outcome = run(cfg).await;
    if outcome == Ok(true) {
        return None;
    }
    crate::update::forget_start();
    Some(match outcome {
        Ok(_) => crate::update::stopped_by_signal(),
        Err(err) => {
            eprintln!("vapord: {err}");
            ExitCode::FAILURE
        }
    })
}
