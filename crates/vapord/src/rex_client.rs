// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Runs the `rex` program for what doesn't go over the open connection in `rex_link`: a look at
//! the pane of a session that was lost, and what the old screen does to a pane.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use vapor_proto::FocusTaskResponse;
use vapor_providers::rex_recovery::View;

/// Default macOS Rex.app helper binary path.
const MACOS_REX_APP_BINARY: &str =
    "/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex";

/// What the daemon asks of the `rex` program. A test puts its own in place.
pub trait RexClient: Send + Sync {
    /// The `rex` program. A stand-in that runs inside a test has none.
    fn program(&self) -> Option<PathBuf> {
        None
    }

    /// What a pane runs for the session `id`: `vapor <client> --task <id>`. The prompt stays in
    /// the session's record, so that no process list shows it. Each `opening` has its own key.
    fn session_command(
        &self,
        program: String,
        id: &str,
        opening: &str,
        client: &str,
    ) -> Vec<String> {
        wrapper(program, id, opening, client, None)
    }

    /// What a pane runs to start `vapor` with these arguments, on this daemon. It gets no
    /// session's ID.
    fn try_vapor_command(&self, args: &[&str]) -> Result<Vec<String>, &'static str> {
        pane_command(sibling().as_deref(), None, args)
    }

    /// The server generation and exact pane must come from one connection.
    fn recovery_view(&self, _block: &str) -> Option<View> {
        None
    }

    /// Makes Rex show a task: its session's tab becomes the active one and its block takes
    /// the focus. Any of the three may be stale or missing (a session started by hand only
    /// knows its block); the answer carries what Rex has now.
    fn focus_block(
        &self,
        _rex_session: &str,
        _rex_window: Option<&str>,
        _rex_block: Option<&str>,
    ) -> Result<FocusTaskResponse, String> {
        Err("Rex cannot select this pane.".into())
    }

    /// Focus exactly one attached pane. Implementations that can only select
    /// a session or window must decline the request.
    fn focus_exact_block(&self, _block: &str) -> Result<FocusTaskResponse, String> {
        Err("Rex cannot select this pane.".into())
    }

    /// PID of the process Rex started for this block, when Rex identifies it.
    /// A shell's PID does not identify a wrapper running inside that shell.
    fn block_root_pid(&self, _session: &str, _block: &str) -> Result<Option<u32>, String> {
        Ok(None)
    }

    /// Closes a block.
    fn close_block(&self, _session_id: &str, _block_id: &str) -> Result<(), String> {
        Ok(())
    }

    /// Whether Rex still has this block. `Ok(None)` when Rex cannot say (not running, or a
    /// client that cannot ask), so a caller never takes silence for a closed pane.
    fn block_exists(&self, _block_id: &str) -> Result<Option<bool>, String> {
        Ok(None)
    }

    /// Presses `key` (Rex key syntax, such as `escape`) in a block.
    fn send_key(&self, _session_id: &str, _block_id: &str, _key: &str) -> Result<(), String> {
        Err("this Rex client cannot send keys".into())
    }
}

/// Runs the `rex` program.
///
/// Rex ships two copies of it that can differ in version: the one its running server was
/// started from (on `PATH` inside Rex) and the one inside the app bundle. vapord passes only
/// flags both understand, and hands a pane its environment through the command line rather than
/// `--env`, which older copies reject and an older server drops without a word.
#[derive(Debug, Clone, Default)]
pub struct CliRexClient {
    explicit_binary: Option<PathBuf>,
    daemon_url: Option<String>,
    query_deadline: Option<QueryDeadline>,
}

/// How long one `rex` query may run before vapord stops it. Rex's own `--timeout=2s`
/// bounds the request, not the process: on a Mac whose cores are all busy, the CLI can
/// take longer than that to start, and a query that never returns would hold whatever
/// waits on it for as long.
const REX_QUERY_DEADLINE: Duration = Duration::from_secs(6);

/// When a query's time is up.
#[derive(Debug, Clone)]
enum QueryDeadline {
    After(Duration),
    /// Once this file exists. A test's fake `rex` writes it when it has started, so the
    /// test does not depend on how long a busy machine takes to start a process.
    #[cfg(test)]
    WhenExists(PathBuf),
}

