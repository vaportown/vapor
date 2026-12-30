// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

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
//! `updatePending` in `GET /v2/meta`. It restarts into it as soon as no mission's manager
//! thinks and no landing is being advanced. Sessions don't hold it up: their wrappers keep
//! them going, and find the next daemon.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::{Notify, watch};
use vapor_proto::home::Update;
use vapor_store::locks::Mutex;
use vapor_update::install::InstallMethod;
use vapor_update::version::Version;

use crate::state::DaemonState;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TICK: Duration = Duration::from_secs(15);
/// The exit status that tells launchd (`KeepAlive` on a failed exit) and systemd
/// (`RestartForceExitStatus`) to start the daemon again: `EX_TEMPFAIL`. An update doesn't
/// need them: see [`restart_process`].
pub const RESTART_EXIT: u8 = 75;

/// The command the daemon was started as, and the program it led to then.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Started {
    command: PathBuf,
    program: PathBuf,
    stamp: Option<vapor_os::process::ProgramVersion>,
}

static STARTED: Mutex<Option<Started>> = Mutex::new(None);
static PENDING: Mutex<Option<String>> = Mutex::new(None);

fn stamp(path: &Path) -> Option<vapor_os::process::ProgramVersion> {
    vapor_os::process::program_version(&path.metadata().ok()?)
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

/// Work that a restart would cut short: turns of managers, which take ten minutes at most,
/// and landings that are being advanced.
pub fn running_jobs(state: &DaemonState) -> u32 {
    let jobs = crate::missions::turns(state) + state.landing_notes().in_progress();
    u32::try_from(jobs).unwrap_or(u32::MAX)
}

/// Decides when the daemon restarts into a release that is installed.
#[derive(Default)]
struct Wait {
    quiet: bool,
}

impl Wait {
    /// Asked at every tick. From the first yes to `pending` on, no other manager begins to
    /// think, or an update could wait forever. One may have begun at that moment, so the
    /// daemon has to be quiet at two ticks in a row.
    fn over(&mut self, state: &DaemonState, pending: bool) -> bool {
        crate::missions::hold(state, pending);
        let quiet = pending && running_jobs(state) == 0;
        std::mem::replace(&mut self.quiet, quiet) && quiet
    }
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

// Sparkle updates this whole directory. The service follows its command
// through the same quiet restart as an installer-managed update.
fn app_runtime(program: &Path) -> bool {
    program.ends_with("vapord") && vapor_os::paths::app_helpers(program).is_some()
}

/// Remembers the command this daemon runs as, so that it can start it again. Returns whether
/// it is an installed release, whose updates it follows: the installer's link or file, never
/// a build folder.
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
    let installed = app_runtime(&program)
        || program.starts_with(&versions)
        || command.parent() == Some(ctx.layout.bin_dir.as_path());
    if installed
        && let Some(marker) = ctx.layout.mark_running(&program, VERSION)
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
    installed
}

/// Whether this daemon knows the command that [`restart_process`] starts.
pub(crate) fn restarts_in_place() -> bool {
    STARTED.lock().is_ok_and(|started| started.is_some())
}

/// The version the daemon's command leads to now, when that is another program.
async fn detect_pending(versions_dir: &Path) -> Option<String> {
    let started = STARTED.lock().ok()?.clone()?;
    let program = std::fs::canonicalize(&started.command).ok()?;
    let versions_dir =
        std::fs::canonicalize(versions_dir).unwrap_or_else(|_| versions_dir.to_path_buf());
    let current = stamp(&program)?;
    if program == started.program && Some(current) == started.stamp {
        return None;
    }
    let version = match program
        .strip_prefix(&versions_dir)
        .ok()
        .and_then(|rest| rest.iter().next())
        .and_then(|v| Version::parse(v.to_str()?))
    {
        // [screen.restart] The installer gives even a rebuild of this version
        // a new folder. A change to the same file's timestamp isn't a build.
        Some(v) if program.parent() != started.program.parent() => {
            return Some(v.to_string());
        }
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
    (app_runtime(&program) || version.to_string() != VERSION).then(|| version.to_string())
}

/// Only the active release can confirm its switch. The copy inside the Mac
/// app, a source build, or an older daemon may have the same version.
fn running_release(data: &Path, program: &Path) -> Option<String> {
    let program = vapor_os::update::release_program(&data.join("versions"), program)?;
    let current = data.join("current").canonicalize().ok()?;
    if program.parent()? != current {
        return None;
    }
    current.file_name()?.to_str().map(str::to_owned)
}

pub(crate) fn daemon_ready() {
    if let Some(recorder) = vapor_telemetry::global()
        && let Some(folders) = vapor_os::paths::Folders::current()
        && let Ok(program) = vapor_os::update::running_program()
        && let Some(release) = running_release(&folders.data, &program)
    {
        recorder.update_ready(&release);
    }
}

/// Switches are recorded under the installation lock by the updater.
fn record(done: &vapor_update::Background) {
    use vapor_telemetry::UpdateCheckResult;
    use vapor_update::CheckOutcome;
    if let Some(outcome) = done.checked {
        vapor_telemetry::update_checked(match outcome {
            CheckOutcome::Current => UpdateCheckResult::Current,
            CheckOutcome::Available => UpdateCheckResult::Available,
            CheckOutcome::Blocked => UpdateCheckResult::Blocked,
            CheckOutcome::Error => UpdateCheckResult::Error,
        });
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

// [screen.restart] Installing and restarting can be minutes apart. Only the
// program on disk can tell us when the service is ready to switch.
fn notice(
    available: Option<&Version>,
    pending: Option<&str>,
    method: InstallMethod,
    plain: bool,
) -> Update {
    if let Some(version) = pending {
        return Update::Installed {
            version: version.into(),
        };
    }
    let Some(version) = available else {
        return Update::Quiet;
    };
    let command = if method == InstallMethod::Script && plain {
        "Run the Vapor installer again."
    } else {
        method.update_hint()
    };
    Update::Available {
        version: version.to_string(),
        command: command.into(),
    }
}

/// Starts the check and restart loop. `restart` is notified once the daemon should
/// restart into an installed release.
pub fn spawn(
    state: DaemonState,
    restart: std::sync::Arc<Notify>,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    crate::spawn_background(async move {
        let mut ctx = vapor_update::Context::discover(VERSION).ok();
        let installed = remember_start(ctx.as_ref());
        let bundled = STARTED
            .lock()
            .ok()
            .is_some_and(|s| s.as_ref().is_some_and(|s| app_runtime(&s.program)));
        let mut next_check = Instant::now() + Duration::from_secs(120) + jitter(480);
        let mut wait = Wait::default();
        let mut available = None;
        let mut ticker = tokio::time::interval(TICK);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.changed() => return,
            }
            // [update.signed] A service can outlive many changes to config.toml.
            // Check on a change of channel or mode, including a return from off.
            if !bundled
                && let Some(ctx) = ctx.as_mut()
                && !ctx.settings.updates_disabled
                && !ctx.settings.background_disabled
                && let Ok(changed) = ctx.refresh_settings()
                && ctx.settings.background_checks()
                && (changed || Instant::now() >= next_check)
            {
                next_check = Instant::now() + Duration::from_secs(12 * 3600) + jitter(12 * 3600);
                let checking = ctx.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    let curl = vapor_update::fetch::Curl::new(VERSION);
                    vapor_update::background_check(
                        &checking,
                        &curl,
                        vapor_update::keys::RELEASE_KEYS,
                    )
                })
                .await;
                available = None;
                if let Ok(done) = outcome {
                    record(&done);
                    available = done.available;
                    if let Some(line) = done.line {
                        eprintln!("vapord: {line}");
                    }
                }
            }
            let Some(ctx) = ctx.as_ref() else { continue };
            let found = if installed {
                detect_pending(&ctx.layout.versions_dir()).await
            } else {
                None
            };
            if found.is_some() || !ctx.settings.background_checks() {
                available = None;
            }
            state.home_signal().show_update(notice(
                available.as_ref(),
                found.as_deref(),
                ctx.method,
                ctx.plain,
            ));
            if !installed {
                continue;
            }
            if let Ok(mut slot) = PENDING.lock() {
                *slot = found.clone();
            }
            if wait.over(&state, found.is_some()) {
                eprintln!("vapord: restarting into {}", found.unwrap_or_default());
                restart.notify_one();
                return;
            }
        }
    })
}

