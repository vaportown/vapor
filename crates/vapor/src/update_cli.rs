// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `vapor update` (also `vapor self-update`): checks for a newer release, verifies its
//! signed manifest and archive, installs it beside the current one, and switches to it.
//! Copies installed by a package manager are told the command that updates them.

use std::io::{IsTerminal, Write};
use std::time::Duration;
use vapor_telemetry::{UpdateCheckResult, UpdateMethod};

use vapor_update::check::{self, Decision};
use vapor_update::fetch::Curl;
use vapor_update::install::InstallMethod;
use vapor_update::settings::Channel;
use vapor_update::state::UpdateState;
use vapor_update::version::Version;
use vapor_update::{Context, Updater, keys};

use crate::client::VaporClient;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const USAGE: &str = "usage: vapor update [--check] [--channel stable|beta] [--version X] [--yes]\n       vapor update --rollback";

#[derive(Debug, Default, PartialEq, Eq)]
struct Options {
    check_only: bool,
    rollback: bool,
    version: Option<Version>,
    channel: Option<Channel>,
    help: bool,
    yes: bool,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--check" => o.check_only = true,
            "--yes" | "-y" => o.yes = true,
            "--rollback" => o.rollback = true,
            "--channel" => {
                let raw = iter.next().ok_or(USAGE)?;
                o.channel = Some(Channel::parse(raw).ok_or("--channel takes stable or beta")?);
            }
            "--version" => {
                let raw = iter.next().ok_or(USAGE)?;
                o.version = Some(
                    Version::parse(raw)
                        .ok_or_else(|| format!("`{raw}` is not a release version"))?,
                );
            }
            "-h" | "--help" => o.help = true,
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    if o.rollback && (o.check_only || o.version.is_some()) {
        return Err(format!("--rollback takes no other option\n{USAGE}"));
    }
    Ok(o)
}

// spec[impl update.install.package-manager]
fn external_update(method: InstallMethod) {
    if method == InstallMethod::Unknown {
        println!("Check how this copy was installed before replacing it.");
    } else {
        println!(
            "When a supported version is available, update with\n  {}",
            method.update_hint()
        );
    }
}

/// Runs `vapor update`.
pub async fn run(args: &[String]) -> Result<i32, String> {
    let opts = parse(args)?;
    if opts.help {
        println!(
            "{USAGE}\n\n  --check      Say whether a newer release is available; install nothing\n  --channel    Follow stable (default) or beta releases\n  --version X  Install release X\n  --yes        Install without asking\n  --rollback   Go back to the newest kept older release"
        );
        return Ok(0);
    }
    let ctx = Context::discover(VERSION)?;
    if ctx.settings.updates_disabled {
        return Err("updates are turned off by VAPOR_DISABLE_UPDATES".into());
    }
    let self_updates = ctx.method == InstallMethod::Script;
    if !self_updates && !opts.check_only {
        println!(
            "This copy of Vapor was installed with {}, so `vapor update` leaves it alone. Update it with:\n  {}",
            ctx.method.as_str(),
            ctx.method.update_hint()
        );
        return Ok(0);
    }
    let channel = opts.channel.unwrap_or(ctx.settings.channel);
    if opts.rollback {
        let blocked = blocked_releases(&ctx, channel).await;
        let (from, to) = blocking(ctx.clone(), move |u| u.rollback(&blocked)).await?;
        record_switch(&from, &to, UpdateMethod::Manual);
        println!("Rolled back from Vapor {from} to {to}.");
        report_daemon(&to).await;
        return Ok(0);
    }
    let installed = ctx.installed();

    if let Some(version) = opts.version {
        if version <= installed {
            return Err(vapor_update::UpdateError::Downgrade {
                installed: installed.to_string(),
                offered: version.to_string(),
            }
            .to_string());
        }
        let blocked = blocked_releases(&ctx, channel).await;
        if blocked.contains(&version) {
            return Err(vapor_update::UpdateError::Blocked(version.to_string()).to_string());
        }
        if opts.check_only {
            if self_updates {
                println!("Vapor {version} would replace {installed}.");
            } else {
                println!("You requested Vapor {version}. Vapor {installed} is installed.");
                external_update(ctx.method);
            }
            return Ok(0);
        }
        confirm(&version, &installed, opts.yes)?;
        let url = check::github_manifest_url(&version);
        let done = blocking(ctx.clone(), move |u| {
            let manifest = u.manifest(&url)?;
            u.install(&manifest, &blocked)
        })
        .await?;
        record_switch(&installed, &done, UpdateMethod::Manual);
        return finish(&ctx, &done).await;
    }

    let checked = blocking(ctx.clone(), move |u| record_check(u.check(channel))).await?;
    if !checked.from_endpoint {
        eprintln!("vapor.town did not answer; read the latest release from GitHub instead.");
    }
    match checked.decision {
        Decision::Current => {
            println!("Vapor {installed} is the newest release.");
            Ok(0)
        }
        Decision::LatestBlocked { version } => {
            println!("Vapor {installed} is the newest release to install; {version} is held back.");
            Ok(0)
        }
        Decision::Waiting { version } => {
            if self_updates {
                println!(
                    "Vapor {version} is rolling out in stages. Run `vapor update --version {version}` to install it early."
                );
            } else {
                println!("Vapor {version} is rolling out in stages.");
                external_update(ctx.method);
            }
            Ok(0)
        }
        Decision::RollBack => {
            println!("Vapor {installed} has been withdrawn.");
            if !self_updates {
                external_update(ctx.method);
                return Ok(0);
            }
            if opts.check_only {
                println!(
                    "Run `vapor update --rollback` to go back to the newest kept older release."
                );
                return Ok(0);
            }
            let blocked = checked.blocked.clone();
            let (from, to) = blocking(ctx.clone(), move |u| u.rollback(&blocked)).await?;
            record_switch(&from, &to, UpdateMethod::Rollback);
            println!("Rolled back from Vapor {from} to {to}.");
            report_daemon(&to).await;
            Ok(0)
        }
        Decision::Available {
            version,
            manifest_url,
            critical,
        } => {
            let note = if critical { " (an important fix)" } else { "" };
            if opts.check_only {
                println!("Vapor {version} is available{note}; {installed} is installed.");
                if self_updates {
                    println!("Run `vapor update` to install it.");
                } else {
                    external_update(ctx.method);
                }
                return Ok(0);
            }
            confirm(&version, &installed, opts.yes)?;
            let blocked = checked.blocked.clone();
            let done = blocking(ctx.clone(), move |u| {
                let manifest = u.manifest(&manifest_url)?;
                u.install(&manifest, &blocked)
            })
            .await?;
            record_switch(&installed, &done, UpdateMethod::Manual);
            finish(&ctx, &done).await
        }
    }
}

