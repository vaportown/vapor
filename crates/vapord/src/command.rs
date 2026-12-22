// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapord` — lightweight Vapor pool coordinator daemon.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use crate::http::serve_tcp_with_auth_and_shutdown;
#[cfg(unix)]
use crate::http::serve_unix_with_auth_and_shutdown;
use crate::plugins::PluginRegistry;
use crate::relay::{
    DEFAULT_RELAY_URL, RelayConfig, load_cloud_config, load_or_create_host_id, run_relay_agent,
};
use crate::rex_client::CliRexClient;
use crate::state::{DaemonState, local_hostname};
use tokio::sync::watch;
use vapor_core::RoutingPolicy;
use vapor_proto::HostId;
use vapor_providers::host_identity::RelayGrant;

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
    relay_token: Option<String>,
    plugins_dir: Option<PathBuf>,
    reset_hook: Option<String>,
    relay: bool,
    relay_content: bool,
    grant: Option<RelayGrant>,
    relay_url: Option<String>,
    show_help: bool,
    sync: bool,
}

impl CliConfig {
    fn sharing(
        &self,
        supervised: bool,
        saved: Option<&crate::relay::CloudConfig>,
        installation: &str,
    ) -> bool {
        if !self.relay_content {
            return false;
        }
        let Some(expected) = self.grant else {
            // A bare flag is a choice for one foreground launch. An older
            // service has no record of which account the person approved.
            return !supervised;
        };
        let current = saved
            .filter(|saved| saved.host_id.as_deref() == Some(installation))
            .and_then(|saved| {
                RelayGrant::for_account(&saved.relay_url, installation, saved.user_id.as_deref()?)
            });
        current == Some(expected)
    }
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
            "--plugins-dir" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--plugins-dir requires a <path> argument".to_string())?;
                cfg.plugins_dir = Some(PathBuf::from(val));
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
            "--sync" => {
                cfg.sync = true;
                cfg.relay = true;
            }
            "--relay" => {
                cfg.relay = true;
            }
            "--relay-content" if !cfg.relay_content => cfg.relay_content = true,
            value if value.starts_with("--relay-content=") && !cfg.relay_content => {
                cfg.grant =
                    Some(RelayGrant::parse(value).ok_or("Invalid installed relay choice.")?);
                cfg.relay_content = true;
            }
            "--relay-url" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--relay-url requires a <url> argument".to_string())?;
                cfg.relay_url = Some(val);
            }
            "--relay-token" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--relay-token requires a <token> argument".to_string())?;
                cfg.relay_token = Some(val);
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
    }
    if cfg.relay_content && !cfg.relay {
        return Err("Use --relay-content only with --relay or --sync.".into());
    }
    Ok(cfg)
}

/// The line logged when the relay starts, so the log shows which mode this host runs in.
fn relay_notice(content: bool) -> &'static str {
    if content {
        "--relay-content lets the relay read live prompts, paths, and other content. Restart without it to share status only."
    } else {
        "this host shares status only through the relay. Remote dispatch, Forum answers, and Mission steering need --relay-content."
    }
}

#[test]
fn relay_start_logs_one_line_for_either_mode() {
    let status = relay_notice(false);
    assert!(status.contains("shares status only"), "{status}");
    assert!(status.contains("--relay-content"), "{status}");
    let content = relay_notice(true);
    assert!(content.contains("read live prompts"), "{content}");
    assert_ne!(status, content);
    for line in [status, content] {
        assert!(!line.contains('\n'));
    }
}