/// The programs that start the daemon again when it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceManager {
    Launchd,
    Systemd,
}

/// Set by the launchd property list and systemd unit `vapor daemon install` writes, so
/// the daemon knows a supervisor restarts it.
pub const SUPERVISOR_ENV: &str = "VAPOR_SUPERVISOR";

/// The variable launchd sets to a job's label, in the job and in every program it starts.
const LAUNCHD_JOB_ENV: &str = "XPC_SERVICE_NAME";

/// The variable systemd sets to the process id of a unit's main process.
pub(crate) const SYSTEMD_MAIN_ENV: &str = "SYSTEMD_EXEC_PID";

/// The service manager that runs this process as the daemon's own job. It then decides
/// what follows the exit.
///
/// A program the daemon starts inherits the daemon's environment. Each rule therefore
/// also checks that this process is the job:
/// - launchd is the parent, and either the property list names it in [`SUPERVISOR_ENV`]
///   or launchd gave the process the Vapor job label. The label covers a launch agent
///   installed before the property list set the variable.
/// - systemd is named in [`SUPERVISOR_ENV`], and [`SYSTEMD_MAIN_ENV`] is this process.
///   A systemd that does not set the second variable is taken at its word.
fn supervisor(
    var: impl Fn(&str) -> Option<String>,
    pid: u32,
    parent: Option<u32>,
) -> Option<ServiceManager> {
    let named = var(SUPERVISOR_ENV);
    let launchd = parent == Some(1)
        && (named.as_deref() == Some("launchd")
            || var(LAUNCHD_JOB_ENV).as_deref() == Some(vapor_os::service::LAUNCH_AGENT_LABEL));
    let systemd = named.as_deref() == Some("systemd")
        && var(SYSTEMD_MAIN_ENV).is_none_or(|main| main == pid.to_string());
    if launchd {
        Some(ServiceManager::Launchd)
    } else {
        systemd.then_some(ServiceManager::Systemd)
    }
}