/// The releases the check endpoint says are blocked. When it cannot be reached the list
/// is empty and the command says so; every release is still checked against its signed
/// manifest.
async fn blocked_releases(ctx: &Context, channel: vapor_update::settings::Channel) -> Vec<Version> {
    match blocking(ctx.clone(), move |u| record_check(u.check(channel))).await {
        Ok(checked) if checked.from_endpoint => checked.blocked,
        _ => {
            eprintln!("vapor.town did not answer, so its list of withdrawn releases was not read.");
            Vec::new()
        }
    }
}

/// Records a check's outcome in usage telemetry and passes it on.
fn record_check(
    result: Result<vapor_update::Checked, vapor_update::UpdateError>,
) -> Result<vapor_update::Checked, vapor_update::UpdateError> {
    vapor_telemetry::update_checked(telemetry_check(vapor_update::CheckOutcome::of(&result)));
    result
}

/// The telemetry name of a check's outcome.
pub(crate) fn telemetry_check(outcome: vapor_update::CheckOutcome) -> UpdateCheckResult {
    match outcome {
        vapor_update::CheckOutcome::Current => UpdateCheckResult::Current,
        vapor_update::CheckOutcome::Available => UpdateCheckResult::Available,
        vapor_update::CheckOutcome::Blocked => UpdateCheckResult::Blocked,
        vapor_update::CheckOutcome::Error => UpdateCheckResult::Error,
    }
}

fn record_switch(from: &Version, to: &Version, method: UpdateMethod) {
    vapor_telemetry::update_applied(&from.to_string(), &to.to_string(), method);
}

/// Runs `f` with an updater on a blocking thread: downloads and unpacking wait on curl
/// and tar.
async fn blocking<T: Send + 'static>(
    ctx: Context,
    f: impl FnOnce(&Updater<'_>) -> Result<T, vapor_update::UpdateError> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(move || {
        let curl = Curl::new(VERSION);
        let updater = Updater {
            ctx: &ctx,
            fetch: &curl,
            keys: keys::RELEASE_KEYS,
        };
        f(&updater).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn confirm(version: &Version, installed: &Version, yes: bool) -> Result<(), String> {
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        return Err("pass --yes to install without a prompt".into());
    }
    print!("Install Vapor {version} (installed: {installed})? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    if matches!(answer.trim(), "y" | "Y" | "yes") {
        Ok(())
    } else {
        Err("nothing installed".into())
    }
}

async fn finish(ctx: &Context, version: &Version) -> Result<i32, String> {
    let mut state = UpdateState::load(&ctx.state_dir);
    state.available = None;
    state.installed = None;
    state.last_result = Some(format!("installed {version}"));
    let _ = state.save(&ctx.state_dir);
    println!("Installed Vapor {version}. Commands you start from now on run it.");
    report_daemon(version).await;
    Ok(0)
}

/// Says what the running daemon does next: it restarts into the new release once no
/// session is running.
async fn report_daemon(version: &Version) {
    let Some(daemon) = daemon_info().await else {
        return;
    };
    if Version::parse(&daemon.version).as_ref() == Some(version) {
        return;
    }
    match daemon.live_sessions {
        Some(0) => println!(
            "vapord {} restarts into {version} within a few minutes.",
            daemon.version
        ),
        Some(live) => println!(
            "vapord {} keeps running while {live} session(s) are open, then restarts into {version}. Run `vapor daemon restart` to restart it sooner.",
            daemon.version
        ),
        None => println!(
            "vapord {} predates self-update. Run `vapor daemon restart` to start {version}.",
            daemon.version
        ),
    }
}