#[test]
fn a_supervised_content_choice_requires_the_same_saved_sign_in() {
    use vapor_providers::host_identity::RelayGrant;
    let grant = RelayGrant::for_account("https://relay.invalid", "host", "user").unwrap();
    let arg = grant.argument();
    let config = parse_args(["--relay".to_string(), arg.clone()]).unwrap();
    let mut saved = crate::relay::CloudConfig {
        relay_url: "https://relay.invalid".into(),
        token: "fixture".into(),
        host_id: Some("host".into()),
        user_id: Some("user".into()),
        device_id: None,
        email: None,
    };
    let allowed = |saved: &crate::relay::CloudConfig| config.sharing(true, Some(saved), "host");
    assert!(allowed(&saved));
    assert!(!config.sharing(true, None, "host"));
    // An environment override cannot carry a copied service to a new host.
    assert!(!config.sharing(true, Some(&saved), "different-host"));
    saved.user_id = Some("another-user".into());
    assert!(!allowed(&saved));
    saved.user_id = None;
    assert!(!allowed(&saved));
    saved.user_id = Some("user".into());
    saved.host_id = Some("another-host".into());
    assert!(!allowed(&saved));
    saved.host_id = Some("host".into());
    saved.relay_url = "https://other.invalid".into();
    assert!(!allowed(&saved));
    let direct = parse_args(["--relay".to_string(), "--relay-content".to_string()]).unwrap();
    assert!(!direct.sharing(true, Some(&saved), "host"));
    assert!(direct.sharing(false, None, "host"));
    for repeated in ["--relay-content".to_string(), arg.clone()] {
        assert!(parse_args(["--relay".to_string(), arg.clone(), repeated]).is_err());
    }
    assert!(parse_args([arg]).is_err());
}