impl QueryDeadline {
    fn passed(&self, started: Instant) -> bool {
        match self {
            Self::After(limit) => started.elapsed() >= *limit,
            #[cfg(test)]
            Self::WhenExists(path) => path.exists(),
        }
    }
}

const NO_ANSWER: &str = "did not answer in time";

/// Whether a query failed because `rex` ran out of time. Rex may be up and may have
/// acted: this is not Rex saying no, and not Rex being closed.
fn rex_no_answer_error(err: &str) -> bool {
    err.contains(NO_ANSWER) || err.contains("request timed out after")
}

/// Whether `rex` said no server is running. With `--autostart=false` it starts none, so
/// nothing is open in Rex.
fn rex_not_running_error(err: &str) -> bool {
    err.contains("no Rex server is running")
}

/// What `rex_focus.lua` prints.
#[derive(Debug, Default, serde::Deserialize)]
struct FocusScriptAnswer {
    /// Marks the answer as the script's own, whatever else a `rex` prints.
    #[serde(default)]
    vapor_focus: u8,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    session_label: Option<String>,
    #[serde(default)]
    window_id: Option<String>,
    #[serde(default)]
    block_id: Option<String>,
    #[serde(default)]
    focused_block: bool,
    /// A Rex app showed the session.
    #[serde(default)]
    selected: bool,
}

/// Reads the script's answer. `None` when the output is not the script's, as from a
/// `rex` that ran something else.
fn parse_focus_script_answer(raw: &str) -> Option<FocusScriptAnswer> {
    let answer: FocusScriptAnswer = serde_json::from_str(raw.trim()).ok()?;
    (answer.vapor_focus == 1).then_some(answer)
}

impl CliRexClient {
    /// Creates a `CliRexClient` that discovers `rex` via `PATH` or `Rex.app`.
    pub fn new() -> Self {
        let url = env::var("VAPOR_DAEMON_URL").unwrap_or_default();
        Self::default().with_daemon_url(url)
    }

    /// Creates a `CliRexClient` pinned to an explicit `rex` binary path (useful in tests).
    pub fn with_binary(path: PathBuf) -> Self {
        Self {
            explicit_binary: Some(path),
            ..Self::default()
        }
    }

    /// Replaces when a query's time is up.
    #[cfg(test)]
    fn with_query_deadline(mut self, deadline: QueryDeadline) -> Self {
        self.query_deadline = Some(deadline);
        self
    }

    /// Configures the `VAPOR_DAEMON_URL` passed to Rex-spawned `vapor` panes.
    pub fn with_daemon_url(mut self, url: impl Into<String>) -> Self {
        let trimmed = url.into().trim().to_string();
        self.daemon_url = (!trimmed.is_empty()).then_some(trimmed);
        self
    }

    /// Resolves the `rex` executable path: an explicit one, else the first of
    /// [`rex_binary_candidates`] that is an executable file.
    fn resolve_binary(&self) -> Result<PathBuf, String> {
        if let Some(path) = &self.explicit_binary {
            return Ok(path.clone());
        }
        find_rex_binary()
            .ok_or_else(|| format!("rex binary not found in PATH or `{MACOS_REX_APP_BINARY}`"))
    }

    /// `rex ARGS... --autostart=false --timeout=2s`: a query that must never start a server
    /// or hang the daemon. Stopped at the deadline, so only for a read, or for a change
    /// that is safe to make twice: the caller cannot tell whether a stopped one took.
    fn query_rex(&self, args: &[&str]) -> Result<String, String> {
        let deadline = self.query_deadline.clone();
        let deadline = deadline.unwrap_or(QueryDeadline::After(REX_QUERY_DEADLINE));
        let started = Instant::now();
        self.run_rex(args, || deadline.passed(started))
    }

    /// The same request for a change that must not be made twice, like a key press. It
    /// runs until `rex` exits, so its answer says what happened.
    fn command_rex(&self, args: &[&str]) -> Result<String, String> {
        self.run_rex(args, || false)
    }

