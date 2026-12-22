// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Background update checks and restarting into an installed release.
//!
//! Every 12 to 24 hours (the first check a few minutes after start) the daemon asks
//! whether a newer release is out, unless an opt-out says not to. In `auto` mode it
//! installs a verified release beside the running one; in `notify` mode it only records
//! it for the command line to mention. Nothing here runs before the daemon serves, and a
//! check that fails waits for the next one.
//!
//! Whoever installs a release (this loop, `vapor update`, or the installer), the daemon
//! notices that its command now leads to another program and reports it as
//! `updatePending` in `GET /v2/meta`. It restarts into it once no session has been
//! running for a minute, never while one is.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::{Notify, watch};
use vapor_update::version::Version;

use crate::state::DaemonState;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TICK: Duration = Duration::from_secs(15);
const IDLE_BEFORE_RESTART: Duration = Duration::from_secs(60);
/// The exit status that tells launchd (`KeepAlive` on a failed exit) and systemd
/// (`RestartForceExitStatus`) to start the daemon again: `EX_TEMPFAIL`.
pub const RESTART_EXIT: u8 = 75;

/// The command the daemon was started as, and the program it led to then.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Started {
    command: PathBuf,
    program: PathBuf,
    stamp: Option<(u64, SystemTime)>,
}

static STARTED: Mutex<Option<Started>> = Mutex::new(None);
static PENDING: Mutex<Option<String>> = Mutex::new(None);

fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

/// The installed release this daemon will restart into, if it differs from the one
/// running.
pub fn pending() -> Option<String> {
    PENDING.lock().ok()?.clone()
}

/// Sessions the daemon knows are running: live session records, or held leases when
/// there are more of those.
pub async fn live_sessions(state: &DaemonState) -> u32 {
    let tasks = state.count_tasks(|t| {
        use vapor_proto::TaskState::*;
        matches!(t.state, Launching | Working | Waiting | Idle)
    });
    let leases = state.snapshot().await.leases.len();
    u32::try_from(tasks.max(leases)).unwrap_or(u32::MAX)
}

/// Work the daemon itself is doing: trigger runs and landings in progress.
pub fn running_jobs(state: &DaemonState) -> u32 {
    let jobs = state.triggers().runs.running() + state.landing_notes().in_progress();
    u32::try_from(jobs).unwrap_or(u32::MAX)
}

/// The marker this daemon left in its release folder, so no update removes the folder
/// while it runs.
static MARKER: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Removes this daemon's release-folder marker; called when it exits or restarts.
pub fn forget_start() {
    if let Some(marker) = MARKER.lock().ok().and_then(|mut m| m.take()) {
        let _ = std::fs::remove_file(marker);
    }
}

/// Remembers the command this daemon runs as, when it is an installed release: the
/// installer's link or file, never a build folder. Returns whether it is one.
fn remember_start(ctx: Option<&vapor_update::Context>) -> bool {
    if cfg!(debug_assertions) {
        return false;
    }
    let Some(ctx) = ctx else {
        return false;
    };
    let command = std::env::args_os()
        .next()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::current_exe().ok());
    let Some(command) = command else {
        return false;
    };
    let Ok(program) = vapor_os::update::running_program().and_then(std::fs::canonicalize) else {
        return false;
    };
    let versions = std::fs::canonicalize(ctx.layout.versions_dir())
        .unwrap_or_else(|_| ctx.layout.versions_dir());
    let installed =
        program.starts_with(&versions) || command.parent() == Some(ctx.layout.bin_dir.as_path());
    if !installed {
        return false;
    }
    if let Some(marker) = ctx.layout.mark_running(&program, VERSION)
        && let Ok(mut slot) = MARKER.lock()
    {
        *slot = Some(marker);
    }
    let started = Started {
        stamp: stamp(&program),
        command,
        program,
    };
    if let Ok(mut slot) = STARTED.lock() {
        *slot = Some(started);
    }
    true
}

/// The version the daemon's command leads to now, when that is another program.
async fn detect_pending(versions_dir: &Path) -> Option<String> {
    let started = STARTED.lock().ok()?.clone()?;
    let program = std::fs::canonicalize(&started.command).ok()?;
    let versions_dir =
        std::fs::canonicalize(versions_dir).unwrap_or_else(|_| versions_dir.to_path_buf());
    if program == started.program && stamp(&program) == started.stamp {
        return None;
    }
    let version = match program
        .strip_prefix(&versions_dir)
        .ok()
        .and_then(|rest| rest.iter().next())
        .and_then(|v| Version::parse(v.to_str()?))
    {
        Some(v) => v,
        None => {
            let out = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::process::Command::new(&started.command)
                    .arg("--version")
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .ok()?
            .ok()?;
            let text = String::from_utf8(out.stdout).ok()?;
            Version::parse(text.split_whitespace().nth(1)?)?
        }
    };
    (version.to_string() != VERSION).then(|| version.to_string())
}