#[test]
fn relay_content_requires_a_separate_explicit_choice() {
    let parse = |args: &[&str]| parse_args(args.iter().map(|a| a.to_string()));
    assert!(parse(&["--relay-content"]).is_err());
    assert!(parse(&["--relay-url", "https://relay.invalid", "--relay-content"]).is_err());
    for mode in ["--relay", "--sync"] {
        assert!(!parse(&[mode]).unwrap().relay_content);
        assert!(parse(&[mode, "--relay-content"]).unwrap().relay_content);
        assert!(parse(&["--relay-content", mode]).is_ok());
        assert!(parse(&[mode, "--relay-content", "--relay-content"]).is_err());
    }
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
             --plugins-dir <path>          Directory containing lifecycle plugin manifests\n    \
             --probe-interval-secs <secs>  Background usage probe interval in seconds (default: {DEFAULT_PROBE_INTERVAL_SECS}, 0 disables)\n    \
             --auth-token <token>          Require Authorization: Bearer <token> on /v1/* endpoints (env: VAPOR_AUTH_TOKEN)\n    \
             --relay                       Share IDs, status, and usage through Vapor Cloud Relay, and accept harness and fuel pool commands\n    \
             --relay-content               Allow the relay to read live prompts, paths, and other content for this launch with --relay or --sync\n    \
             --sync                        Connect to the relay and pull account edits. Review uploads with vapor sync preview\n    \
             --relay-url <url>             Cloud Relay base URL (env: VAPOR_RELAY_URL, default: {DEFAULT_RELAY_URL})\n    \
             --relay-token <token>         Cloud Relay Bearer token (env: VAPOR_RELAY_TOKEN)\n    \
             -h, --help                    Print help\n    \
             -V, --version                 Print version"
    );
}

/// The signals that stop the daemon. Each handler is registered when this is called,
/// before the daemon serves anything, so a SIGTERM that arrives as soon as the socket
/// answers reaches the shutdown path instead of the default action, which kills the
/// process before it persists and removes its socket. The returned future ends at the
/// first signal.
#[cfg(unix)]
mod shutdown {
    use tokio::signal::unix::{SignalKind, signal};

    pub(super) fn signals() -> impl std::future::Future<Output = ()> + Send {
        let mut terminate = signal(SignalKind::terminate()).ok();
        let mut interrupt = signal(SignalKind::interrupt()).ok();
        async move {
            let terminated = async {
                match terminate.as_mut() {
                    Some(sig) => drop(sig.recv().await),
                    None => std::future::pending().await,
                }
            };
            let interrupted = async {
                match interrupt.as_mut() {
                    Some(sig) => drop(sig.recv().await),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                _ = terminated => {}
                _ = interrupted => {}
            }
        }
    }

    #[cfg(test)]
    mod tests {
        /// A SIGTERM raised right after the call, before the future is first polled,
        /// still ends the future: the handler was in place. Run in a child copy of the
        /// test binary, since without a handler the signal ends the process.
        #[test]
        #[ignore = "after the timed run: re-runs this binary as a child (scripts/long-tests.sh)"]
        fn a_sigterm_right_after_registration_reaches_the_shutdown_path() {
            const CHILD: &str = "VAPORD_SHUTDOWN_SIGNAL_CHILD";
            const NAME: &str = "command::shutdown::tests::a_sigterm_right_after_registration_reaches_the_shutdown_path";
            if std::env::var_os(CHILD).is_some() {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let ended = runtime.block_on(async {
                    let stop = super::signals();
                    nix::sys::signal::raise(nix::sys::signal::Signal::SIGTERM).unwrap();
                    tokio::time::timeout(std::time::Duration::from_secs(5), stop)
                        .await
                        .is_ok()
                });
                std::process::exit(if ended { 42 } else { 1 });
            }
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--include-ignored", "--test-threads=1"])
                .env(CHILD, "1")
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert_eq!(
                out.status.code(),
                Some(42),
                "{:?}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

#[cfg(not(unix))]
mod shutdown {
    pub(super) fn signals() -> impl std::future::Future<Output = ()> + Send {
        async {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

/// Serves until a stop signal (`Ok(false)`) or until the daemon should restart into an
/// installed release (`Ok(true)`).
async fn run(mut cfg: CliConfig) -> Result<bool, String> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is required for stable host identity".to_string())?;
    let profile = vapor_os::private_file::profile::acquire(&home, cfg.state.as_deref())
        .map_err(|err| format!("cannot open a private, unlocked Vapor profile: {err}"))?;
    let install_host_id = load_or_create_host_id(&home)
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

    let env_relay_url = std::env::var("VAPOR_RELAY_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let env_relay_token = std::env::var("VAPOR_RELAY_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let relay_requested = cfg.relay
        || cfg.relay_token.is_some()
        || env_relay_token.is_some()
        || cfg.relay_url.is_some();

    let cloud_cfg = if relay_requested {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .and_then(|home| load_cloud_config(&home))
    } else {
        None
    };

    // A command-line or environment credential has no saved account to
    // compare with an installed choice. Never infer one from a nearby file.
    let from_saved = cfg.relay_token.is_none() && env_relay_token.is_none();
    let content = cfg.sharing(
        std::env::var_os(crate::update::SUPERVISOR_ENV).is_some(),
        cloud_cfg.as_ref().filter(|_| from_saved),
        &install_host_id.0,
    );
    // Whether the relay token came from cloud.json, which a later `vapor login` rewrites.
    let mut token_from_cloud = false;
    let relay_config = if relay_requested {
        let relay_url = cfg
            .relay_url
            .or(env_relay_url)
            .or_else(|| cloud_cfg.as_ref().map(|c| c.relay_url.clone()))
            .filter(|url| !url.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_RELAY_URL.to_string());
        let origin = crate::relay::http_to_ws_origin(&relay_url)?;
        token_from_cloud = from_saved;
        let token = cfg
            .relay_token
            .or(env_relay_token)
            .or_else(|| {
                cloud_cfg
                    .as_ref()
                    .filter(|saved| {
                        crate::relay::http_to_ws_origin(&saved.relay_url)
                            .ok()
                            .as_ref()
                            == Some(&origin)
                    })
                    .map(|c| c.token.clone())
            })
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        match token {
            Some(token) => {
                let host_name = local_hostname();
                let host_id = std::env::var("VAPOR_HOST_ID")
                    .ok()
                    .or_else(|| cloud_cfg.as_ref().and_then(|c| c.host_id.clone()))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| install_host_id.0.clone());
                if host_id != install_host_id.0 {
                    return Err("linked cloud identity does not match this installation; run `vapor login` again".to_string());
                }
                Some(RelayConfig {
                    relay_url,
                    token,
                    host_id,
                    host_name,
                })
            }
            None => {
                return Err(
                    "vapord: --relay enabled but no token found in --relay-token, VAPOR_RELAY_TOKEN, \
                     or a matching ~/.config/vapor/cloud.json; run `vapor login` to link this host".to_string()
                );
            }
        }
    } else {
        None
    };

    let state_file = cfg.state.clone();
    let mut state = DaemonState::load_for_host(
        RoutingPolicy::default(),
        cfg.state,
        cfg.reset_hook,
        install_host_id.clone(),
    )
    .map_err(|err| format!("failed to initialize daemon state: {err}"))?;
    state.local_health(vapor_store::local_health::Development::local());

    if let Some(ref relay) = relay_config {
        state = state.with_host_id(HostId(relay.host_id.clone()));
        let mut activity = state.sync_activity();
        activity.relay_enabled = true;
        activity.relay_content = content;
        if cfg.relay_content && !content {
            eprintln!(
                "vapord: The installed relay choice does not match this sign-in. Run `vapor daemon install --relay-content` to allow content for this account."
            );
        }
        eprintln!("vapord: {}", relay_notice(content));
    }
    let plugins_dir = cfg
        .plugins_dir
        .clone()
        .unwrap_or_else(|| crate::plugins::default_plugins_dir(&home));
    let working = std::env::current_dir().ok();
    crate::plugin_host::set_protected_folders(crate::plugin_host::daemon_folders(
        &home,
        working.as_deref(),
        state_file.as_deref(),
        cfg.socket.as_deref(),
        &plugins_dir,
        state.database_path().as_deref(),
    ));
    crate::plugin_host::set_local_directory(plugins_dir);
    if let Some(plugins_dir) = cfg.plugins_dir {
        state = state.with_plugins(PluginRegistry::load_from_dir(&plugins_dir));
    }

    // Before anything is bound or served: see `shutdown`.
    let stop = shutdown::signals();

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

    // Plugins are told where to reach this daemon, whichever address it listens on.
    state.plugins().set_daemon_url(
        custom_daemon_url
            .clone()
            .unwrap_or_else(|| format!("http://{DEFAULT_LISTEN}")),
    );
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
    let mission_shadow = crate::mission_shadow::start(&state)?;
    let summaries = crate::spawn_background(
        crate::prompt_history::summary_policy::automatic::worker(state.clone()),
    );
    let retention = crate::events_v2::spawn_retention(state.clone());
    // One presence sampler per host; it stops when the event log starts closing.
    crate::presence::start(&state);
    // One line for the person's attention; it steps when presence changes.
    crate::attention::start(&state);
    // With the `connections` switch on, the secret store opens and the display copy
    // is checked against it. Off, nothing happens.
    crate::connections::start(&state);
    // The built-in delivery triggers exist before the evaluator's first pass.
    let notification_clock = state.start_notifications();
    // Follows the log from its cursor; its first pass finishes firings a crash left.
    let trigger_evaluator = state.spawn_trigger_evaluator();
    // Sessions that ended with a machine restart left tasks whose process ids now belong
    // to other programs; settle those before anything reads the task list.
    if let Err(err) = state.reap_reused_pids().await {
        eprintln!("vapord: failed to settle sessions left over from before a restart: {err}");
    }
    let mission_supervisor = state.spawn_mission_supervisor();
    let landing_supervisor = state.spawn_landing_supervisor();
    let shepherd_supervisor = state.spawn_pr_shepherd_supervisor();
    let reaper = state.spawn_reaper(DEFAULT_REAPER_INTERVAL);
    let panes = state.spawn_pane_sync();
    let browser = state.start_browser_needs();
    let probe_interval_secs = cfg
        .probe_interval_secs
        .unwrap_or(DEFAULT_PROBE_INTERVAL_SECS);
    if probe_interval_secs > 0 {
        let initial_probe_state = state.clone();
        crate::spawn_background(async move {
            if let Err(err) = initial_probe_state.probe_local_usage().await {
                eprintln!("vapord: initial background usage probe failed: {err}");
            }
        });
    }
    let prober = (probe_interval_secs > 0)
        .then(|| state.spawn_prober(Duration::from_secs(probe_interval_secs)));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    #[cfg(target_os = "macos")]
    let embedding_index = crate::spawn_background(crate::index_local_embeddings(
        state.clone(),
        shutdown_rx.clone(),
    ));

    let search_upkeep =
        crate::workspace_http::spawn_search_upkeep(state.clone(), shutdown_rx.clone());
    let telemetry_sender = crate::telemetry::spawn_flusher(shutdown_rx.clone());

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

    let sync_handle = if cfg.sync {
        Some(crate::spawn_background(crate::sync::run(
            relay_config.clone().ok_or("sync requires a linked relay")?,
            state.clone(),
            shutdown_rx.clone(),
        )))
    } else {
        None
    };

    let cloud_json = token_from_cloud
        .then(|| std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")))
        .flatten()
        .map(|home| crate::relay::cloud_config_path(&PathBuf::from(home)));
    let relay_handle = relay_config.map(|relay_cfg| {
        let state_clone = state.clone();
        let rx = shutdown_rx.clone();
        crate::spawn_background(async move {
            run_relay_agent(relay_cfg, state_clone, rx, cloud_json).await;
        })
    });

    let restart = Arc::new(tokio::sync::Notify::new());
    let updates = crate::update::spawn(state.clone(), restart.clone(), shutdown_rx.clone());
    let restarting = tokio::select! {
        () = stop => false,
        () = restart.notified() => true,
    };
    eprintln!("vapord shutting down...");
    updates.abort();
    let _ = shutdown_tx.send(true);
    #[cfg(target_os = "macos")]
    embedding_index.abort();
    if let Some(worker) = mission_shadow {
        worker.abort();
    }
    summaries.abort();
    mission_supervisor.abort();
    landing_supervisor.abort();
    shepherd_supervisor.abort();
    retention.abort();
    search_upkeep.abort();
    if let Some(sender) = telemetry_sender {
        sender.abort();
    }
    // Running trigger commands are stopped and their firings recorded as stopped,
    // never done, before the evaluator goes.
    state.stop_trigger_runs().await;
    trigger_evaluator.abort();
    notification_clock.abort();
    reaper.abort();
    panes.abort();
    if let Some(browser) = browser {
        browser.abort();
    }
    if let Some(prober) = prober {
        prober.abort();
    }
    if let Some(sync) = sync_handle {
        let _ = sync.await;
    }
    if let Some(relay) = relay_handle {
        let _ = tokio::time::timeout(Duration::from_secs(2), relay).await;
    }

    for handle in server_handles {
        match handle.await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => eprintln!("vapord server error: {err}"),
            Err(err) => eprintln!("vapord server task panicked: {err}"),
        }
    }

    if let Err(err) = state.persist_tasks().await {
        eprintln!("vapord: failed to persist session state: {err}");
    }
    if let Err(err) = state.persist().await {
        eprintln!("vapord: failed to persist state on shutdown: {err}");
    }

    if !state.health_writes().drain().await {
        eprintln!("vapord: some local health writes were still pending at shutdown");
    }

    #[cfg(unix)]
    if let Some(path) = socket_cleanup_path {
        let _ = std::fs::remove_file(path);
    }

    Ok(restarting)
}

#[tokio::main]
pub async fn run_from_env() -> ExitCode {
    let cfg = match parse_args(std::env::args().skip(1)) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("error: {err}\nRun `vapord --help` for usage.");
            return ExitCode::from(2);
        }
    };

    if cfg.show_help {
        print_help();
        return ExitCode::SUCCESS;
    }

    if cfg.show_version {
        println!("vapord {VERSION}");
        return ExitCode::SUCCESS;
    }

    crate::telemetry::init();
    let outcome = run(cfg).await;
    if !matches!(outcome, Ok(true)) {
        crate::update::forget_start();
    }
    match outcome {
        Ok(false) => crate::update::stopped_by_signal(),
        Ok(true) => crate::update::restart_process(),
        Err(err) => {
            eprintln!("vapord: {err}");
            ExitCode::FAILURE
        }
    }
}