    fn run_rex(&self, args: &[&str], expired: impl FnMut() -> bool) -> Result<String, String> {
        const MAX_BYTES: usize = 4 * 1024 * 1024;
        let bin = self.resolve_binary()?;
        let name = args.first().copied().unwrap_or_default();
        // A daemon started from inside a Rex pane inherits that pane's identity, which
        // scopes lookups to it: Rex would then answer "not found" for blocks elsewhere.
        let output = vapor_os::command_output::capture(
            Command::new(bin)
                .args(args)
                .args(["--autostart=false", "--timeout=2s"])
                .env_remove("REX_BLOCK")
                .env_remove("REX_SESSION")
                .env_remove("REX_WINDOW"),
            MAX_BYTES,
            expired,
        )
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                format!("failed to run rex: {err}")
            }
            _ => format!("rex {name:?} {NO_ANSWER} with a complete reply"),
        })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = [stderr.trim(), stdout.trim()];
            let detail = detail.iter().find(|words| !words.is_empty());
            let detail = detail.copied().unwrap_or_default();
            return Err(format!("rex {name:?} failed ({}): {detail}", output.status));
        }
        Ok(stdout.into_owned())
    }

    /// The whole jump in one `rex` process. A `rex` that ran out of time is an error: more
    /// calls would run out of time too, and saying the session is closed would be a guess.
    fn focus(
        &self,
        rex_session: &str,
        rex_window: Option<&str>,
        rex_block: Option<&str>,
        exact: bool,
    ) -> Result<FocusTaskResponse, String> {
        let args = json!({
            "exact": exact,
            "session": rex_session.trim(),
            "window": rex_window.map(str::trim).unwrap_or_default(),
            "block": rex_block.map(str::trim).unwrap_or_default(),
        });
        let args = args.to_string();
        let script = crate::rex_scripts::FOCUS
            .text()
            .map_err(|_| "Vapor can’t read its Rex script. Reinstall Vapor.")?;
        let answer = match self.query_rex(&["do", "-e", script, "--args", &args]) {
            Ok(raw) => parse_focus_script_answer(&raw)
                .ok_or("Rex answered with something that Vapor can't read. Update Rex.")?,
            Err(err) if rex_no_answer_error(&err) => {
                return Err("Rex did not answer in time. Try again.".into());
            }
            // Nothing is open in a Rex that is not running.
            Err(err) if rex_not_running_error(&err) => FocusScriptAnswer::default(),
            Err(err) => return Err(err),
        };
        let found = |id: &Option<String>| id.as_deref().is_some_and(|id| !id.is_empty());
        Ok(FocusTaskResponse {
            focused_block: answer.focused_block
                && (!exact
                    || (answer.block_id.as_deref() == rex_block
                        && found(&answer.session_id)
                        && found(&answer.window_id))),
            // The app shows the session only with Remote Control on in its settings.
            // Otherwise the caller has to bring it forward.
            needs_app_activate: !answer.selected,
            rex_session: answer.session_id.unwrap_or_default(),
            rex_window: answer
                .window_id
                .or_else(|| rex_window.map(ToString::to_string)),
            rex_block: answer
                .block_id
                .or_else(|| rex_block.map(ToString::to_string)),
            rex_session_label: answer.session_label,
        })
    }
}

impl RexClient for CliRexClient {
    fn program(&self) -> Option<PathBuf> {
        self.resolve_binary().ok()
    }

    fn session_command(
        &self,
        program: String,
        id: &str,
        opening: &str,
        client: &str,
    ) -> Vec<String> {
        wrapper(program, id, opening, client, self.daemon_url.as_deref())
    }