/// What the running daemon says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DaemonInfo {
    pub version: String,
    /// `None` for a daemon older than self-update.
    pub live_sessions: Option<u32>,
    /// Trigger runs and landings the daemon has in progress; `None` for an older daemon.
    pub running_jobs: Option<u32>,
    pub update_pending: Option<String>,
}

/// `GET /v2/meta` from the configured daemon; for a daemon that predates it (404), the
/// version from `GET /v1/health`. `None` when the daemon cannot be reached.
pub(crate) async fn daemon_info() -> Option<DaemonInfo> {
    let client = VaporClient::from_env().ok()?;
    let endpoint = client.endpoint()?.clone();
    let response = crate::client::http_request_async_with_auth(
        &endpoint,
        "GET",
        "/v2/meta",
        None,
        client.bearer_token(),
        Duration::from_secs(2),
        Duration::from_secs(5),
    )
    .await
    .ok()?;
    if (200..300).contains(&response.status)
        && let Ok(meta) = serde_json::from_slice::<vapor_events::Meta>(&response.body)
        && let Some(version) = meta.version
    {
        return Some(DaemonInfo {
            version,
            live_sessions: meta.live_sessions,
            running_jobs: meta.running_jobs,
            update_pending: meta.update_pending.flatten().map(|p| p.version),
        });
    }
    let health = client.health_info().await.ok()??;
    Some(DaemonInfo {
        version: health.version,
        live_sessions: None,
        running_jobs: None,
        update_pending: None,
    })
}

/// Whether a session in `state` is still running.
pub(crate) fn is_live(state: vapor_proto::TaskState) -> bool {
    use vapor_proto::TaskState::*;
    matches!(state, Launching | Working | Waiting | Idle)
}

/// A session can start a sibling helper long after the next update. Keep its
/// release until the wrapper exits. Pruning clears markers left by a crash.
pub(crate) fn hold_release() -> Option<tempfile::TempPath> {
    let program = vapor_os::update::running_program().ok()?;
    let layout = Context::discover(VERSION).ok()?.layout;
    let marker = layout.mark_running(&program, VERSION)?;
    tempfile::TempPath::try_from_path(marker).ok()
}

/// Removes the marker [`hold_release`] left for this process, before the process runs
/// another release in its place.
pub(crate) fn forget_release() {
    let (Ok(program), Ok(ctx)) = (
        vapor_os::update::running_program(),
        Context::discover(VERSION),
    ) else {
        return;
    };
    if let Some(folder) = vapor_os::update::release_program(&ctx.layout.versions_dir(), &program)
        .as_deref()
        .and_then(std::path::Path::parent)
    {
        let _ = std::fs::remove_file(folder.join(format!(".running.{}", std::process::id())));
    }
}

/// At most once a day, one line on an interactive terminal about a release the
/// background check found or installed. Reads only local files.
pub fn daily_notice() {
    if !std::io::stderr().is_terminal() {
        return;
    }
    let Ok(ctx) = Context::discover(VERSION) else {
        return;
    };
    if ctx.settings.updates_disabled {
        return;
    }
    let mut state = UpdateState::load(&ctx.state_dir);
    let today = vapor_update::now_secs() / 86_400;
    if state.last_notice_day == today {
        return;
    }
    let installed = ctx.installed();
    let newer = |v: &Option<String>| {
        v.as_deref()
            .and_then(Version::parse)
            .filter(|v| v > &ctx.running || v > &installed)
    };
    let line = if let Some(v) = newer(&state.available).filter(|v| v > &installed) {
        if ctx.method == InstallMethod::Script {
            format!("Vapor {v} is available. Run `vapor update` to install it.")
        } else {
            format!(
                "Vapor {v} is available. Update with: {}",
                ctx.method.update_hint()
            )
        }
    } else if let Some(v) = state.installed.as_deref().and_then(Version::parse) {
        state.installed = None;
        format!(
            "Vapor {v} was installed in the background; vapord restarts into it when no session is running."
        )
    } else {
        return;
    };
    eprintln!("{line}");
    state.last_notice_day = today;
    let _ = state.save(&ctx.state_dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_every_update_option() {
        let o = parse(&args(&[
            "--check",
            "--channel",
            "beta",
            "--version",
            "v0.8.0",
            "-y",
        ]))
        .unwrap();
        assert!(o.check_only && o.yes);
        assert_eq!(o.channel, Some(Channel::Beta));
        assert_eq!(o.version, Version::parse("0.8.0"));
        assert!(parse(&args(&["--rollback"])).unwrap().rollback);
        assert!(parse(&args(&["--channel", "nightly"])).is_err());
        assert!(parse(&args(&["--version", "latest"])).is_err());
        assert!(parse(&args(&["--rollback", "--check"])).is_err());
        assert!(parse(&args(&["--bogus"])).is_err());
        assert!(parse(&args(&["--version"])).is_err());
    }
}