fn service_manager() -> Option<ServiceManager> {
    let pid = std::process::id();
    supervisor(
        |key| std::env::var(key).ok(),
        pid,
        vapor_os::peer::parent_pid(pid),
    )
}

/// Whether a service manager runs this process as the daemon's own job.
pub(crate) fn under_service() -> bool {
    service_manager().is_some()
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

/// From here on, a stop signal ends this daemon at once, with the status from [`stop_status`].
/// Nobody reads the signals any more, and whoever stops the daemon doesn't want the next one.
pub(crate) fn end_when_stopped() {
    vapor_os::process::end_when_stopped(stop_status(under_service()));
}

/// Starts the installed release in the place of this process: the command the daemon was
/// started as, with the same arguments. For launchd and systemd the service goes on, so they
/// have nothing to start. After an update launchd would refuse to: it holds a rule that names
/// the program of the last release, ends the first start of the next one, and tries again ten
/// seconds later. This returns only when that fails. [`RESTART_EXIT`] then asks them for it.
pub fn restart_process() -> ExitCode {
    forget_start();
    let command = STARTED
        .lock()
        .ok()
        .and_then(|s| s.clone())
        .map(|s| s.command);
    if let Some(command) = command {
        // When a daemon ends, launchd ends its helpers, and systemd lets them go on.
        let end_helpers = service_manager() == Some(ServiceManager::Launchd);
        let err = vapor_os::update::start_over(
            std::process::Command::new(command).args(std::env::args_os().skip(1)),
            end_helpers,
        );
        eprintln!("vapord: could not start the installed release: {err}");
    }
    ExitCode::from(RESTART_EXIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The service manager of process 4321 with these variables and this parent.
    fn manager(pairs: &[(&str, &str)], parent: Option<u32>) -> Option<ServiceManager> {
        let var = |key: &str| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| value.to_string())
        };
        supervisor(var, 4321, parent)
    }

    /// A stop signal that reaches a daemon under its service ends it with the status
    /// the service restarts on. A daemon started by hand ends with success, and so does
    /// a daemon started by a program that inherited the service's environment.
    #[test]
    fn a_stop_signal_under_a_service_asks_for_a_restart() {
        use ServiceManager::{Launchd, Systemd};
        assert_eq!((stop_status(true), stop_status(false)), (RESTART_EXIT, 0));
        let job = [(LAUNCHD_JOB_ENV, vapor_os::service::LAUNCH_AGENT_LABEL)];
        let launchd = [(SUPERVISOR_ENV, "launchd")];
        let systemd = [(SUPERVISOR_ENV, "systemd")];

        assert_eq!(manager(&[], Some(1)), None);
        assert_eq!(manager(&[(SUPERVISOR_ENV, "tmux")], Some(1)), None);

        // launchd: named by the property list, or by the label on an earlier install.
        assert_eq!(manager(&launchd, Some(1)), Some(Launchd));
        assert_eq!(manager(&job, Some(1)), Some(Launchd));
        // A program the job started inherits both variables and has another parent.
        assert_eq!(manager(&launchd, Some(77)), None);
        assert_eq!(manager(&job, Some(77)), None);
        assert_eq!(manager(&job, None), None);
        let app = [(LAUNCHD_JOB_ENV, "application.example")];
        assert_eq!(manager(&app, Some(1)), None);

        // systemd: the unit's main process, or a systemd that does not say which it is.
        assert_eq!(manager(&systemd, Some(77)), Some(Systemd));
        let main = [systemd[0], (SYSTEMD_MAIN_ENV, "4321")];
        assert_eq!(manager(&main, Some(77)), Some(Systemd));
        let child = [systemd[0], (SYSTEMD_MAIN_ENV, "77")];
        assert_eq!(manager(&child, Some(77)), None);
    }

    // [screen.restart]
    /// launchd refuses the first start of another release and tries again ten seconds later.
    /// The service therefore doesn't end between two releases.
    #[test]
    #[ignore = "after the timed run: re-runs this binary as a child (scripts/long-tests.sh)"]
    fn the_next_release_starts_in_the_place_of_the_service() {
        const NEXT: &str = "VAPORD_TEST_NEXT_RELEASE";
        const NAME: &str = "update::tests::the_next_release_starts_in_the_place_of_the_service";
        if let Some(command) = std::env::var_os(NEXT).map(PathBuf::from) {
            assert!(under_service() && !restarts_in_place());
            *STARTED.lock().unwrap() = Some(Started {
                program: command.clone(),
                command,
                stamp: None,
            });
            assert!(restarts_in_place());
            assert_eq!(restart_process(), ExitCode::from(RESTART_EXIT));
            std::process::exit(RESTART_EXIT.into());
        }
        let folder = tempfile::tempdir().unwrap();
        let next = folder.path().join("vapord");
        let old = |script: &str| {
            vapor_test_support::write_executable(&next, script, 0o755);
            let old = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--include-ignored", "--nocapture"])
                .env(NEXT, &next)
                .env(SUPERVISOR_ENV, "systemd")
                .env_remove(SYSTEMD_MAIN_ENV)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let pid = old.id();
            let ended = old.wait_with_output().unwrap();
            let said = [ended.stdout, ended.stderr].concat();
            let said = String::from_utf8_lossy(&said).into_owned();
            (pid, ended.status.code(), said)
        };
        let (pid, code, said) = old("#!/bin/sh\necho \"next: $$ $*\"\n");
        assert_eq!(code, Some(0), "{said}");
        assert!(
            said.contains(&format!("next: {pid} --exact {NAME}")),
            "{said}"
        );
        // The service manager starts one that can't be started like this.
        let (_, code, said) = old("#!/nowhere/sh\n");
        assert_eq!(code, Some(i32::from(RESTART_EXIT)), "{said}");
        assert!(
            said.contains("could not start the installed release"),
            "{said}"
        );
    }

    /// A session doesn't hold up an update. A manager that thinks does, and no other begins.
    #[tokio::test]
    async fn an_update_waits_for_managers_and_not_for_sessions() {
        let home = tempfile::tempdir().unwrap();
        let state = DaemonState::new(Default::default(), None, None);
        let state = state.with_home_dir(home.path().to_path_buf());
        let works = crate::missions::bench::task("s1");
        state.hold_tasks().upsert(works);
        assert_eq!(live_sessions(&state).await, 1);
        let memory = state.mission_memory();
        let mut wait = Wait::default();

        assert!(!wait.over(&state, false) && !memory.held());
        memory.note(true, 1);
        for _ in 0..3 {
            assert!(!wait.over(&state, true) && memory.held());
        }
        memory.note(true, 0);
        assert!(!wait.over(&state, true));
        assert!(wait.over(&state, true));
        // The release went away again, as after a rollback.
        assert!(!wait.over(&state, false) && !memory.held());
        assert!(!wait.over(&state, true));
    }

    // [screen.restart] One wake per transition, including withdrawal.
    #[test]
    fn a_release_reaches_open_screens_without_polling_or_creating_a_request() {
        let signal = crate::home::Signal::default();
        let mut watch = signal.subscribe();
        let next = Version::parse("1.2.3").unwrap();
        let available = notice(Some(&next), None, InstallMethod::Brew, false);
        assert!(
            matches!(&available, Update::Available { command, .. } if command.starts_with("brew upgrade"))
        );
        signal.show_update(available.clone());
        assert!(watch.has_changed().unwrap());
        watch.borrow_and_update();
        signal.show_update(available);
        assert!(!watch.has_changed().unwrap());
        let pending = notice(Some(&next), Some("1.2.4"), InstallMethod::Script, false);
        assert_eq!(
            pending,
            Update::Installed {
                version: "1.2.4".into()
            }
        );
        signal.show_update(pending);
        assert!(watch.has_changed().unwrap());
        watch.borrow_and_update();
        signal.show_update(notice(None, None, InstallMethod::Script, false));
        assert!(watch.has_changed().unwrap());
    }

    // [screen.restart] Sparkle replaces the app in place, even for a rebuild
    // of the same CLI version. Only the copy inside the app follows it.
    #[test]
    fn only_the_bundled_daemon_follows_the_app() {
        let bundled = Path::new("/Applications/Vapor.app/Contents/Helpers/vapord");
        assert!(app_runtime(bundled));
        assert!(!app_runtime(Path::new("/opt/bin/vapord")));
        assert!(!app_runtime(Path::new("/tmp/Contents/Helpers/vapord")));
        assert!(!app_runtime(&bundled.with_file_name("vapor")));
    }

    /// A manager turn that checked `held() == false` right as `pending` flipped publishes its
    /// turn before the second tick, so two consecutive quiet ticks catch it without restarting.
    #[test]
    fn two_quiet_ticks_catch_a_manager_turn_starting_at_the_first_pending_tick() {
        let state = DaemonState::new(Default::default(), None, None);
        let memory = state.mission_memory();
        let mut wait = Wait::default();

        // Desk::look reads held() == false before Tick 1 flips pending on.
        assert!(!memory.held());
        assert_eq!(running_jobs(&state), 0);

        // Tick 1 sets hold and sees 0 reported jobs, but must wait for a second quiet tick.
        assert!(!wait.over(&state, true));
        assert!(memory.held());

        // Desk::look finishes its synchronous lock block and publishes the started turn.
        memory.note(true, 1);
        assert_eq!(running_jobs(&state), 1);

        // Tick 2 sees the active turn and resets the quiet streak.
        assert!(!wait.over(&state, true));
        assert!(memory.held());

        // Once the turn finishes, two consecutive quiet ticks authorize restart.
        memory.note(true, 0);
        assert_eq!(running_jobs(&state), 0);
        assert!(!wait.over(&state, true));
        assert!(wait.over(&state, true));
    }

    /// Exhaustively checks all 5-step interleavings of `(pending, turns)` against the
    /// two-consecutive-quiet-ticks drain specification.
    #[test]
    fn drain_state_machine_exhaustively_requires_two_consecutive_quiet_ticks() {
        let state = DaemonState::new(Default::default(), None, None);
        let memory = state.mission_memory();
        let inputs: [(bool, usize); 6] = [
            (false, 0),
            (false, 1),
            (false, 2),
            (true, 0),
            (true, 1),
            (true, 2),
        ];

        for code in 0..6usize.pow(5) {
            let mut wait = Wait::default();
            let mut prev_quiet = false;
            let mut rem = code;
            for _ in 0..5 {
                let (pending, turns) = inputs[rem % 6];
                rem /= 6;
                memory.note(turns > 0, turns);
                assert_eq!(running_jobs(&state), turns as u32);
                let restart = wait.over(&state, pending);
                assert_eq!(memory.held(), pending);
                let quiet = pending && turns == 0;
                assert_eq!(restart, prev_quiet && quiet);
                assert!(!restart || (pending && turns == 0 && prev_quiet));
                prev_quiet = quiet;
            }
        }
    }

    // A daemon in a different install or an older build of the same version
    // cannot confirm that the release behind the current link started.
    #[test]
    fn only_the_running_release_can_confirm_an_update() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let first = root.join("versions/1.2.3");
        let rebuilt = root.join("versions/1.2.3+u1");
        for folder in [&first, &rebuilt] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("vapord"), b"fixture").unwrap();
        }
        let program = first.join("vapord");
        assert_eq!(running_release(root, &program), None);
        vapor_os::update::replace_with_symlink(&first, &root.join("current")).unwrap();
        assert_eq!(running_release(root, &program).as_deref(), Some("1.2.3"));
        vapor_os::update::replace_with_symlink(&rebuilt, &root.join("current")).unwrap();
        assert_eq!(running_release(root, &program), None);
        assert_eq!(
            running_release(root, &rebuilt.join("vapord")).as_deref(),
            Some("1.2.3+u1")
        );
        let outside = root.join("bundle");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("vapord"), b"fixture").unwrap();
        vapor_os::update::replace_with_symlink(&outside, &root.join("current")).unwrap();
        assert_eq!(running_release(root, &outside.join("vapord")), None);
    }

    #[test]
    fn jitter_stays_in_range() {
        for range in [1, 60, 12 * 3600] {
            assert!(jitter(range) < Duration::from_secs(range));
        }
        assert_eq!(jitter(0), Duration::ZERO);
    }

    // [screen.restart] Two signed builds can have the same size and mtime.
    #[test]
    fn an_app_update_replacing_a_matching_file_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("vapord");
        let next = dir.path().join("next");
        for file in [&program, &next] {
            vapor_test_support::write_executable(file, "#!/bin/sh\nexit 0\n", 0o755);
            std::fs::File::open(file)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH)
                .unwrap();
        }
        let before = stamp(&program).unwrap();
        std::fs::rename(next, &program).unwrap();
        assert_ne!(stamp(&program).unwrap(), before);
    }

    // [screen.restart]
    #[tokio::test]
    async fn a_command_leading_to_another_release_is_pending() {
        let root = std::env::temp_dir().join(format!("vapord-pending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let versions = root.join("versions");
        let rebuilt = format!("{VERSION}+r2");
        for v in [VERSION, "99.0.0", &rebuilt] {
            std::fs::create_dir_all(versions.join(v)).unwrap();
            vapor_test_support::write_executable(versions.join(v).join("vapord"), v, 0o755);
        }
        let current = root.join("current");
        vapor_os::update::replace_with_symlink(&versions.join(VERSION), &current).unwrap();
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
        vapor_os::update::replace_with_symlink(&versions.join(rebuilt), &current).unwrap();
        assert_eq!(detect_pending(&versions).await.as_deref(), Some(VERSION));
        vapor_os::update::replace_with_symlink(&versions.join(VERSION), &current).unwrap();
        assert_eq!(detect_pending(&versions).await, None);
        vapor_os::update::replace_with_symlink(&versions.join("missing"), &current).unwrap();
        assert_eq!(detect_pending(&versions).await, None);
        *STARTED.lock().unwrap() = None;
        std::fs::remove_dir_all(&root).unwrap();
    }
}