    fn try_vapor_command(&self, args: &[&str]) -> Result<Vec<String>, &'static str> {
        pane_command(sibling().as_deref(), self.daemon_url.as_deref(), args)
    }

    fn recovery_view(&self, block: &str) -> Option<View> {
        View::inspect(&self.resolve_binary().ok()?, block)
    }

    fn block_root_pid(&self, session: &str, block: &str) -> Result<Option<u32>, String> {
        let mut args = vec!["block", "call"];
        if !session.is_empty() {
            args.extend(["-s", session]);
        }
        args.extend(["-b", block, "process"]);
        parse_block_root_pid(&self.query_rex(&args)?)
    }

    fn close_block(&self, session_id: &str, block_id: &str) -> Result<(), String> {
        let mut args = vec!["block", "close"];
        if !session_id.trim().is_empty() {
            args.extend(["-s", session_id]);
        }
        args.push(block_id);
        self.query_rex(&args).map(|_| ())
    }

    fn block_exists(&self, block_id: &str) -> Result<Option<bool>, String> {
        match self.query_rex(&["block", "inspect", block_id, "--json"]) {
            Ok(_) => Ok(Some(true)),
            Err(err) if block_missing_error(&err) => Ok(Some(false)),
            Err(err) => Err(err),
        }
    }

    fn send_key(&self, session_id: &str, block_id: &str, key: &str) -> Result<(), String> {
        let mut args = vec!["send-key"];
        if !session_id.trim().is_empty() {
            args.extend(["-s", session_id]);
        }
        args.extend(["-b", block_id, key]);
        self.command_rex(&args).map(|_| ())
    }

    fn focus_block(
        &self,
        rex_session: &str,
        rex_window: Option<&str>,
        rex_block: Option<&str>,
    ) -> Result<FocusTaskResponse, String> {
        self.focus(rex_session, rex_window, rex_block, false)
    }

    fn focus_exact_block(&self, block: &str) -> Result<FocusTaskResponse, String> {
        self.focus("", None, Some(block), true)
    }
}

/// Rex answers `block target "..." not found` for a block that is gone. Any other failure
/// (no server, a timeout) says nothing about the block.
pub fn block_missing_error(err: &str) -> bool {
    err.contains("block target") && err.contains("not found")
}

fn parse_block_root_pid(reply: &str) -> Result<Option<u32>, String> {
    let process: Value =
        serde_json::from_str(reply).map_err(|_| "Rex returned an unreadable process record")?;
    Ok(process
        .pointer("/child/pid")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|pid| *pid != 0))
}

const UPDATE: &str =
    "Vapor couldn't find a working copy of vapor beside the daemon. Run vapor update.";
const RESTART: &str = "Vapor and the daemon have different versions. Run vapor daemon restart.";
const SLOW: &str = "Vapor didn't report its version in time. Try again.";

pub(crate) fn program_unavailable(why: &str) -> bool {
    matches!(why, UPDATE | RESTART | SLOW)
}

fn sibling() -> Option<PathBuf> {
    Some(
        vapor_os::update::running_program()
            .ok()?
            .parent()?
            .join("vapor"),
    )
}

fn program_name(path: Option<&Path>) -> Result<&str, &'static str> {
    path.and_then(Path::to_str)
        .filter(|name| !name.is_empty())
        .ok_or(UPDATE)
}

fn pane_command(
    path: Option<&Path>,
    url: Option<&str>,
    args: &[&str],
) -> Result<Vec<String>, &'static str> {
    Ok(vapor(program_name(path)?.to_owned(), None, url, args))
}

fn checked_wrapper(path: &Path) -> Result<String, &'static str> {
    let start = Instant::now();
    check_version(path, || start.elapsed() >= REX_QUERY_DEADLINE)
}

fn check_version(path: &Path, expired: impl FnMut() -> bool) -> Result<String, &'static str> {
    let program = program_name(Some(path))?;
    let reply =
        vapor_os::command_output::capture(Command::new(path).arg("--version"), 1024, expired)
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::TimedOut => SLOW,
                _ => UPDATE,
            })?;
    if !reply.status.success() {
        return Err(UPDATE);
    }
    if String::from_utf8_lossy(&reply.stdout).trim() != concat!("vapor ", env!("CARGO_PKG_VERSION"))
    {
        return Err(RESTART);
    }
    Ok(program.to_owned())
}

/// Check before recording a start or spending a checkpoint. Never search the shell's PATH.
pub(crate) async fn session_program(
    state: &crate::state::DaemonState,
) -> Result<String, &'static str> {
    let program = if cfg!(test) {
        state.effective_home_dir().join("vapor")
    } else {
        sibling().ok_or(UPDATE)?
    };
    crate::blocking::run(move || checked_wrapper(&program))
        .await
        .map_err(|_| UPDATE)?
}