/// Records a background check and any switch it made in usage telemetry.
fn record(done: &vapor_update::Background) {
    use vapor_telemetry::{UpdateCheckResult, UpdateMethod};
    use vapor_update::CheckOutcome;
    if let Some(outcome) = done.checked {
        vapor_telemetry::update_checked(match outcome {
            CheckOutcome::Current => UpdateCheckResult::Current,
            CheckOutcome::Available => UpdateCheckResult::Available,
            CheckOutcome::Blocked => UpdateCheckResult::Blocked,
            CheckOutcome::Error => UpdateCheckResult::Error,
        });
    }
    if let Some(switch) = &done.switched {
        let method = if switch.rollback {
            UpdateMethod::Rollback
        } else {
            UpdateMethod::Auto
        };
        vapor_telemetry::update_applied(&switch.from.to_string(), &switch.to.to_string(), method);
    }
}

/// A small spread from the clock and process id, so machines do not check in step.
fn jitter(range_secs: u64) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let mixed = nanos ^ (u64::from(std::process::id()) << 13);
    Duration::from_secs(mixed % range_secs.max(1))
}

/// Starts the check and restart loop. `restart` is notified once the daemon should
/// restart into an installed release.
pub fn spawn(
    state: DaemonState,
    restart: std::sync::Arc<Notify>,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    crate::spawn_background(async move {
        let ctx = vapor_update::Context::discover(VERSION).ok();
        let installed = remember_start(ctx.as_ref());
        let mut next_check = Instant::now() + Duration::from_secs(120) + jitter(480);
        let mut idle_since: Option<Instant> = None;
        let mut ticker = tokio::time::interval(TICK);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.changed() => return,
            }
            if let Some(ctx) = ctx.as_ref().filter(|c| c.settings.background_checks())
                && Instant::now() >= next_check
            {
                next_check = Instant::now() + Duration::from_secs(12 * 3600) + jitter(12 * 3600);
                let ctx = ctx.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    let curl = vapor_update::fetch::Curl::new(VERSION);
                    vapor_update::background_check(&ctx, &curl, vapor_update::keys::RELEASE_KEYS)
                })
                .await;
                if let Ok(done) = outcome {
                    record(&done);
                    if let Some(line) = done.line {
                        eprintln!("vapord: {line}");
                    }
                }
            }
            if !installed {
                continue;
            }
            let Some(ctx) = ctx.as_ref() else { continue };
            let found = detect_pending(&ctx.layout.versions_dir()).await;
            if let Ok(mut slot) = PENDING.lock() {
                *slot = found.clone();
            }
            if found.is_none() {
                idle_since = None;
                continue;
            }
            if live_sessions(&state).await > 0 || running_jobs(&state) > 0 {
                idle_since = None;
                continue;
            }
            let since = *idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= IDLE_BEFORE_RESTART {
                eprintln!(
                    "vapord: no session is running; restarting into {}",
                    found.unwrap_or_default()
                );
                restart.notify_one();
                return;
            }
        }
    })
}

/// Set by the launchd property list and systemd unit `vapor daemon install` writes, so
/// the daemon knows a supervisor restarts it.
pub const SUPERVISOR_ENV: &str = "VAPOR_SUPERVISOR";

/// The variable launchd sets to a job's label, in the job and in every program it starts.
const LAUNCHD_JOB_ENV: &str = "XPC_SERVICE_NAME";

/// The variable systemd sets to the process id of a unit's main process.
const SYSTEMD_MAIN_ENV: &str = "SYSTEMD_EXEC_PID";

/// Whether a service manager runs this process as the daemon's own job. That manager
/// then decides what follows the exit.
///
/// A program the daemon starts inherits the daemon's environment. Each rule therefore
/// also checks that this process is the job:
/// - launchd is the parent, and either the property list names it in [`SUPERVISOR_ENV`]
///   or launchd gave the process the Vapor job label. The label covers a launch agent
///   installed before the property list set the variable.
/// - systemd is named in [`SUPERVISOR_ENV`], and [`SYSTEMD_MAIN_ENV`] is this process.
///   A systemd that does not set the second variable is taken at its word.
fn supervised(var: impl Fn(&str) -> Option<String>, pid: u32, parent: Option<u32>) -> bool {
    let named = var(SUPERVISOR_ENV);
    let launchd = parent == Some(1)
        && (named.as_deref() == Some("launchd")
            || var(LAUNCHD_JOB_ENV).as_deref() == Some(vapor_os::service::LAUNCH_AGENT_LABEL));
    let systemd = named.as_deref() == Some("systemd")
        && var(SYSTEMD_MAIN_ENV).is_none_or(|main| main == pid.to_string());
    launchd || systemd
}

/// Whether a service manager runs this process as the daemon's own job.
fn under_service() -> bool {
    let pid = std::process::id();
    supervised(
        |key| std::env::var(key).ok(),
        pid,
        vapor_os::peer::parent_pid(pid),
    )
}