fn wrapper(
    program: String,
    id: &str,
    opening: &str,
    client: &str,
    daemon_url: Option<&str>,
) -> Vec<String> {
    // These wrappers check for a personal launch and claim their opening themselves.
    let task = (!matches!(client, "opencode" | "connection-wrapper"))
        .then(|| format!("VAPOR_TASK_ID={id}"));
    let opening = format!("{}={opening}", vapor_providers::mission_receipts::OPENING);
    let environment = task.into_iter().chain([opening]);
    vapor(program, environment, daemon_url, &[client, "--task", id])
}

/// The environment travels inside the command, because a pane gets a login shell's.
fn vapor(
    program: String,
    environment: impl IntoIterator<Item = String>,
    daemon_url: Option<&str>,
    args: &[&str],
) -> Vec<String> {
    let mut command = vec!["/usr/bin/env".to_owned()];
    command.extend(environment);
    command.extend(daemon_url.map(|url| format!("VAPOR_DAEMON_URL={url}")));
    command.push(program);
    command.extend(args.iter().map(|arg| (*arg).to_owned()));
    command
}

/// Where a `rex` binary may live, best first: each `PATH` directory in order (inside Rex
/// that is the copy the running server came from, so it always speaks the server's
/// version), then the copy inside the macOS app bundle.
fn rex_binary_candidates(path_var: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = path_var
        .map(|paths| env::split_paths(paths).map(|dir| dir.join("rex")).collect())
        .unwrap_or_default();
    candidates.push(PathBuf::from(MACOS_REX_APP_BINARY));
    candidates
}

/// Picks the first candidate that is an executable file.
fn select_rex_binary(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|c| is_executable_file(c)).cloned()
}

/// Searches `PATH` and the standard macOS Rex.app bundle location for the `rex` binary.
fn find_rex_binary() -> Option<PathBuf> {
    select_rex_binary(&rex_binary_candidates(env::var_os("PATH").as_deref()))
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [sessions.by-hand]
    #[test]
    fn a_connection_pane_carries_only_its_opening_and_record() {
        let command = wrapper("vapor".into(), "record", "key", "connection-wrapper", None);
        assert_eq!(
            command,
            [
                "/usr/bin/env",
                "VAPOR_OPENING=key",
                "vapor",
                "connection-wrapper",
                "--task",
                "record"
            ]
        );
    }

    #[test]
    fn a_session_requires_the_daemons_own_version_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("vapor");
        let check = || checked_wrapper(&program);
        assert!(check().unwrap_err().contains("vapor update"));
        let install = |version: &str| {
            let script =
                format!("#!/bin/sh\ntest \"$1\" = --version || exit 1\necho vapor {version}\n");
            vapor_test_support::write_ready_script(&program, &script, 0o755);
        };
        install("0.0.1");
        assert!(check().unwrap_err().contains("vapor daemon restart"));
        install(env!("CARGO_PKG_VERSION"));
        assert_eq!(check().unwrap(), program.to_str().unwrap());
        let slow = check_version(&program, || true).unwrap_err();
        assert!(slow.contains("in time"), "{slow}");
        assert!(!slow.contains("update"));
        assert!(program_unavailable(slow));
    }

    #[test]
    fn a_pane_without_a_program_refuses_with_a_way_to_repair_it() {
        for path in [None, Some(Path::new(""))] {
            for args in [&["--here"][..], &["harness", "login", "claude"]] {
                assert_eq!(pane_command(path, None, args), Err(UPDATE));
            }
        }
    }

    /// Second look at start-fixes. Between an update and the daemon's restart, the running
    /// daemon's own release still has the program that belongs to it.
    #[cfg(unix)]
    #[test]
    fn second_look_an_update_leaves_the_running_daemon_its_own_wrapper() {
        use std::os::unix::fs::symlink;
        const HOME: &str = "VAPOR_TEST_SECOND_LOOK";
        const NAME: &str = "second_look_an_update_leaves_the_running_daemon_its_own_wrapper";
        if let Some(home) = env::var_os(HOME) {
            let share = PathBuf::from(home).join(".local/share/vapor");
            // The daemon does this when it starts. Then the next release is installed.
            vapor_os::update::running_program().unwrap();
            let next = Path::new("versions/0.8.1");
            vapor_os::update::replace_with_symlink(next, &share.join("current")).unwrap();
            let own = share.join("versions/0.8.0/vapor").canonicalize().unwrap();
            assert_eq!(sibling().unwrap().canonicalize().unwrap(), own);
            return;
        }
        // The folders as scripts/install.sh leaves them.
        let home = tempfile::tempdir().unwrap();
        let share = home.path().join(".local/share/vapor");
        let bin = home.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        for version in ["0.8.0", "0.8.1"] {
            let folder = share.join("versions").join(version);
            std::fs::create_dir_all(&folder).unwrap();
            let script = format!("#!/bin/sh\necho vapor {version}\n");
            vapor_test_support::write_executable(folder.join("vapor"), script, 0o755);
        }
        let daemon = share.join("versions/0.8.0/vapord");
        vapor_test_support::copy_executable(env::current_exe().unwrap(), daemon);
        symlink("versions/0.8.0", share.join("current")).unwrap();
        for program in ["vapor", "vapord"] {
            symlink(share.join("current").join(program), bin.join(program)).unwrap();
        }
        let (_, module) = module_path!().split_once("::").unwrap();
        let ran = Command::new(bin.join("vapord"))
            .args(["--exact", &format!("{module}::{NAME}"), "--nocapture"])
            .env("HOME", home.path())
            .env(HOME, home.path())
            .env_remove("XDG_DATA_HOME")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let said = [&ran.stdout[..], &ran.stderr[..]].concat();
        let said = String::from_utf8_lossy(&said);
        assert!(
            ran.status.success() && said.contains("1 passed"),
            "{}: {said}",
            ran.status
        );
    }

    #[test]
    fn only_the_focus_scripts_own_answer_is_read() {
        let answer = parse_focus_script_answer(
            r#"{"vapor_focus":1,"session_id":"session:1","selected":true,"app_clients":1}"#,
        )
        .expect("the script's answer");
        assert_eq!(answer.session_id.as_deref(), Some("session:1"));
        assert!(answer.selected);
        assert!(!answer.focused_block);
        assert!(parse_focus_script_answer(r#"{"session_id":"session:1"}"#).is_none());
        assert!(parse_focus_script_answer("null").is_none());
        assert!(parse_focus_script_answer("").is_none());
    }

    #[test]
    fn a_panes_command_names_the_daemon_and_no_session() {
        let command =
            |url| pane_command(sibling().as_deref(), url, &["harness", "login", "claude"]).unwrap();
        let own = command(Some("http://127.0.0.1:1"));
        assert_eq!(
            own[..2],
            ["/usr/bin/env", "VAPOR_DAEMON_URL=http://127.0.0.1:1"]
        );
        assert_eq!(own[3..], ["harness", "login", "claude"]);
        let usual = command(None);
        assert_eq!(
            [&usual[..1], &usual[1..]].concat(),
            [&own[..1], &own[2..]].concat()
        );
    }

    #[test]
    fn only_a_not_found_answer_means_the_block_is_gone() {
        assert!(block_missing_error(
            r#"rex "block" failed (exit status: 3): Error: block target "block:01a" not found"#
        ));
        assert!(!block_missing_error(
            r#"rex "block" failed (exit status: 1): Error: dial unix server.sock: connect: no such file or directory"#
        ));
        assert!(!block_missing_error(
            "rex \"block\" failed: context deadline exceeded"
        ));
    }

    #[test]
    fn only_a_positive_rex_child_pid_identifies_the_pane() {
        assert_eq!(
            parse_block_root_pid(r#"{"child":{"pid":19053}}"#),
            Ok(Some(19053))
        );
        for raw in [
            r#"{"child":null}"#,
            r#"{"child":{"pid":0}}"#,
            r#"{"child":{"pid":4294967296}}"#,
            r#"{"pid":19053}"#,
        ] {
            assert_eq!(parse_block_root_pid(raw), Ok(None));
        }
        assert!(parse_block_root_pid("block missing").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rex_binary_is_the_first_executable_candidate_path_before_the_app_bundle() {
        let dir = std::env::temp_dir().join(format!("vapor-rex-select-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (first, second) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        // The first PATH entry holds a `rex` that is not executable; the second a real one.
        vapor_test_support::write_executable(first.join("rex"), "not a program", 0o644);
        vapor_test_support::write_executable(second.join("rex"), "#!/bin/sh\n", 0o755);

        let path_var = std::env::join_paths([&first, &second]).unwrap();
        let candidates = rex_binary_candidates(Some(&path_var));
        assert_eq!(
            candidates,
            vec![
                first.join("rex"),
                second.join("rex"),
                PathBuf::from(MACOS_REX_APP_BINARY)
            ]
        );
        assert_eq!(select_rex_binary(&candidates), Some(second.join("rex")));
        assert_eq!(select_rex_binary(&[first.join("rex")]), None);
        assert_eq!(
            rex_binary_candidates(None),
            vec![PathBuf::from(MACOS_REX_APP_BINARY)]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn fake_rex(label: &str, script: &str) -> (PathBuf, PathBuf) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vapor-rex-{label}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("rex");
        vapor_test_support::write_ready_script(
            &bin,
            &script.replace("{dir}", &dir.to_string_lossy()),
            0o755,
        );
        (dir, bin)
    }

    /// A fake `rex` that answers the focus script with `answer` and writes down how it
    /// was called: one line per start in `calls`, the script in `script`, and its
    /// arguments in `args`.
    #[cfg(unix)]
    fn focus_script_rex(label: &str, answer: &str) -> (PathBuf, PathBuf) {
        fake_rex(
            label,
            &r#"#!/bin/sh
echo "$1 $2" >> "{dir}/calls"
case "$1 $2" in
  "do -e")
    printf '%s' "$3" > "{dir}/script"
    shift 3
    echo "$*" > "{dir}/args"
    ANSWER
    ;;
  *)
    exit 1
    ;;
esac
"#
            .replace("ANSWER", answer),
        )
    }

    /// Showing a session is one `rex` process: the script finds the pane where it is now,
    /// focuses it, and asks the app to show it. The steps it replaces started five or
    /// more, one after another.
    #[cfg(unix)]
    #[test]
    #[ignore = "after the timed run: starts fake rex script process (scripts/long-tests.sh)"]
    fn focus_is_one_rex_call() {
        let (dir, bin) = focus_script_rex(
            "focus-one-call",
            r#"echo '{"vapor_focus":1,"session_id":"session:now","session_label":"vapor","window_id":"window:now","block_id":"block:1","focused_block":true,"selected":true,"app_clients":1}'"#,
        );
        let client = CliRexClient::with_binary(bin);
        let focus = client
            .focus_block("session:recorded", Some("window:recorded"), Some("block:1"))
            .expect("focus_block");
        // The pane had moved: the answer carries where Rex has it now.
        assert_eq!(
            focus,
            FocusTaskResponse {
                focused_block: true,
                needs_app_activate: false,
                rex_session: "session:now".into(),
                rex_window: Some("window:now".into()),
                rex_block: Some("block:1".into()),
                rex_session_label: Some("vapor".into()),
            }
        );
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        assert_eq!(read("calls"), "do -e\n");
        assert_eq!(read("script"), include_str!("rex_focus.lua"));
        let args = read("args");
        let (flag_and_json, rest) = args.trim_end().split_at(args.find('}').unwrap() + 1);
        let json: Value = serde_json::from_str(flag_and_json.strip_prefix("--args ").unwrap())
            .expect("script arguments");
        assert_eq!(json["session"], "session:recorded");
        assert_eq!(json["window"], "window:recorded");
        assert_eq!(json["block"], "block:1");
        assert_eq!(rest, " --autostart=false --timeout=2s");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The script found the session and the app refused to show it (Remote Control is
    /// off): the caller is told to bring Rex forward. With the pane gone, the answer
    /// keeps the recorded one so the caller can say which pane closed.
    #[cfg(unix)]
    #[test]
    #[ignore = "after the timed run: starts fake rex script processes (scripts/long-tests.sh)"]
    fn focus_reports_an_app_that_did_not_switch_and_a_closed_session() {
        let (dir, bin) = focus_script_rex(
            "focus-refused",
            r#"echo '{"vapor_focus":1,"session_id":"session:1","session_label":"vapor","window_id":"window:1","focused_block":false,"selected":false,"app_clients":1,"select_error":"Remote Control is off"}'"#,
        );
        let focus = CliRexClient::with_binary(bin)
            .focus_block("session:1", Some("window:1"), Some("block:gone"))
            .expect("focus_block");
        assert!(!focus.focused_block);
        assert!(focus.needs_app_activate);
        assert_eq!(focus.rex_session, "session:1");
        assert_eq!(focus.rex_window.as_deref(), Some("window:1"));
        assert_eq!(focus.rex_block.as_deref(), Some("block:gone"));
        let _ = std::fs::remove_dir_all(&dir);

        let (dir, bin) = focus_script_rex(
            "focus-closed",
            r#"echo '{"vapor_focus":1,"focused_block":false,"selected":false,"app_clients":0}'"#,
        );
        let closed = CliRexClient::with_binary(bin)
            .focus_block("session:closed", None, Some("block:gone"))
            .expect("focus_block");
        assert_eq!(closed.rex_session, "");
        assert_eq!(closed.rex_session_label, None);
        assert!(closed.needs_app_activate);
        assert_eq!(
            std::fs::read_to_string(dir.join("calls")).unwrap(),
            "do -e\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With no Rex server running, nothing is open in Rex, and one call says so.
    #[cfg(unix)]
    #[test]
    #[ignore = "after the timed run: starts fake rex script process (scripts/long-tests.sh)"]
    fn focus_with_no_rex_server_finds_no_session() {
        let (dir, bin) = focus_script_rex(
            "focus-no-server",
            "echo 'Error: REX_SERVER: no Rex server is running at /tmp/rex.sock, and autostart is disabled' >&2; exit 4",
        );
        let focus = CliRexClient::with_binary(bin)
            .focus_block("session:1", None, Some("block:1"))
            .expect("focus_block");
        assert_eq!(focus.rex_session, "");
        assert!(!focus.focused_block);
        assert_eq!(
            std::fs::read_to_string(dir.join("calls")).unwrap(),
            "do -e\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `rex` that runs out of time is not Rex saying the session closed. The request
    /// fails with that reason, and no further `rex` is started to run out of time too.
    #[test]
    #[ignore = "after the timed run: polls and stops a hung fake rex script (scripts/long-tests.sh)"]
    fn focus_that_gets_no_answer_fails_and_starts_nothing_more() {
        let (dir, bin) = fake_rex(
            "focus-hung",
            r#"#!/bin/sh
echo "$1 $2" >> "{dir}/calls"
: > "{dir}/started"
exec sleep 30
"#,
        );
        let client = CliRexClient::with_binary(bin)
            .with_query_deadline(QueryDeadline::WhenExists(dir.join("started")));
        let err = client
            .focus_block("session:1", None, Some("block:1"))
            .expect_err("a hung focus fails");
        assert_eq!(err, "Rex did not answer in time. Try again.");
        assert_eq!(
            std::fs::read_to_string(dir.join("calls")).unwrap(),
            "do -e\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `rex` process that never answers is stopped when its time is up, and the query
    /// fails. Left alone, whatever waits on the query lasts as long as the process. Time is
    /// up here once the fake `rex` has started.
    #[cfg(unix)]
    #[test]
    #[ignore = "after the timed run: polls and stops a hung fake rex script (scripts/long-tests.sh)"]
    fn a_rex_query_that_never_answers_is_stopped_at_the_deadline() {
        let (dir, bin) = fake_rex(
            "hung",
            r#"#!/bin/sh
echo $$ > "{dir}/started.new"
mv "{dir}/started.new" "{dir}/started"
exec sleep 30
"#,
        );
        let client = CliRexClient::with_binary(bin)
            .with_query_deadline(QueryDeadline::WhenExists(dir.join("started")));
        let err = client
            .block_exists("blk:1")
            .expect_err("a hung query fails");
        assert!(rex_no_answer_error(&err), "{err}");
        assert!(!block_missing_error(&err), "{err}");

        // The hung process was stopped, not left behind.
        let pid = std::fs::read_to_string(dir.join("started")).unwrap();
        let alive = Command::new("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(!alive, "rex process {pid} outlived its deadline");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