/// The exit status after a stop signal: [`RESTART_EXIT`] under a service manager, and
/// success for a daemon started by hand.
///
/// `vapor daemon stop`, `launchctl bootout`, and `systemctl stop` keep the service down
/// whatever the status. A signal from anywhere else (a `pkill` whose pattern matched the
/// daemon, or `kill` with its process id) ends this process and leaves the service
/// loaded. With status 0 the service would stay down until someone started it.
fn stop_status(supervised: bool) -> u8 {
    if supervised { RESTART_EXIT } else { 0 }
}

/// Ends this daemon after a stop signal, with the status from [`stop_status`].
pub fn stopped_by_signal() -> ExitCode {
    ExitCode::from(stop_status(under_service()))
}

/// Ends this daemon so the new release starts: under the launchd or systemd service
/// `vapor daemon install` writes, by exiting with [`RESTART_EXIT`], which both restart;
/// otherwise by replacing this process with the command it was started as, with the
/// same arguments.
pub fn restart_process() -> ExitCode {
    forget_start();
    if under_service() {
        return ExitCode::from(RESTART_EXIT);
    }
    let command = STARTED
        .lock()
        .ok()
        .and_then(|s| s.clone())
        .map(|s| s.command);
    if let Some(command) = command {
        let err = vapor_os::update::exec(
            std::process::Command::new(command).args(std::env::args_os().skip(1)),
        );
        eprintln!("vapord: could not start the installed release: {err}");
    }
    ExitCode::from(RESTART_EXIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exit status after a stop signal for process 4321 with these variables and
    /// this parent.
    fn status(pairs: &[(&str, &str)], parent: Option<u32>) -> u8 {
        let var = |key: &str| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.to_string())
        };
        stop_status(supervised(var, 4321, parent))
    }

    /// A stop signal that reaches a daemon under its service ends it with the status
    /// the service restarts on. A daemon started by hand ends with success, and so does
    /// a daemon started by a program that inherited the service's environment.
    #[test]
    fn a_stop_signal_under_a_service_asks_for_a_restart() {
        let job = [(LAUNCHD_JOB_ENV, vapor_os::service::LAUNCH_AGENT_LABEL)];
        let launchd = [(SUPERVISOR_ENV, "launchd")];
        let systemd = [(SUPERVISOR_ENV, "systemd")];

        assert_eq!(status(&[], Some(1)), 0);
        assert_eq!(status(&[(SUPERVISOR_ENV, "tmux")], Some(1)), 0);

        // launchd: named by the property list, or by the label on an earlier install.
        assert_eq!(status(&launchd, Some(1)), RESTART_EXIT);
        assert_eq!(status(&job, Some(1)), RESTART_EXIT);
        // A program the job started inherits both variables and has another parent.
        assert_eq!(status(&launchd, Some(77)), 0);
        assert_eq!(status(&job, Some(77)), 0);
        assert_eq!(status(&job, None), 0);
        let app = [(LAUNCHD_JOB_ENV, "application.example")];
        assert_eq!(status(&app, Some(1)), 0);

        // systemd: the unit's main process, or a systemd that does not say which it is.
        assert_eq!(status(&systemd, Some(77)), RESTART_EXIT);
        let main = [systemd[0], (SYSTEMD_MAIN_ENV, "4321")];
        assert_eq!(status(&main, Some(77)), RESTART_EXIT);
        let child = [systemd[0], (SYSTEMD_MAIN_ENV, "77")];
        assert_eq!(status(&child, Some(77)), 0);
    }

    #[test]
    fn jitter_stays_in_range() {
        for range in [1, 60, 12 * 3600] {
            assert!(jitter(range) < Duration::from_secs(range));
        }
        assert_eq!(jitter(0), Duration::ZERO);
    }

    #[tokio::test]
    async fn a_command_leading_to_another_release_is_pending() {
        let root = std::env::temp_dir().join(format!("vapord-pending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let versions = root.join("versions");
        for v in ["0.0.1", "99.0.0"] {
            std::fs::create_dir_all(versions.join(v)).unwrap();
            std::fs::write(versions.join(v).join("vapord"), v).unwrap();
        }
        let current = root.join("current");
        vapor_os::update::replace_with_symlink(Path::new("versions/0.0.1"), &current).unwrap();
        let command = current.join("vapord");
        let program = std::fs::canonicalize(&command).unwrap();
        *STARTED.lock().unwrap() = Some(Started {
            stamp: stamp(&program),
            command,
            program,
        });
        assert_eq!(detect_pending(&versions).await, None);
        vapor_os::update::replace_with_symlink(Path::new("versions/99.0.0"), &current).unwrap();
        assert_eq!(detect_pending(&versions).await.as_deref(), Some("99.0.0"));
        *STARTED.lock().unwrap() = None;
        std::fs::remove_dir_all(&root).unwrap();
    }
}
