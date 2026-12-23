// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! `RexClient` abstraction and `CliRexClient` implementation for driving Rex sessions/windows/blocks.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use vapor_core::{
    RexBlockSlot, RexSessionInfo, RexWindowInfo, RoutePlacement, RoutePlan, SplitDirection,
};
use vapor_proto::{FocusTaskResponse, ProviderKind};
use vapor_providers::rex_recovery::{Replacement, View};

/// One live local wrapper. Keep session text out of argv and error reports.
#[derive(serde::Serialize)]
pub struct RexPane {
    pub block: String,
    pub pid: u32,
    /// Omit on placement-only rows so Rex cannot overwrite a person's edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<usize>,
    /// Original slot in a gesture. Omit for labels and legacy lists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<usize>,
}

/// Both lists finish a label request. Only writes qualify for recovery.
#[derive(Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub struct PaneLabels {
    #[serde(default)]
    pub written: Vec<usize>,
    #[serde(default)]
    pub matched: Vec<usize>,
}

pub type PaneUpdate<'a> = std::pin::Pin<Box<dyn Future<Output = PaneLabels> + Send + 'a>>;

fn confirmed_labels(bytes: &[u8], rows: usize) -> Option<PaneLabels> {
    #[derive(serde::Deserialize)]
    struct Receipt {
        labels: usize,
        #[serde(flatten)]
        indices: PaneLabels,
    }
    let Receipt { labels, indices } = serde_json::from_slice(bytes).ok()?;
    if labels != indices.written.len() || labels + indices.matched.len() > rows {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    for &index in indices.written.iter().chain(&indices.matched) {
        if index >= rows || !seen.insert(index) {
            return None;
        }
    }
    Some(indices)
}

/// Default macOS Rex.app helper binary path.
pub const MACOS_REX_APP_BINARY: &str =
    "/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex";

/// Result of creating a Rex session, window, or split block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RexSpawnResult {
    pub session_id: String,
    pub window_id: Option<String>,
    pub block_id: Option<String>,
}

impl RexSpawnResult {
    // Legacy Rex may omit the session and window of a split. It may never
    // contradict either one or return the anchor as its new block.
    pub(crate) fn confirms(&self, plan: &RoutePlan) -> bool {
        use vapor_proto::dispatch::usable_launch_id as valid;
        let Some(block) = self.block_id.as_deref().filter(|id| valid(id)) else {
            return false;
        };
        if !valid(&self.session_id) {
            return false;
        }
        match &plan.placement {
            RoutePlacement::NewSession => true,
            RoutePlacement::NewWindow { session_id } => self.session_id == *session_id,
            RoutePlacement::SplitBlock {
                session_id,
                window_id,
                anchor_block_id,
                ..
            } => {
                self.session_id == *session_id
                    && self.window_id.as_ref() == Some(window_id)
                    && block != anchor_block_id
            }
        }
    }

    /// A replacement needs a new block, not the anchor, an earlier sibling,
    /// or a pane that was already open in another window.
    pub(crate) fn confirms_new_pane(&self, plan: &RoutePlan, before: &[RexSessionInfo]) -> bool {
        let (Some(block), Some(window)) = (&self.block_id, &self.window_id) else {
            return false;
        };
        self.confirms(plan)
            && vapor_proto::dispatch::usable_launch_id(window)
            && !before.iter().any(|s| {
                (matches!(plan.placement, RoutePlacement::NewSession) && s.id == self.session_id)
                    || s.windows.iter().any(|w| {
                        w.block_ids.contains(block)
                            || (matches!(plan.placement, RoutePlacement::NewWindow { .. })
                                && w.id == *window)
                    })
            })
    }

    fn confirmed(self, plan: &RoutePlan) -> Result<Self, String> {
        if self.confirms(plan) {
            Ok(self)
        } else {
            Err(format!("Rex {NO_ANSWER} with a pane ID"))
        }
    }
}

pub(crate) const MODEL_WRAPPER_UNAVAILABLE: &str =
    "Update the Vapor wrapper on this host before starting a session with a model selection.";

/// Abstraction over Rex CLI operations so `vapord` can be tested deterministically with a mock.
pub trait RexClient: Send + Sync {
    /// Check whether the transport is available before a durable launch claim.
    /// In-process clients can launch without an external binary.
    fn check_launch_available(&self) -> Result<(), String> {
        Ok(())
    }

    /// The `rex` program. A stand-in that runs inside a test has none.
    fn program(&self) -> Option<PathBuf> {
        None
    }

    /// What a pane runs for the session `id`: `vapor <client> --task <id>`. The prompt stays in
    /// the session's record, so that no process list shows it.
    fn session_command(&self, id: &str, client: &str) -> Vec<String> {
        wrapper(id, client, None)
    }

    /// The server generation and exact pane must come from one connection.
    fn recovery_view(&self, _block: &str) -> Option<View> {
        None
    }

    fn open_recovery_tab(
        &self,
        _plan: &RoutePlan,
        _reference: &str,
        _source: &Replacement,
    ) -> Result<RexSpawnResult, String> {
        Err("Rex cannot open a recovery tab.".into())
    }

    /// Returns a client bound to a wrapper that understands a stored model selection.
    fn for_selected_model(&self) -> Result<Arc<dyn RexClient>, String> {
        Err(MODEL_WRAPPER_UNAVAILABLE.into())
    }

    /// Lists currently open Rex sessions and their windows/blocks.
    fn list_sessions(&self) -> Result<Vec<RexSessionInfo>, String>;

    /// Creates a new Rex session running `vapor <provider> --task <task_id>`.
    fn create_session(
        &self,
        label: &str,
        cwd: &str,
        window_label: &str,
        pane_label: &str,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String>;

    /// Creates a new Rex window inside `session_id` running `vapor <provider> --task <task_id>`.
    fn create_window(
        &self,
        session_id: &str,
        cwd: &str,
        window_label: &str,
        pane_label: &str,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String>;

    /// Splits an existing block in Rex running `vapor <provider> --task <task_id>`.
    #[allow(clippy::too_many_arguments)]
    fn split_block(
        &self,
        session_id: &str,
        window_id: &str,
        anchor_block_id: &str,
        direction: SplitDirection,
        cwd: &str,
        pane_label: &str,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String>;

    /// The host reserved the task identity and will not repeat an uncertain launch.
    fn spawn_receipted_task(
        &self,
        plan: &RoutePlan,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        spawn_task(self, plan, task_id, provider)?.confirmed(plan)
    }

    /// Launches a native resume, whose task ID identifies a single launch attempt.
    fn spawn_resumed_task(
        &self,
        plan: &RoutePlan,
        task_id: &str,
    ) -> Result<RexSpawnResult, String> {
        spawn_task(self, plan, task_id, ProviderKind::Claude)
    }

    /// Finds a native resume whose launch was not acknowledged. An unavailable
    /// lookup cannot establish that the pane is missing.
    fn find_unconfirmed_resume(&self, _task_id: &str) -> Result<Option<RexSpawnResult>, String> {
        Err("Rex cannot check the earlier launch".into())
    }

    /// Makes Rex show a task: its session's tab becomes the active one and its block takes
    /// the focus. Any of the three may be stale or missing (a session started by hand only
    /// knows its block); the answer carries what Rex has now.
    fn focus_block(
        &self,
        rex_session: &str,
        rex_window: Option<&str>,
        rex_block: Option<&str>,
    ) -> Result<FocusTaskResponse, String>;

    /// Focus exactly one attached pane. Implementations that can only select
    /// a session or window must decline the request.
    fn focus_exact_block(&self, _block: &str) -> Result<FocusTaskResponse, String> {
        Err("Rex cannot select this pane.".into())
    }

    /// Whether the program in a block is still running. `None` when Rex cannot say.
    fn block_process(
        &self,
        _session_id: &str,
        _block_id: &str,
    ) -> Result<Option<BlockProcess>, String> {
        Ok(None)
    }

    /// PID of the process Rex started for this block, when Rex identifies it.
    /// A shell's PID does not identify a wrapper running inside that shell.
    fn block_root_pid(&self, _session: &str, _block: &str) -> Result<Option<u32>, String> {
        Ok(None)
    }

    /// Never use an unguarded rename when the server cannot verify a live wrapper.
    fn present_panes<'a>(&'a self, _panes: &'a [RexPane]) -> PaneUpdate<'a> {
        Box::pin(async { PaneLabels::default() })
    }

    /// Sets the label Rex shows for a block.
    fn rename_block(&self, _session_id: &str, _block_id: &str, _label: &str) -> Result<(), String> {
        Ok(())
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

pub(crate) fn spawn_task(
    rex: &(impl RexClient + ?Sized),
    plan: &RoutePlan,
    task_id: &str,
    provider: ProviderKind,
) -> Result<RexSpawnResult, String> {
    match &plan.placement {
        RoutePlacement::NewSession => rex.create_session(
            &plan.session_label,
            &plan.cwd,
            &plan.window_label,
            &plan.pane_label,
            task_id,
            provider,
        ),
        RoutePlacement::NewWindow { session_id } => rex.create_window(
            session_id,
            &plan.cwd,
            &plan.window_label,
            &plan.pane_label,
            task_id,
            provider,
        ),
        RoutePlacement::SplitBlock {
            session_id,
            window_id,
            anchor_block_id,
            direction,
            ..
        } => rex.split_block(
            session_id,
            window_id,
            anchor_block_id,
            *direction,
            &plan.cwd,
            &plan.pane_label,
            task_id,
            provider,
        ),
    }
}

fn resume_launch_label(task_id: &str) -> String {
    format!("Vapor {task_id}")
}

/// Whether the program a block was started with is still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockProcess {
    Running,
    Exited,
}

/// Production `RexClient` backed by the `rex` CLI binary.
///
/// Rex ships two copies of its CLI that can differ in version: the one its running server
/// was started from (on `PATH` inside Rex) and the one inside the app bundle. vapord passes
/// only flags both understand, and hands the pane its environment through the command line
/// rather than `--env`, which older copies reject and an older server drops without a word.
#[derive(Debug, Clone, Default)]
pub struct CliRexClient {
    explicit_binary: Option<PathBuf>,
    selected_wrapper: Option<String>,
    daemon_url: Option<String>,
    query_deadline: Option<QueryDeadline>,
}

/// How long one `rex` query may run before vapord stops it. Rex's own `--timeout=2s`
/// bounds the request, not the process: on a Mac whose cores are all busy, the CLI can
/// take longer than that to start, and a query that never returns would hold whatever
/// waits on it (a dispatch, the project list) for as long.
const REX_QUERY_DEADLINE: Duration = Duration::from_secs(6);

/// Sessions inspected at once by [`RexClient::list_sessions`].
const REX_INSPECT_CONCURRENCY: usize = 8;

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
pub fn rex_no_answer_error(err: &str) -> bool {
    err.contains(NO_ANSWER) || err.contains("request timed out after")
}

/// Whether `rex` said no server is running. With `--autostart=false` it starts none, so
/// nothing is open in Rex.
pub fn rex_not_running_error(err: &str) -> bool {
    err.contains("no Rex server is running")
}

/// Shows a session in Rex in one `rex do` call: finds where its pane is now, focuses it,
/// and asks the Rex app to show its session and tab. See the script for the steps.
const FOCUS_SCRIPT: &str = include_str!("rex_focus.lua");

// Check the server generation and replay over the same Rex connection.
const GUARDED_LAUNCH_SCRIPT: &str = r#"
local args = rex.args
local status = rex.call("server.status")
if not status or status.instance_id ~= args.instance or (status.api_revision or 0) < 26 then
  return { error = "the Rex server changed" }
end
if args.source then
  local reply = rex.call("target.resolve", { kinds = { "block" }, queries = { args.source } })
  local result = reply and reply.results and reply.results[1]
  local target = result and result.target
  if args.request.session_id then
    if not target or target.block_id ~= args.source or target.session_id ~= args.request.session_id then
      return { error = "the original Rex pane moved or closed" }
    end
  elseif not result or result.status ~= "not_found" then
    return { error = "the original Rex layout may be available" }
  end
end
if args.request.session_id then
  local attached, attach_error = rex.call("session.attach", { session_id = args.request.session_id })
  if not attached then return { error = attach_error } end
end
local result, call_error = rex.call(args.method, args.request)
return { result = result, error = call_error }
"#;

/// What [`FOCUS_SCRIPT`] prints.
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

#[derive(Clone, Copy)]
enum Launch<'a> {
    NativeResume,
    Direct(ProviderKind),
    Recovery(&'a Replacement),
}

impl CliRexClient {
    /// Creates a `CliRexClient` that discovers `rex` via `PATH` or `Rex.app`.
    pub fn new() -> Self {
        let daemon_url = env::var("VAPOR_DAEMON_URL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            explicit_binary: None,
            selected_wrapper: None,
            daemon_url,
            query_deadline: None,
        }
    }

    /// Creates a `CliRexClient` pinned to an explicit `rex` binary path (useful in tests).
    pub fn with_binary(path: PathBuf) -> Self {
        Self {
            explicit_binary: Some(path),
            selected_wrapper: None,
            daemon_url: None,
            query_deadline: None,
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
    pub fn resolve_binary(&self) -> Result<PathBuf, String> {
        if let Some(path) = &self.explicit_binary {
            return Ok(path.clone());
        }
        find_rex_binary()
            .ok_or_else(|| format!("rex binary not found in PATH or `{MACOS_REX_APP_BINARY}`"))
    }

    fn launch_pane(
        &self,
        plan: &RoutePlan,
        task_id: &str,
        launch: Launch<'_>,
    ) -> Result<RexSpawnResult, String> {
        use serde_json::json;

        let missing = |error: &str| {
            rex_no_answer_error(error)
                || [
                    "connection closed",
                    "connection reset",
                    "decoding control frame",
                    "unexpected EOF",
                    "broken pipe",
                ]
                .iter()
                .any(|message| error.contains(message))
        };
        // An earlier Rex understands structured launches but ignores an idempotency key.
        // It gets one request, with the same recovery label and fenced wrapper as a new Rex.
        let instance = if let Launch::Recovery(source) = launch {
            // Inspection already identified this instance. The guarded call
            // verifies it on the connection that creates the tab.
            Some(source.server.instance_id.clone())
        } else {
            self.query_rex(&["api", "call", "server.status"])
                .ok()
                .and_then(|reply| serde_json::from_str::<Value>(&reply).ok())
                .filter(|status| {
                    status["api_revision"]
                        .as_u64()
                        .is_some_and(|revision| revision >= 26)
                })
                .and_then(|status| {
                    status["instance_id"]
                        .as_str()
                        .filter(|id| !id.trim().is_empty())
                        .map(str::to_owned)
                })
        };
        let (command, label) = match launch {
            Launch::Recovery(_) => {
                if matches!(plan.placement, RoutePlacement::SplitBlock { .. })
                    || !vapor_providers::trail::uuid(task_id)
                {
                    return Err("Rex could not confirm the recovery tab.".into());
                }
                let mut command = vec!["--".to_owned(), "/usr/bin/env".to_owned()];
                if let Some(url) = self.daemon_url.as_deref().filter(|s| !s.is_empty()) {
                    command.push(format!("VAPOR_DAEMON_URL={url}"));
                }
                command.extend([
                    resolve_vapor_binary(),
                    "rex".into(),
                    "restore".into(),
                    task_id.into(),
                ]);
                (command, plan.pane_label.clone())
            }
            Launch::Direct(provider) => {
                // A cold or legacy server gets one ordinary CLI launch. It cannot
                // safely replay a mutation after a disconnect.
                if instance.is_none() {
                    return spawn_task(self, plan, task_id, provider)?.confirmed(plan);
                }
                let bin = self
                    .selected_wrapper
                    .clone()
                    .unwrap_or_else(resolve_vapor_binary);
                let mut command = pane_command(task_id, provider, &bin, self.daemon_url.as_deref());
                self.apply_model_wrapper(&mut command)?;
                (command, plan.pane_label.clone())
            }
            Launch::NativeResume => {
                let mut command = pane_command(
                    task_id,
                    ProviderKind::Claude,
                    &resolve_vapor_binary(),
                    self.daemon_url.as_deref(),
                );
                // Older Vapor binaries reject the whole command before running a provider.
                let wrapper = command.len() - 3;
                command.splice(wrapper..wrapper + 2, ["native-resume-wrapper".to_owned()]);
                (command, resume_launch_label(task_id))
            }
        };
        let layout = json!({"block": {
            "flavor": "com.superlogical.terminal.shell",
            "label": label,
            "options": {"cwd": plan.cwd, "command": &command[1..],
                        "exit": {"on_completion": false}},
        }});
        let (method, mut request, session, window) = match &plan.placement {
            RoutePlacement::NewSession => (
                "session.create",
                json!({"label": plan.session_label, "initial_windows": [{
                    "window_label": plan.window_label, "layout": layout,
                }]}),
                plan.session_label.as_str(),
                plan.window_label.as_str(),
            ),
            RoutePlacement::NewWindow { session_id } => (
                "session.new_window",
                json!({"session_id": session_id, "window_label": plan.window_label,
                       "focus": false, "layout": layout}),
                session_id.as_str(),
                plan.window_label.as_str(),
            ),
            RoutePlacement::SplitBlock {
                session_id,
                window_id,
                anchor_block_id,
                direction,
                ..
            } => (
                "session.new_split",
                json!({"session_id": session_id, "anchor_id": anchor_block_id,
                       "direction": if direction.as_rex_arg()=="right" { "horizontal" } else { "vertical" },
                       // The API wants the anchor's share, the CLI the new pane's.
                       "ratio": f64::from(100-direction.added_percent()) / 100.0,
                       "side": "after", "focus": false, "layout": layout}),
                session_id.as_str(),
                window_id.as_str(),
            ),
        };
        if instance.is_some() {
            request["idempotency_key"] = json!(task_id);
        }
        let parse_receipt = |raw: &str| {
            let spawned = parse_spawn_result(
                raw,
                if matches!(plan.placement, RoutePlacement::NewSession) {
                    ""
                } else {
                    session
                },
                Some(window),
            );
            spawned.confirmed(plan)
        };
        // Each call checks the generation on the very connection that creates
        // the pane. A restarted server has forgotten the original key.
        let guarded = |instance: &str| {
            let mut args = json!({"instance": instance, "method": method, "request": request});
            if let Launch::Recovery(source) = launch {
                args["source"] = json!(source.block);
            }
            let answer = self.query_rex(&[
                "do",
                "-e",
                GUARDED_LAUNCH_SCRIPT,
                "--args",
                &args.to_string(),
                "--json",
            ])?;
            let answer: Value = serde_json::from_str(&answer)
                .map_err(|_| format!("Rex {NO_ANSWER} with a valid receipt"))?;
            if let Some(error) = answer["error"].as_str() {
                return Err(error.to_owned());
            }
            parse_receipt(&answer["result"].to_string())
        };
        let first = match (launch, instance.as_deref()) {
            (Launch::Direct(_) | Launch::Recovery(_), Some(id)) => guarded(id),
            _ => self
                .query_rex(&["api", "call", method, &request.to_string()])
                .and_then(|raw| parse_receipt(&raw)),
        };
        match first {
            Err(error) if missing(&error) => {
                let Some(id) = instance else {
                    return Err(format!(
                        "Rex {NO_ANSWER} confirming the original launch: {error}"
                    ));
                };
                guarded(&id).map_err(|retry| {
                    format!("Rex {NO_ANSWER} confirming the original launch: {retry}")
                })
            }
            answer => answer,
        }
    }

    fn apply_model_wrapper(&self, args: &mut Vec<String>) -> Result<(), String> {
        if let Some(wrapper) = &self.selected_wrapper {
            // Every placement ends in [wrapper, provider, "--task", task_id].
            let (prefix, suffix) = args
                .split_last_chunk_mut::<4>()
                .ok_or(MODEL_WRAPPER_UNAVAILABLE)?;
            if &suffix[0] != wrapper || suffix[2] != "--task" {
                return Err(MODEL_WRAPPER_UNAVAILABLE.into());
            }
            let before_provider = prefix.len() + 1;
            args.insert(before_provider, "model-wrapper".into());
        }
        Ok(())
    }

    fn run_pane(&self, mut args: Vec<String>) -> Result<String, String> {
        self.apply_model_wrapper(&mut args)?;
        // A pending pane must not hold every other dispatch indefinitely.
        // A timeout does not authorize a second legacy launch.
        self.run_bounded_rex(&args, Duration::from_secs(20))
    }

    fn run_rex(&self, args: &[String]) -> Result<String, String> {
        let bin = self.resolve_binary()?;
        // A daemon started from inside a Rex pane inherits that pane's identity, which
        // scopes lookups to it: Rex would then answer "not found" for blocks elsewhere.
        let output = Command::new(&bin)
            .args(args)
            .env_remove("REX_BLOCK")
            .env_remove("REX_SESSION")
            .env_remove("REX_WINDOW")
            .output()
            .map_err(|e| format!("failed to run `{}`: {e}", bin.display()))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(format!(
                "rex {:?} failed ({}): {detail}",
                args.first().map(String::as_str).unwrap_or(""),
                output.status
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// [`Self::run_rex`] for a query: the process is stopped once it has run for the
    /// query deadline, and that counts as a failed query.
    fn run_rex_query(&self, args: &[String]) -> Result<String, String> {
        self.run_bounded_rex(args, REX_QUERY_DEADLINE)
    }

    fn run_bounded_rex(&self, args: &[String], limit: Duration) -> Result<String, String> {
        const MAX_BYTES: usize = 4 * 1024 * 1024;
        let bin = self.resolve_binary()?;
        let deadline = self
            .query_deadline
            .clone()
            .unwrap_or(QueryDeadline::After(limit));
        let name = args.first().map(String::as_str).unwrap_or("");
        let started = Instant::now();
        let std::process::Output {
            status,
            stdout,
            stderr,
        } = vapor_os::command_output::capture(
            Command::new(&bin)
                .args(args)
                .env_remove("REX_BLOCK")
                .env_remove("REX_SESSION")
                .env_remove("REX_WINDOW"),
            MAX_BYTES,
            || deadline.passed(started),
        )
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                format!("failed to run rex: {err}")
            }
            _ => format!("rex {name:?} {NO_ANSWER} with a complete reply"),
        })?;
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            return Err(format!("rex {name:?} failed ({status}): {detail}"));
        }
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    fn rename_block_best_effort(&self, session_id: &str, block_id: &str, pane_label: &str) {
        let _ = self.rename_block(session_id, block_id, pane_label);
    }

    /// `rex ARGS... --autostart=false --timeout=2s`: a query that must never start a server
    /// or hang the daemon. Stopped at the deadline, so only for a read, or for a change
    /// that is safe to make twice: the caller cannot tell whether a stopped one took.
    fn query_rex(&self, args: &[&str]) -> Result<String, String> {
        self.run_rex_query(&Self::query_args(args))
    }

    /// The same request for a change that must not be made twice, like a key press. It
    /// runs until `rex` exits, so its answer says what happened.
    fn command_rex(&self, args: &[&str]) -> Result<String, String> {
        self.run_rex(&Self::query_args(args))
    }

    fn query_args(args: &[&str]) -> Vec<String> {
        let mut argv: Vec<String> = args.iter().map(ToString::to_string).collect();
        argv.push("--autostart=false".to_string());
        argv.push("--timeout=2s".to_string());
        argv
    }
}

impl RexClient for CliRexClient {
    fn program(&self) -> Option<PathBuf> {
        self.resolve_binary().ok()
    }

    fn session_command(&self, id: &str, client: &str) -> Vec<String> {
        wrapper(id, client, self.daemon_url.as_deref())
    }

    fn recovery_view(&self, block: &str) -> Option<View> {
        View::inspect(&self.resolve_binary().ok()?, block, None)
    }

    fn open_recovery_tab(
        &self,
        plan: &RoutePlan,
        reference: &str,
        source: &Replacement,
    ) -> Result<RexSpawnResult, String> {
        self.launch_pane(plan, reference, Launch::Recovery(source))
    }

    fn check_launch_available(&self) -> Result<(), String> {
        let binary = self.resolve_binary()?;
        if !is_executable_file(&binary) {
            return Err("Waiting for the Rex executable".into());
        }
        Ok(())
    }

    fn for_selected_model(&self) -> Result<Arc<dyn RexClient>, String> {
        let binary = PathBuf::from(resolve_vapor_binary());
        let binary = if binary.is_absolute() {
            binary
        } else {
            env::split_paths(&env::var_os("PATH").unwrap_or_default())
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(&binary))
                .find(|path| is_executable_file(path))
                .ok_or(MODEL_WRAPPER_UNAVAILABLE)?
        };
        let binary = binary
            .canonicalize()
            .map_err(|_| MODEL_WRAPPER_UNAVAILABLE)?;
        verify_model_wrapper(&binary)?;
        let mut client = self.clone();
        client.selected_wrapper = Some(
            binary
                .into_os_string()
                .into_string()
                .map_err(|_| MODEL_WRAPPER_UNAVAILABLE)?,
        );
        Ok(Arc::new(client))
    }

    fn list_sessions(&self) -> Result<Vec<RexSessionInfo>, String> {
        let raw = self.query_rex(&["session", "ls", "--json"])?;
        let mut sessions = parse_sessions_json(&raw)?;
        // One `rex session inspect` per session. Run together, the list costs about one
        // process however many sessions are open, not one after another.
        for batch in sessions.chunks_mut(REX_INSPECT_CONCURRENCY) {
            std::thread::scope(|scope| {
                for session in batch {
                    scope.spawn(move || {
                        let Ok(raw) =
                            self.query_rex(&["session", "inspect", &session.id, "--json"])
                        else {
                            return;
                        };
                        if let Ok((cwd, windows)) = parse_session_inspect_json(&raw) {
                            if session.cwd.is_none() {
                                session.cwd = cwd;
                            }
                            if !windows.is_empty() {
                                session.windows = windows;
                            }
                        }
                    });
                }
            });
        }
        Ok(sessions)
    }

    fn block_process(
        &self,
        session_id: &str,
        block_id: &str,
    ) -> Result<Option<BlockProcess>, String> {
        let raw =
            self.query_rex(&["block", "call", "-s", session_id, "-b", block_id, "process"])?;
        Ok(parse_block_process(&raw))
    }

    fn block_root_pid(&self, session: &str, block: &str) -> Result<Option<u32>, String> {
        let mut args = vec!["block", "call"];
        if !session.is_empty() {
            args.extend(["-s", session]);
        }
        args.extend(["-b", block, "process"]);
        parse_block_root_pid(&self.query_rex(&args)?)
    }

    fn present_panes<'a>(&'a self, panes: &'a [RexPane]) -> PaneUpdate<'a> {
        Box::pin(async move {
            let Ok(bin) = self.resolve_binary() else {
                return PaneLabels::default();
            };
            let mut cmd = tokio::process::Command::new(bin);
            cmd.args([
                "do",
                "-e",
                include_str!("rex_panes.lua"),
                "--args",
                "-",
                "--json",
                "--autostart=false",
                "--timeout=4s",
            ])
            .env_remove("REX_BLOCK")
            .env_remove("REX_SESSION")
            .env_remove("REX_WINDOW");
            // A partial result needs a new view on the next tick. Never replay
            // the swaps from this one, even if the server missed its reply.
            let Ok(bytes) = serde_json::to_vec(&serde_json::json!({ "panes": panes })) else {
                return PaneLabels::default();
            };
            let Ok(Some(reply)) = tokio::time::timeout(
                REX_QUERY_DEADLINE,
                crate::trail::revisions::pipe(cmd, Some(&bytes), 16 * 1024),
            )
            .await
            else {
                return PaneLabels::default();
            };
            confirmed_labels(&reply, panes.len()).unwrap_or_default()
        })
    }

    fn rename_block(&self, session_id: &str, block_id: &str, label: &str) -> Result<(), String> {
        let label = label.trim();
        if block_id.trim().is_empty() || label.is_empty() {
            return Ok(());
        }
        let mut args = vec!["block", "rename"];
        if !session_id.trim().is_empty() {
            args.extend(["-s", session_id]);
        }
        args.extend([block_id, label]);
        self.query_rex(&args).map(|_| ())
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

    fn create_session(
        &self,
        label: &str,
        cwd: &str,
        window_label: &str,
        pane_label: &str,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        let vapor_bin = self
            .selected_wrapper
            .clone()
            .unwrap_or_else(resolve_vapor_binary);
        let args = build_create_session_args(
            label,
            cwd,
            window_label,
            task_id,
            provider,
            &vapor_bin,
            self.daemon_url.as_deref(),
        );
        let raw = self.run_pane(args)?;
        let result = parse_spawn_result(&raw, "", Some(window_label));
        if !result.session_id.trim().is_empty()
            && let Some(block_id) = result.block_id.as_ref().filter(|id| !id.trim().is_empty())
        {
            self.rename_block_best_effort(&result.session_id, block_id, pane_label);
        }
        Ok(result)
    }

    fn create_window(
        &self,
        session_id: &str,
        cwd: &str,
        window_label: &str,
        pane_label: &str,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        let vapor_bin = self
            .selected_wrapper
            .clone()
            .unwrap_or_else(resolve_vapor_binary);
        let args = build_create_window_args(
            session_id,
            cwd,
            window_label,
            task_id,
            provider,
            &vapor_bin,
            self.daemon_url.as_deref(),
        );
        let raw = self.run_pane(args)?;
        let result = parse_spawn_result(&raw, session_id, Some(window_label));
        if result.session_id == session_id
            && let Some(block_id) = result.block_id.as_ref().filter(|id| !id.trim().is_empty())
        {
            self.rename_block_best_effort(&result.session_id, block_id, pane_label);
        }
        Ok(result)
    }

    fn split_block(
        &self,
        session_id: &str,
        window_id: &str,
        anchor_block_id: &str,
        direction: SplitDirection,
        cwd: &str,
        pane_label: &str,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        let vapor_bin = self
            .selected_wrapper
            .clone()
            .unwrap_or_else(resolve_vapor_binary);
        let args = build_split_block_args(
            session_id,
            anchor_block_id,
            direction,
            cwd,
            pane_label,
            task_id,
            provider,
            &vapor_bin,
            self.daemon_url.as_deref(),
        );
        let raw = self.run_pane(args)?;
        Ok(parse_spawn_result(&raw, session_id, Some(window_id)))
    }

    fn spawn_receipted_task(
        &self,
        plan: &RoutePlan,
        task_id: &str,
        provider: ProviderKind,
    ) -> Result<RexSpawnResult, String> {
        self.launch_pane(plan, task_id, Launch::Direct(provider))
    }

    fn spawn_resumed_task(
        &self,
        plan: &RoutePlan,
        task_id: &str,
    ) -> Result<RexSpawnResult, String> {
        self.launch_pane(plan, task_id, Launch::NativeResume)
    }

    fn find_unconfirmed_resume(&self, task_id: &str) -> Result<Option<RexSpawnResult>, String> {
        let label = resume_launch_label(task_id);
        let request = serde_json::json!({"kinds": ["block"], "queries": [&label]});
        let answer = self.query_rex(&["api", "call", "target.resolve", &request.to_string()])?;
        let result: Value = serde_json::from_str(&answer).map_err(|error| error.to_string())?;
        let entry = &result["results"][0];
        if entry["query"].as_str() == Some(&label) {
            match entry["status"].as_str() {
                Some("not_found") => return Ok(None),
                Some("resolved") => {
                    let target = &entry["target"];
                    if target["label"].as_str() == Some(&label)
                        && let (Some(session), Some(block)) =
                            (target["session_id"].as_str(), target["block_id"].as_str())
                    {
                        return Ok(Some(RexSpawnResult {
                            session_id: session.to_owned(),
                            block_id: Some(block.to_owned()),
                            window_id: target["window_id"].as_str().map(str::to_owned),
                        }));
                    }
                }
                _ => {}
            }
        }
        Err("Rex did not identify the original resume pane".into())
    }

    fn focus_block(
        &self,
        rex_session: &str,
        rex_window: Option<&str>,
        rex_block: Option<&str>,
    ) -> Result<FocusTaskResponse, String> {
        match self.focus_in_one_call(rex_session, rex_window, rex_block, false)? {
            Some(resp) => Ok(resp),
            None => self.focus_by_steps(rex_session, rex_window, rex_block, false),
        }
    }

    fn focus_exact_block(&self, block: &str) -> Result<FocusTaskResponse, String> {
        match self.focus_in_one_call("", None, Some(block), true)? {
            Some(response) => Ok(response),
            None => self.focus_by_steps("", None, Some(block), true),
        }
    }
}

impl CliRexClient {
    /// The whole of [`RexClient::focus_block`] in one `rex` process. The steps it replaces
    /// start five or more, one after another, and on a busy Mac each start can take
    /// seconds.
    ///
    /// `Ok(None)` when this `rex` cannot run the script, so the caller goes step by step.
    /// A `rex` that ran out of time is an error: more calls would run out of time too,
    /// and saying the session is closed would be a guess.
    fn focus_in_one_call(
        &self,
        rex_session: &str,
        rex_window: Option<&str>,
        rex_block: Option<&str>,
        exact: bool,
    ) -> Result<Option<FocusTaskResponse>, String> {
        let args = serde_json::json!({
            "exact": exact,
            "session": rex_session.trim(),
            "window": rex_window.map(str::trim).unwrap_or_default(),
            "block": rex_block.map(str::trim).unwrap_or_default(),
        })
        .to_string();
        let raw = match self.query_rex(&["do", "-e", FOCUS_SCRIPT, "--args", &args]) {
            Ok(raw) => raw,
            Err(err) if rex_no_answer_error(&err) => {
                return Err("Rex did not answer in time. Try again.".into());
            }
            // Nothing is open in a Rex that is not running.
            Err(err) if rex_not_running_error(&err) => {
                return Ok(Some(FocusTaskResponse {
                    focused_block: false,
                    needs_app_activate: true,
                    rex_session: String::new(),
                    rex_window: rex_window.map(ToString::to_string),
                    rex_block: rex_block.map(ToString::to_string),
                    rex_session_label: None,
                }));
            }
            Err(_) => return Ok(None),
        };
        let Some(answer) = parse_focus_script_answer(&raw) else {
            return Ok(None);
        };
        Ok(Some(FocusTaskResponse {
            focused_block: answer.focused_block
                && (!exact
                    || (answer.block_id.as_deref() == rex_block
                        && answer.session_id.as_deref().is_some_and(|s| !s.is_empty())
                        && answer.window_id.as_deref().is_some_and(|w| !w.is_empty()))),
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
        }))
    }

    /// [`RexClient::focus_block`] with one `rex` command per step, for a `rex` that cannot
    /// run [`FOCUS_SCRIPT`].
    fn focus_by_steps(
        &self,
        rex_session: &str,
        rex_window: Option<&str>,
        rex_block: Option<&str>,
        exact: bool,
    ) -> Result<FocusTaskResponse, String> {
        // What the task recorded can be stale (a label from before the session existed, a
        // closed block) or partial (a session started by hand only knows its block), so go
        // by what Rex has now.
        let sessions = match self.list_sessions() {
            Ok(sessions) => sessions,
            Err(err) if rex_no_answer_error(&err) => {
                return Err("Rex did not answer in time. Try again.".into());
            }
            Err(_) => Vec::new(),
        };
        let target = if exact
            && sessions
                .iter()
                .flat_map(|s| &s.windows)
                .flat_map(|w| &w.block_ids)
                .filter(|b| Some(b.as_str()) == rex_block)
                .count()
                != 1
        {
            FocusTarget::default()
        } else {
            locate_focus_target(&sessions, rex_session, rex_window, rex_block)
        };
        let session_id = target.session_id.clone().unwrap_or_default();

        // Focusing a block also makes its tab the session's active one. With the block gone,
        // its tab is the closest thing left.
        let focused_block = match (&target.block_id, &target.window_id) {
            (Some(block), _) => self.query_rex(&["focus", "-s", &session_id, block]).is_ok(),
            (None, Some(window)) if !exact => {
                let _ = self.query_rex(&["window", "focus", "-s", &session_id, window]);
                false
            }
            (None, _) => false,
        };

        // Asking the app itself to switch session only works with Remote Control turned on
        // in Rex's settings. Otherwise the caller has to do it (`needs_app_activate`).
        let mut needs_app_activate = true;
        if (!exact || focused_block)
            && !session_id.is_empty()
            && let Ok(clients_raw) = self.query_rex(&["client", "ls", "--json"])
        {
            for client_id in parse_gui_client_ids(&clients_raw) {
                let select_session = format!("session_id={session_id}");
                let mut args = vec!["-C", &client_id, "do", "session.select", &select_session];
                let select_window = target.window_id.as_ref().map(|w| format!("window_id={w}"));
                if let Some(arg) = select_window.as_deref() {
                    args.push(arg);
                }
                if self.query_rex(&args).is_ok() {
                    needs_app_activate = false;
                    break;
                }
            }
        }

        Ok(FocusTaskResponse {
            focused_block,
            needs_app_activate,
            rex_session: session_id,
            rex_window: target
                .window_id
                .or_else(|| rex_window.map(ToString::to_string)),
            rex_block: target
                .block_id
                .or_else(|| rex_block.map(ToString::to_string)),
            rex_session_label: target.session_label,
        })
    }
}

/// Where a task lives in Rex right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusTarget {
    pub session_label: Option<String>,
    pub block_id: Option<String>,
    pub session_id: Option<String>,
    pub window_id: Option<String>,
}

/// Finds a task in the live Rex sessions. The block is the most exact thing a task knows,
/// so the session and window holding it win over what the task recorded; without it the
/// session is matched by id, then by label, and the window by id, then by label. A label
/// counts only when one session, or one window of the session, has it: Rex allows two
/// sessions with the same label, and the first of them is as likely the wrong one.
pub fn locate_focus_target(
    sessions: &[RexSessionInfo],
    rex_session: &str,
    rex_window: Option<&str>,
    rex_block: Option<&str>,
) -> FocusTarget {
    fn clean(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|v| !v.is_empty())
    }
    let block = clean(rex_block);
    let window = clean(rex_window);
    let session = clean(Some(rex_session));

    if let Some(block) = block {
        for sess in sessions {
            if let Some(win) = sess
                .windows
                .iter()
                .find(|w| w.block_ids.iter().any(|b| b == block))
            {
                return FocusTarget {
                    session_id: Some(sess.id.clone()),
                    session_label: Some(sess.label.clone()),
                    window_id: Some(win.id.clone()),
                    block_id: Some(block.to_string()),
                };
            }
        }
    }
    /// The one item `matches` picks, or none when it picks several.
    fn only<'a, T>(
        items: impl Iterator<Item = &'a T>,
        matches: impl Fn(&T) -> bool,
    ) -> Option<&'a T> {
        let mut found = items.filter(|item| matches(item));
        let first = found.next()?;
        found.next().is_none().then_some(first)
    }
    let Some(sess) = session.and_then(|wanted| {
        sessions
            .iter()
            .find(|s| s.id == wanted)
            .or_else(|| only(sessions.iter(), |s| s.label == wanted))
    }) else {
        return FocusTarget::default();
    };
    let win = window.and_then(|wanted| {
        sess.windows
            .iter()
            .find(|w| w.id == wanted)
            .or_else(|| only(sess.windows.iter(), |w| w.label.as_deref() == Some(wanted)))
    });
    FocusTarget {
        session_id: Some(sess.id.clone()),
        session_label: Some(sess.label.clone()),
        window_id: win.map(|w| w.id.clone()),
        block_id: None,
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

/// Reads `rex block call ... process`: a block whose program ended has a `last_exit` and no
/// `child`.
pub fn parse_block_process(raw: &str) -> Option<BlockProcess> {
    let value: Value = serde_json::from_str(raw.trim()).ok()?;
    let has_child = value.get("child").is_some_and(|c| !c.is_null());
    let has_exit = value.get("last_exit").is_some_and(|e| !e.is_null());
    match (has_child, has_exit) {
        (true, _) => Some(BlockProcess::Running),
        (false, true) => Some(BlockProcess::Exited),
        (false, false) => None,
    }
}

fn provider_cli_subcommand(provider: ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Claude => "claude",
        ProviderKind::Codex => "codex",
        ProviderKind::Antigravity => "agy",
    }
}

fn verify_model_wrapper(binary: &Path) -> Result<(), String> {
    let mut child = Command::new(binary)
        .args(["model-wrapper", "--probe"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| MODEL_WRAPPER_UNAVAILABLE)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(MODEL_WRAPPER_UNAVAILABLE.into()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(MODEL_WRAPPER_UNAVAILABLE.into());
            }
        }
    }
}

/// Resolves the `vapor` executable path: sibling of current exe, `~/.local/bin/vapor`,
/// `/opt/homebrew/bin/vapor`, or fallback `"vapor"`.
pub fn resolve_vapor_binary() -> String {
    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join("vapor");
        if is_executable_file(&sibling) {
            return sibling.to_string_lossy().into_owned();
        }
    }
    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        let local_bin = home.join(".local").join("bin").join("vapor");
        if is_executable_file(&local_bin) {
            return local_bin.to_string_lossy().into_owned();
        }
    }
    let homebrew = Path::new("/opt/homebrew/bin/vapor");
    if is_executable_file(homebrew) {
        return homebrew.to_string_lossy().into_owned();
    }
    "vapor".to_string()
}

/// The environment travels inside the command, because a pane gets a login shell's.
fn wrapper(id: &str, client: &str, daemon_url: Option<&str>) -> Vec<String> {
    let mut command = vec!["/usr/bin/env".into()];
    // OpenCode spends the person's money, so it refuses to start inside a session.
    if client != "opencode" {
        command.push(format!("VAPOR_TASK_ID={id}"));
    }
    command.extend(daemon_url.map(|url| format!("VAPOR_DAEMON_URL={url}")));
    command.extend([resolve_vapor_binary(), client.into()]);
    command.extend(["--task".into(), id.into()]);
    command
}

/// The command a pane runs, after Rex's own flags: `-- /usr/bin/env NAME=VALUE... vapor
/// <provider> --task <id>`. The environment travels in the command because every Rex
/// version runs it as given, while `--env` is rejected by older CLIs and dropped without a
/// word by an older server.
fn pane_command(
    task_id: &str,
    provider: ProviderKind,
    vapor_bin: &str,
    daemon_url: Option<&str>,
) -> Vec<String> {
    let mut command = vec![
        "--".to_string(),
        "/usr/bin/env".to_string(),
        format!("VAPOR_TASK_ID={task_id}"),
    ];
    if let Some(url) = daemon_url.map(str::trim).filter(|u| !u.is_empty()) {
        command.push(format!("VAPOR_DAEMON_URL={url}"));
    }
    command.extend([
        vapor_bin.to_string(),
        provider_cli_subcommand(provider).to_string(),
        "--task".to_string(),
        task_id.to_string(),
    ]);
    command
}

/// Builds the `rex session new` argv. Only the opaque `task_id` is passed — never prompts or secrets.
pub fn build_create_session_args(
    label: &str,
    cwd: &str,
    window_label: &str,
    task_id: &str,
    provider: ProviderKind,
    vapor_bin: &str,
    daemon_url: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "session".to_string(),
        "new".to_string(),
        "--json".to_string(),
        label.to_string(),
        "--window".to_string(),
        window_label.to_string(),
        "--cwd".to_string(),
        cwd.to_string(),
        "--keep-open".to_string(),
    ];
    args.extend(pane_command(task_id, provider, vapor_bin, daemon_url));
    args
}

/// Builds the `rex window new` argv. Only the opaque `task_id` is passed — never prompts or secrets.
pub fn build_create_window_args(
    session_id: &str,
    cwd: &str,
    window_label: &str,
    task_id: &str,
    provider: ProviderKind,
    vapor_bin: &str,
    daemon_url: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "window".to_string(),
        "new".to_string(),
        "--json".to_string(),
        "-s".to_string(),
        session_id.to_string(),
        window_label.to_string(),
        "--cwd".to_string(),
        cwd.to_string(),
        "--keep-open".to_string(),
        "--focus=false".to_string(),
    ];
    args.extend(pane_command(task_id, provider, vapor_bin, daemon_url));
    args
}

/// Builds the top-level `rex split` argv. Only the opaque `task_id` is passed — never prompts or secrets.
#[allow(clippy::too_many_arguments)]
pub fn build_split_block_args(
    session_id: &str,
    anchor_block_id: &str,
    direction: SplitDirection,
    cwd: &str,
    pane_label: &str,
    task_id: &str,
    provider: ProviderKind,
    vapor_bin: &str,
    daemon_url: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "split".to_string(),
        "--json".to_string(),
        "-s".to_string(),
        session_id.to_string(),
        "--block".to_string(),
        anchor_block_id.to_string(),
        "--split".to_string(),
        direction.as_rex_arg().to_string(),
        "--cwd".to_string(),
        cwd.to_string(),
        "--label".to_string(),
        pane_label.to_string(),
        "--keep-open".to_string(),
        "--focus=false".to_string(),
    ];
    if direction.added_percent() != 50 {
        args.push(format!("--ratio={}", direction.added_percent()));
    }
    args.extend(pane_command(task_id, provider, vapor_bin, daemon_url));
    args
}

/// Where a `rex` binary may live, best first: each `PATH` directory in order (inside Rex
/// that is the copy the running server came from, so it always speaks the server's
/// version), then the copy inside the macOS app bundle.
pub fn rex_binary_candidates(path_var: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = path_var
        .map(|paths| env::split_paths(paths).map(|dir| dir.join("rex")).collect())
        .unwrap_or_default();
    candidates.push(PathBuf::from(MACOS_REX_APP_BINARY));
    candidates
}

/// Picks the first candidate that is an executable file.
pub fn select_rex_binary(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|c| is_executable_file(c)).cloned()
}

/// Searches `PATH` and the standard macOS Rex.app bundle location for the `rex` binary.
pub fn find_rex_binary() -> Option<PathBuf> {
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

fn parse_windows_array(item: &Value) -> Vec<RexWindowInfo> {
    let mut windows = Vec::new();
    let Some(win_arr) = item.get("windows").and_then(Value::as_array) else {
        return windows;
    };
    for win in win_arr {
        let Some(win_id) = win
            .get("window_id")
            .or_else(|| win.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
        else {
            continue;
        };
        let win_label = win
            .get("label")
            .or_else(|| win.get("name"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let mut block_ids = Vec::new();
        let mut slots = Vec::new();
        if let Some(layers) = win.get("layers").and_then(Value::as_array) {
            // `rex session inspect`: each layer lists its blocks and, for tiled layers, the
            // split tree with every block's rectangle.
            for layer in layers {
                if let Some(layout) = layer.get("layout") {
                    collect_layout_slots(layout, &mut slots, 0);
                }
            }
            block_ids.extend(slots.iter().map(|slot| slot.block_id.clone()));
            for layer in layers {
                for block in layer
                    .get("blocks")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(id) = block.get("block_id").and_then(Value::as_str)
                        && !block_ids.iter().any(|known| known == id)
                    {
                        block_ids.push(id.to_string());
                    }
                }
            }
        } else if let Some(ids) = win.get("block_ids").and_then(Value::as_array) {
            for b in ids {
                if let Some(s) = b.as_str() {
                    block_ids.push(s.to_string());
                }
            }
        } else if let Some(blocks) = win.get("blocks").and_then(Value::as_array) {
            for b in blocks {
                if let Some(s) = b
                    .get("block_id")
                    .or_else(|| b.get("id"))
                    .and_then(Value::as_str)
                {
                    block_ids.push(s.to_string());
                }
            }
        }
        windows.push(RexWindowInfo {
            slots,
            id: win_id,
            label: win_label,
            block_ids,
        });
    }
    windows
}

/// Walks a Rex layout tree in layout order, recording each block's rectangle in thousandths
/// of its window.
fn collect_layout_slots(node: &Value, slots: &mut Vec<RexBlockSlot>, depth: usize) {
    if depth > 64 {
        return;
    }
    if let Some(block_id) = node.get("block_id").and_then(Value::as_str) {
        let rect: Vec<u16> = node
            .get("rect")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .map(|part| {
                        let thousandths = (part.as_f64().unwrap_or(0.0) * 1000.0).round();
                        thousandths.clamp(0.0, 1000.0) as u16
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let [x, y, w, h] = rect[..] {
            slots.push(RexBlockSlot {
                block_id: block_id.to_string(),
                x,
                y,
                w,
                h,
                reusable: false,
            });
        }
        return;
    }
    if let Some(split) = node.get("split") {
        for side in ["before", "after"] {
            if let Some(child) = split.get(side) {
                collect_layout_slots(child, slots, depth + 1);
            }
        }
    }
}

/// Parses `rex session ls --json` output into `Vec<RexSessionInfo>`.
pub fn parse_sessions_json(raw: &str) -> Result<Vec<RexSessionInfo>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let value: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid rex sessions JSON: {e}"))?;
    let items = if let Some(arr) = value.as_array() {
        arr.as_slice()
    } else if let Some(arr) = value.get("sessions").and_then(Value::as_array) {
        arr.as_slice()
    } else {
        return Ok(Vec::new());
    };

    let mut sessions = Vec::with_capacity(items.len());
    for item in items {
        let Some(id) = item
            .get("session_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
        else {
            continue;
        };
        let label = item
            .get("label")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string();
        let cwd = item
            .get("cwd")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let windows = parse_windows_array(item);

        sessions.push(RexSessionInfo {
            id,
            label,
            cwd,
            windows,
        });
    }
    Ok(sessions)
}

/// Parses `rex session inspect <id> --json` output into `(cwd, windows)`.
pub fn parse_session_inspect_json(
    raw: &str,
) -> Result<(Option<String>, Vec<RexWindowInfo>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((None, Vec::new()));
    }
    let value: Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("invalid rex session inspect JSON: {e}"))?;
    let target = value.get("session").unwrap_or(&value);
    let cwd = target
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string);
    let windows = parse_windows_array(target);
    Ok((cwd, windows))
}

fn parse_spawn_result(
    raw: &str,
    fallback_session: &str,
    fallback_window: Option<&str>,
) -> RexSpawnResult {
    let parsed: Option<Value> = serde_json::from_str(raw.trim()).ok();
    let initial_window = parsed
        .as_ref()
        .and_then(|v| v.get("initial_windows"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first());

    let session_id = parsed
        .as_ref()
        .and_then(|v| {
            v.get("session_id")
                .or_else(|| v.get("session").and_then(|s| s.get("id")))
                .or_else(|| v.get("id"))
                .map(|id| id.as_str().unwrap_or_default())
        })
        .unwrap_or(fallback_session)
        .to_string();

    let window_id = parsed
        .as_ref()
        .and_then(|v| {
            v.get("window_id")
                .or_else(|| v.get("window").and_then(|w| w.get("id")))
                .or_else(|| initial_window.and_then(|w| w.get("window_id").or_else(|| w.get("id"))))
                .map(|id| id.as_str().unwrap_or_default())
        })
        .map(ToString::to_string)
        .or_else(|| fallback_window.map(ToString::to_string));

    let block_id = parsed
        .as_ref()
        .and_then(|v| {
            v.get("block_id")
                .or_else(|| v.get("block").and_then(|b| b.get("id")))
                .or_else(|| {
                    v.get("block_ids")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                })
                .or_else(|| {
                    initial_window
                        .and_then(|w| w.get("block_ids"))
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                })
                .or_else(|| {
                    initial_window
                        .and_then(|w| w.get("blocks"))
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(|b| b.get("block_id").or_else(|| b.get("id")))
                })
                .and_then(Value::as_str)
        })
        .map(ToString::to_string);

    RexSpawnResult {
        session_id,
        window_id,
        block_id,
    }
}

fn is_cli_client(item: &Value) -> bool {
    if item.get("is_cli").and_then(Value::as_bool) == Some(true)
        || item.get("cli").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    for key in ["kind", "type", "client_kind", "client_type", "role"] {
        if let Some(val) = item.get(key).and_then(Value::as_str) {
            let lower = val.trim().to_ascii_lowercase();
            if lower == "cli"
                || lower == "rex-cli"
                || lower == "command_line"
                || lower == "command-line"
                || lower.starts_with("cli:")
            {
                return true;
            }
        }
    }
    for key in ["name", "product", "app", "program", "client_name"] {
        if let Some(val) = item.get(key).and_then(Value::as_str) {
            let lower = val.trim().to_ascii_lowercase();
            if lower == "rex" || lower == "rex-cli" || lower == "cli" {
                return true;
            }
        }
    }
    false
}

/// Parses `rex client ls --json` output and returns non-CLI (GUI/app) client IDs. An app
/// on this machine (a Unix socket peer) comes before an app on another device, which
/// would switch a screen nobody here is looking at; otherwise the order is Rex's.
pub fn parse_gui_client_ids(raw: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(raw.trim()) else {
        return Vec::new();
    };
    let Some(arr) = value
        .as_array()
        .or_else(|| value.get("clients").and_then(Value::as_array))
    else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    let mut elsewhere = Vec::new();
    for item in arr {
        // Current Rex describes a client under `info`; a connection without one is not a
        // window anyone looks at.
        if let Some(info) = item.get("info") {
            if info.get("kind").and_then(Value::as_str) != Some("app") {
                continue;
            }
        } else if item.get("principal").is_some() || is_cli_client(item) {
            continue;
        }
        let Some(id) = item
            .get("client_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let transport = item
            .get("principal")
            .and_then(|principal| principal.get("transport"))
            .and_then(Value::as_str);
        match transport {
            Some(transport) if transport != "unix" => elsewhere.push(id.to_string()),
            _ => ids.push(id.to_string()),
        }
    }
    ids.extend(elsewhere);
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_args_match_real_rex_flags_and_only_pass_opaque_task_id() {
        let sess_args = build_create_session_args(
            "vapor",
            "/Users/dev/src/vapor",
            "ci",
            "task-99",
            ProviderKind::Claude,
            "/usr/local/bin/vapor",
            Some("http://127.0.0.1:9999"),
        );
        assert_eq!(
            sess_args,
            vec![
                "session",
                "new",
                "--json",
                "vapor",
                "--window",
                "ci",
                "--cwd",
                "/Users/dev/src/vapor",
                "--keep-open",
                "--",
                "/usr/bin/env",
                "VAPOR_TASK_ID=task-99",
                "VAPOR_DAEMON_URL=http://127.0.0.1:9999",
                "/usr/local/bin/vapor",
                "claude",
                "--task",
                "task-99",
            ]
        );
        assert!(!sess_args.contains(&"--label".to_string()));
        assert!(!sess_args.contains(&"--window-label".to_string()));
        assert!(!sess_args.contains(&"--block-label".to_string()));
        assert!(!sess_args.contains(&"--focus=false".to_string()));

        let win_args = build_create_window_args(
            "sess-1",
            "/Users/dev/src/vapor",
            "ci-2",
            "task-100",
            ProviderKind::Codex,
            "vapor",
            None,
        );
        assert_eq!(
            win_args,
            vec![
                "window",
                "new",
                "--json",
                "-s",
                "sess-1",
                "ci-2",
                "--cwd",
                "/Users/dev/src/vapor",
                "--keep-open",
                "--focus=false",
                "--",
                "/usr/bin/env",
                "VAPOR_TASK_ID=task-100",
                "vapor",
                "codex",
                "--task",
                "task-100",
            ]
        );
        assert!(!win_args.contains(&"--label".to_string()));
        assert!(!win_args.contains(&"--block-label".to_string()));

        let split_args = build_split_block_args(
            "sess-1",
            "blk-1",
            SplitDirection::Below,
            "/Users/dev/src/vapor",
            "fix-lint",
            "task-101",
            ProviderKind::Antigravity,
            "/opt/homebrew/bin/vapor",
            Some("unix:///tmp/vapord.sock"),
        );
        assert_eq!(
            split_args,
            vec![
                "split",
                "--json",
                "-s",
                "sess-1",
                "--block",
                "blk-1",
                "--split",
                "below",
                "--cwd",
                "/Users/dev/src/vapor",
                "--label",
                "fix-lint",
                "--keep-open",
                "--focus=false",
                "--",
                "/usr/bin/env",
                "VAPOR_TASK_ID=task-101",
                "VAPOR_DAEMON_URL=unix:///tmp/vapord.sock",
                "/opt/homebrew/bin/vapor",
                "agy",
                "--task",
                "task-101",
            ]
        );

        // `--env` exists only in newer Rex CLIs, and an older server drops it silently, so
        // no Rex flag carries the environment.
        for args in [&sess_args, &win_args, &split_args] {
            let rex_flags = args.iter().take_while(|arg| *arg != "--");
            assert!(!rex_flags.clone().any(|arg| arg == "--env"), "{args:?}");
        }
    }

    /// `rex session inspect --json` as Rex 0.1.0-preview.25 prints it for a window tiled as
    /// a 2×2 grid (ids shortened).
    const REAL_INSPECT_GRID: &str = r#"{
      "revision": 15,
      "session_id": "session:01a2",
      "label": "vapor",
      "active_window_id": "window:w1",
      "windows": [
        {
          "window_id": "window:w1",
          "label": "main",
          "focused_block_id": "block:b3",
          "layers": [
            {
              "layer_id": "layer:l1",
              "kind": "tiled",
              "bounds": [0, 0, 1, 1],
              "layout": {
                "rect": [0, 0, 1, 1],
                "split": {
                  "split_id": "split:s1",
                  "direction": "horizontal",
                  "ratio": 0.5,
                  "before": {
                    "rect": [0, 0, 0.5, 1],
                    "split": {
                      "split_id": "split:s2",
                      "direction": "vertical",
                      "ratio": 0.5,
                      "before": {"rect": [0, 0, 0.5, 0.5], "block_id": "block:b1"},
                      "after": {"rect": [0, 0.5, 0.5, 0.5], "block_id": "block:b3"}
                    }
                  },
                  "after": {
                    "rect": [0.5, 0, 0.5, 1],
                    "split": {
                      "split_id": "split:s3",
                      "direction": "vertical",
                      "ratio": 0.5,
                      "before": {"rect": [0.5, 0, 0.5, 0.5], "block_id": "block:b2"},
                      "after": {"rect": [0.5, 0.5, 0.5, 0.5], "block_id": "block:b4"}
                    }
                  }
                }
              },
              "blocks": [
                {"block_id": "block:b1", "label": "shell"},
                {"block_id": "block:b3", "label": "three"},
                {"block_id": "block:b2", "label": "two"},
                {"block_id": "block:b4", "label": "four"}
              ]
            }
          ]
        },
        {
          "window_id": "window:w2",
          "label": "main-2",
          "focused_block_id": "block:b5",
          "layers": [
            {
              "layer_id": "layer:l2",
              "kind": "tiled",
              "bounds": [0, 0, 1, 1],
              "layout": {"rect": [0, 0, 1, 1], "block_id": "block:b5"},
              "blocks": [{"block_id": "block:b5", "label": "shell"}]
            }
          ]
        }
      ],
      "clients": []
    }"#;

    #[test]
    fn parses_the_layout_rex_really_reports() {
        let (cwd, windows) = parse_session_inspect_json(REAL_INSPECT_GRID).expect("parse");
        assert_eq!(cwd, None);
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label.as_deref(), Some("main"));
        assert_eq!(
            windows[0].block_ids,
            vec!["block:b1", "block:b3", "block:b2", "block:b4"],
            "blocks come in layout order"
        );
        let rects: Vec<_> = windows[0]
            .slots
            .iter()
            .map(|s| (s.block_id.as_str(), s.x, s.y, s.w, s.h))
            .collect();
        assert_eq!(
            rects,
            vec![
                ("block:b1", 0, 0, 500, 500),
                ("block:b3", 0, 500, 500, 500),
                ("block:b2", 500, 0, 500, 500),
                ("block:b4", 500, 500, 500, 500),
            ]
        );
        assert_eq!(windows[1].block_ids, vec!["block:b5"]);
        assert_eq!(windows[1].slots.len(), 1);
        assert_eq!((windows[1].slots[0].w, windows[1].slots[0].h), (1000, 1000));
    }

    #[test]
    fn finds_a_task_in_live_sessions_by_block_then_session_then_label() {
        let (_, windows) = parse_session_inspect_json(REAL_INSPECT_GRID).unwrap();
        let sessions = vec![RexSessionInfo {
            id: "session:01a2".into(),
            label: "vapor".into(),
            cwd: None,
            windows,
        }];
        // A session started by hand knows only its block.
        let by_block = locate_focus_target(&sessions, "", None, Some("block:b4"));
        assert_eq!(by_block.session_id.as_deref(), Some("session:01a2"));
        assert_eq!(by_block.session_label.as_deref(), Some("vapor"));
        assert_eq!(by_block.window_id.as_deref(), Some("window:w1"));
        assert_eq!(by_block.block_id.as_deref(), Some("block:b4"));

        // The block is gone: the recorded window is the closest thing left.
        let by_window = locate_focus_target(
            &sessions,
            "session:01a2",
            Some("window:w2"),
            Some("block:gone"),
        );
        assert_eq!(by_window.window_id.as_deref(), Some("window:w2"));
        assert_eq!(by_window.block_id, None);

        // A task that never got its ids recorded still has labels.
        let by_label = locate_focus_target(&sessions, "vapor", Some("main-2"), None);
        assert_eq!(by_label.session_id.as_deref(), Some("session:01a2"));
        assert_eq!(by_label.window_id.as_deref(), Some("window:w2"));

        assert_eq!(
            locate_focus_target(&sessions, "session:closed", None, Some("block:gone")),
            FocusTarget::default()
        );
    }

    /// Rex allows two sessions with one label, and Vapor labels a session after its
    /// project. The first of them is as likely the wrong one, so a label that two share
    /// finds neither; the pane still finds its own.
    #[test]
    fn a_label_two_sessions_share_finds_neither() {
        let window = |id: &str, label: &str, block: &str| RexWindowInfo {
            id: id.into(),
            label: Some(label.into()),
            block_ids: vec![block.into()],
            slots: Vec::new(),
        };
        let session = |id: &str, windows: Vec<RexWindowInfo>| RexSessionInfo {
            id: id.into(),
            label: "vapor".into(),
            cwd: None,
            windows,
        };
        let sessions = vec![
            session("session:one", vec![window("window:a", "main", "block:a")]),
            session(
                "session:two",
                vec![
                    window("window:b", "main", "block:b"),
                    window("window:c", "main", "block:c"),
                ],
            ),
        ];
        assert_eq!(
            locate_focus_target(&sessions, "vapor", Some("main"), None),
            FocusTarget::default()
        );
        let by_block = locate_focus_target(&sessions, "vapor", Some("main"), Some("block:c"));
        assert_eq!(by_block.session_id.as_deref(), Some("session:two"));
        assert_eq!(by_block.window_id.as_deref(), Some("window:c"));

        // By id the session is found; of its two tabs labelled alike, neither is picked.
        let by_id = locate_focus_target(&sessions, "session:two", Some("main"), None);
        assert_eq!(by_id.session_id.as_deref(), Some("session:two"));
        assert_eq!(by_id.window_id, None);
    }

    #[test]
    fn a_rex_app_on_this_machine_is_asked_before_one_elsewhere() {
        let raw = r#"{"clients":[
            {"client_id":"client:phone","info":{"kind":"app","platform":"ios"},
             "principal":{"kind":"user","transport":"tailnet"}},
            {"client_id":"client:cli","info":{"kind":"cli"},
             "principal":{"kind":"peer","transport":"unix"}},
            {"client_id":"client:mac","info":{"kind":"app","platform":"macos"},
             "principal":{"kind":"peer","transport":"unix"}}
        ]}"#;
        assert_eq!(
            parse_gui_client_ids(raw),
            vec!["client:mac".to_string(), "client:phone".to_string()]
        );
    }

    #[test]
    fn only_complete_write_receipts_can_identify_labels_for_recovery() {
        assert_eq!(
            confirmed_labels(br#"{"labels":2,"written":[2,0]}"#, 3),
            Some(PaneLabels {
                written: vec![2, 0],
                ..Default::default()
            })
        );
        assert_eq!(
            confirmed_labels(br#"{"labels":0,"matched":[1]}"#, 2),
            Some(PaneLabels {
                matched: vec![1],
                ..Default::default()
            })
        );
        for invalid in [
            "{}",
            r#"{"labels":1,"written":[0],"matched":[0]}"#,
            r#"{"labels":0,"matched":[2]}"#,
            r#"{"labels":0,"matched":[1,1]}"#,
            r#"{"labels":2,"written":[0]}"#,
            r#"{"labels":2,"written":[0,0]}"#,
            r#"{"labels":1,"written":[2]}"#,
            r#"{"labels":1,"written":[-1]}"#,
            r#"{"labels":1,"written":[0]"#,
        ] {
            assert!(confirmed_labels(invalid.as_bytes(), 2).is_none());
        }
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

    #[test]
    fn reads_whether_a_block_program_ended() {
        assert_eq!(
            parse_block_process(r#"{"last_exit":{"exit_code":0},"home":"/Users/dev"}"#),
            Some(BlockProcess::Exited)
        );
        assert_eq!(
            parse_block_process(
                r#"{"last_exit":null,"child":{"pid":19053,"name":"sleep"},"home":"/Users/dev"}"#
            ),
            Some(BlockProcess::Running)
        );
        assert_eq!(parse_block_process(r#"{"home":"/Users/dev"}"#), None);
        assert_eq!(parse_block_process("Error: block target not found"), None);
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

    #[test]
    fn parses_real_rex_session_window_split_and_inspect_json() {
        // rex session new --json shape
        let sess_spawn = parse_spawn_result(
            r#"{
                "session_id": "session:aaa",
                "initial_windows": [{
                    "window_id": "window:bbb",
                    "block_ids": ["block:ccc"]
                }]
            }"#,
            "fallback",
            Some("ci"),
        );
        assert_eq!(sess_spawn.session_id, "session:aaa");
        assert_eq!(sess_spawn.window_id.as_deref(), Some("window:bbb"));
        assert_eq!(sess_spawn.block_id.as_deref(), Some("block:ccc"));

        // rex window new --json shape
        let win_spawn = parse_spawn_result(
            r#"{"window_id":"window:ddd","block_ids":["block:eee"]}"#,
            "session:aaa",
            Some("ci-2"),
        );
        assert_eq!(win_spawn.session_id, "session:aaa");
        assert_eq!(win_spawn.window_id.as_deref(), Some("window:ddd"));
        assert_eq!(win_spawn.block_id.as_deref(), Some("block:eee"));

        // rex split --json shape
        let split_spawn = parse_spawn_result(
            r#"{"block_ids":["block:fff"]}"#,
            "session:aaa",
            Some("window:ddd"),
        );
        assert_eq!(split_spawn.session_id, "session:aaa");
        assert_eq!(split_spawn.window_id.as_deref(), Some("window:ddd"));
        assert_eq!(split_spawn.block_id.as_deref(), Some("block:fff"));

        // rex session inspect --json shape
        let (cwd, windows) = parse_session_inspect_json(
            r#"{
                "session_id": "session:aaa",
                "cwd": "/Users/dev/src/vapor",
                "windows": [{
                    "window_id": "window:bbb",
                    "label": "ci",
                    "block_ids": ["block:ccc", "block:fff"]
                }]
            }"#,
        )
        .expect("parse inspect");
        assert_eq!(cwd.as_deref(), Some("/Users/dev/src/vapor"));
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].id, "window:bbb");
        assert_eq!(windows[0].label.as_deref(), Some("ci"));
        assert_eq!(windows[0].block_ids, vec!["block:ccc", "block:fff"]);
    }

    #[test]
    fn parses_gui_client_ids_and_skips_cli_clients() {
        let json = r#"{
            "clients": [
                {"client_id": "client:cli-1", "kind": "cli", "name": "rex"},
                {"client_id": "client:cli-2", "is_cli": true},
                {"client_id": "client:gui-1", "kind": "app", "name": "Rex.app"},
                {"id": "client:gui-2", "type": "gui"}
            ]
        }"#;
        assert_eq!(
            parse_gui_client_ids(json),
            vec!["client:gui-1".to_string(), "client:gui-2".to_string()]
        );
        assert!(parse_gui_client_ids("[]").is_empty());

        // What Rex really lists: the app, a second connection of the app without a
        // description, and the CLI asking.
        let real = r#"{"clients": [
            {"client_id": "client:app", "info": {"kind": "app", "platform": "macos", "name": "Rex"},
             "principal": {"kind": "peer", "pid": 10654}, "session_ids": ["session:1"]},
            {"client_id": "client:bare", "principal": {"kind": "peer", "pid": 10654}},
            {"client_id": "client:cli", "info": {"kind": "cli", "name": "rex"},
             "principal": {"kind": "peer", "pid": 53765}}
        ]}"#;
        assert_eq!(parse_gui_client_ids(real), vec!["client:app".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "after the timed run: starts fake rex script processes (scripts/long-tests.sh)"]
    fn cli_rex_client_list_sessions_inspects_and_focus_skips_cli_clients() {
        let dir =
            std::env::temp_dir().join(format!("vapor-rex-client-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log_file = dir.join("calls.log");
        let fake_rex = dir.join("rex");

        let script = format!(
            r#"#!/bin/sh
echo "$*" >> "{log}"
case "$1 $2" in
  "session ls")
    echo '{{"sessions":[{{"session_id":"sess:1","label":"vapor"}}]}}'
    ;;
  "session inspect")
    echo '{{"session_id":"sess:1","cwd":"/tmp/vapor","windows":[{{"window_id":"win:1","label":"ci","block_ids":["blk:1"]}}]}}'
    ;;
  "focus -s")
    test ! -f "{stop}" || exit 1
    exit 0
    ;;
  "client ls")
    echo '{{"clients":[{{"client_id":"cli:self","kind":"cli"}},{{"client_id":"gui:dead","kind":"app"}},{{"client_id":"gui:live","kind":"app"}}]}}'
    ;;
  "-C gui:dead")
    exit 1
    ;;
  "-C gui:live")
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#,
            log = log_file.display(),
            stop = dir.join("deny-focus").display()
        );
        vapor_test_support::write_executable(&fake_rex, script, 0o755);

        let client = CliRexClient::with_binary(fake_rex);
        let sessions = client.list_sessions().expect("list_sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "sess:1");
        assert_eq!(sessions[0].cwd.as_deref(), Some("/tmp/vapor"));
        assert_eq!(sessions[0].windows.len(), 1);
        assert_eq!(sessions[0].windows[0].id, "win:1");
        assert_eq!(sessions[0].windows[0].block_ids, vec!["blk:1"]);

        let focus = client
            .focus_block("sess:1", Some("win:1"), Some("blk:1"))
            .expect("focus_block");
        assert!(focus.focused_block);
        assert!(!focus.needs_app_activate);
        assert_eq!(focus.rex_session, "sess:1");
        assert_eq!(focus.rex_session_label.as_deref(), Some("vapor"));

        // Focusing a task whose Rex session was closed reports an empty rex_session.
        let missing = client
            .focus_block("sess:closed", Some("win:gone"), Some("blk:gone"))
            .expect("focus_block for closed session");
        assert!(!missing.focused_block);
        assert!(missing.needs_app_activate);
        assert_eq!(missing.rex_session, "");
        assert_eq!(missing.rex_session_label, None);

        let log = std::fs::read_to_string(&log_file).unwrap();
        // This fake `rex` cannot run the focus script, so each step ran as a command.
        assert!(log.contains("do -e "));
        assert!(log.contains("session ls --json --autostart=false --timeout=2s"));
        assert!(log.contains("session inspect sess:1 --json --autostart=false --timeout=2s"));
        assert!(log.contains("focus -s sess:1 blk:1 --autostart=false --timeout=2s"));
        assert!(!log.contains("-C cli:self"));
        assert!(log.contains("-C gui:dead do session.select session_id=sess:1 window_id=win:1"));
        assert!(log.contains("-C gui:live do session.select session_id=sess:1 window_id=win:1"));

        // Compatibility path without Lua. A denied or missing block must
        // never redirect the person to the tab, session, or another client.
        assert!(client.focus_exact_block("blk:1").unwrap().focused_block);
        std::fs::write(dir.join("deny-focus"), "").unwrap();
        std::fs::write(&log_file, "").unwrap();
        for id in ["blk:1", "blk:gone"] {
            assert!(!client.focus_exact_block(id).unwrap().focused_block);
        }
        let denied = std::fs::read_to_string(&log_file).unwrap();
        assert!(denied.contains("focus -s sess:1 blk:1"));
        assert!(!denied.lines().any(|s| s.starts_with("window focus ")
            || s.starts_with("client ls ")
            || s.starts_with("-C ")));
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
        vapor_test_support::write_executable(
            &bin,
            script.replace("{dir}", &dir.to_string_lossy()),
            0o755,
        );
        (dir, bin)
    }

    /// Each fake `inspect` answers only once all three have started, so the list comes
    /// back whole only when the sessions are inspected together. One after another, the
    /// first would give up and the sessions would come back without their windows.
    #[cfg(unix)]
    #[test]
    #[ignore = "after the timed run: polls until three script processes overlap (scripts/long-tests.sh)"]
    fn list_sessions_inspects_sessions_together() {
        let (dir, bin) = fake_rex(
            "together",
            r#"#!/bin/sh
case "$1 $2" in
  "session ls")
    echo '{"sessions":[{"session_id":"sess:a","label":"a"},{"session_id":"sess:b","label":"b"},{"session_id":"sess:c","label":"c"}]}'
    ;;
  "session inspect")
    : > "{dir}/started-$3"
    i=0
    while [ "$(ls "{dir}" | grep -c '^started-')" -lt 3 ] && [ "$i" -lt 150 ]; do
      sleep 0.01
      i=$((i + 1))
    done
    [ "$(ls "{dir}" | grep -c '^started-')" -ge 3 ] || exit 1
    echo "{\"session_id\":\"$3\",\"cwd\":\"/tmp/$3\",\"windows\":[{\"window_id\":\"win:$3\",\"label\":\"w\",\"block_ids\":[\"blk:$3\"]}]}"
    ;;
  *)
    exit 1
    ;;
esac
"#,
        );
        let sessions = CliRexClient::with_binary(bin)
            .list_sessions()
            .expect("list_sessions");
        let seen: Vec<_> = sessions
            .iter()
            .map(|s| {
                (
                    s.id.as_str(),
                    s.cwd.clone().unwrap_or_default(),
                    s.windows.iter().map(|w| w.id.clone()).collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            vec![
                (
                    "sess:a",
                    "/tmp/sess:a".to_string(),
                    vec!["win:sess:a".to_string()]
                ),
                (
                    "sess:b",
                    "/tmp/sess:b".to_string(),
                    vec!["win:sess:b".to_string()]
                ),
                (
                    "sess:c",
                    "/tmp/sess:c".to_string(),
                    vec!["win:sess:c".to_string()]
                ),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `rex` process that never answers is stopped when its time is up, and the query
    /// fails. Left alone, the query (and the dispatch or project list waiting on it)
    /// lasts as long as the process. Time is up here once the fake `rex` has started.
    #[cfg(unix)]
    #[test]
    #[ignore = "after the timed run: polls and stops a hung fake rex script (scripts/long-tests.sh)"]
    fn a_rex_query_that_never_answers_is_stopped_at_the_deadline() {
        let (dir, bin) = fake_rex(
            "hung",
            r#"#!/bin/sh
case "$1 $2" in
  "session ls")
    echo '{"sessions":[{"session_id":"sess:1","label":"vapor"}]}'
    ;;
  *)
    : > "{dir}/hung-$$"
    : > "{dir}/started"
    exec sleep 30
    ;;
esac
"#,
        );
        let client = CliRexClient::with_binary(bin)
            .with_query_deadline(QueryDeadline::WhenExists(dir.join("started")));

        // The session is listed: only its windows are unknown.
        let sessions = client.list_sessions().expect("list_sessions");
        assert_eq!(sessions.len(), 1);
        assert!(sessions[0].windows.is_empty());

        let err = client
            .block_exists("blk:1")
            .expect_err("a hung query fails");
        assert!(rex_no_answer_error(&err), "{err}");
        assert!(!block_missing_error(&err), "{err}");

        // The hung processes were stopped, not left behind.
        let hung: Vec<i32> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| {
                e.file_name()
                    .to_string_lossy()
                    .strip_prefix("hung-")?
                    .parse()
                    .ok()
            })
            .collect();
        assert!(!hung.is_empty());
        for pid in hung {
            let alive = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success();
            assert!(!alive, "rex process {pid} outlived its deadline");
        }
        let _ = std::fs::remove_dir_all(&dir);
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
        assert_eq!(read("script"), FOCUS_SCRIPT);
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

    #[cfg(unix)]
    mod missing_replies {
        use super::*;

        #[tokio::test]
        #[ignore = "after the timed run: starts a fake Rex client (scripts/long-tests.sh)"]
        async fn pane_titles_only_cross_stdin_and_a_failure_never_replays_swaps() {
            let (dir, bin) = fake_rex(
                "label-pipe",
                r#"#!/bin/sh
printf '%s\n' "$@" >> "{dir}/args"
cat >> "{dir}/stdin"
exit 1
"#,
            );
            let client = CliRexClient::with_binary(bin);
            let panes = [RexPane {
                block: "block:private".into(),
                title: Some("Review café menus".into()),
                pid: 197,
                rank: Some(0),
                previous: None,
            }];
            let written = client.present_panes(&panes).await;
            assert_eq!(written, PaneLabels::default());
            let args = std::fs::read_to_string(dir.join("args")).unwrap();
            assert!(args.starts_with("do\n-e\n"));
            assert!(args.contains("\n--args\n-\n"));
            assert!(args.contains("\n--autostart=false\n"));
            assert!(
                !args.contains(panes[0].title.as_deref().unwrap())
                    && !args.contains(&panes[0].block)
            );
            let body = std::fs::read(dir.join("stdin")).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                serde_json::json!({"panes":[{"block":"block:private","title":"Review café menus","pid":197,"rank":0}]})
            );
            let _ = std::fs::remove_dir_all(dir);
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

        #[test]
        #[ignore = "after the timed run: polls and stops a hung fake rex script (scripts/long-tests.sh)"]
        fn an_unresponsive_initial_resume_leaves_the_launch_uncertain() {
            let (dir, bin) = fake_rex(
                "resume-initial-hung",
                r#"#!/bin/sh
if [ "$1 $2 $3" = "api call server.status" ]; then
    echo '{"api_revision":25}'
    exit 0
fi
[ "$1 $2 $3" = "api call session.create" ] || exit 3
case "$4" in *'"native-resume-wrapper","resume-hung"'*) ;; *) exit 4 ;; esac
case "$4" in *'"label":"Vapor resume-hung"'*) ;; *) exit 5 ;; esac
: > "{dir}/started"
sleep 1
printf '%s\n' '{"session_id":"sess","initial_windows":[{"block_ids":["pane"],"window_id":"win"}]}'
"#,
            );
            let client = CliRexClient::with_binary(bin)
                .with_query_deadline(QueryDeadline::WhenExists(dir.join("started")));
            let plan = RoutePlan {
                project: "proj".into(),
                cwd: "/proj".into(),
                session_label: "proj".into(),
                window_label: "work".into(),
                pane_label: "resume".into(),
                placement: RoutePlacement::NewSession,
            };
            let error = client.spawn_resumed_task(&plan, "resume-hung").unwrap_err();
            assert!(rex_no_answer_error(&error), "{error}");
            let _ = std::fs::remove_dir_all(dir);
        }

        #[test]
        #[ignore = "after the timed run: starts fake rex script processes (scripts/long-tests.sh)"]
        fn a_recorded_launch_recovers_the_same_request_on_the_same_rex_instance() {
            let (dir, bin) = fake_rex(
                "dispatch-replay",
                r#"#!/bin/sh
case "$1 $2 $3" in
  'api call server.status')
    echo '{"api_revision":31,"instance_id":"instance-1"}'
    exit 0 ;;
esac
echo "$1" >> "{dir}/calls"
[ "$1 $2" = "do -e" ] || exit 3
case "$5" in
    *'"instance":"instance-1"'*'"session.create"'*'"idempotency_key":"task-123-1"'*) ;;
    *) exit 4 ;;
esac
if [ -e "{dir}/request" ]; then
    [ "$5" = "$(cat "{dir}/request")" ] || exit 5
    printf '%s\n' '{"result":{"session_id":"sess","initial_windows":[{"block_ids":["pane"],"window_id":"win"}]}}'
else
    printf '%s' "$5" > "{dir}/request"
    echo 'connection closed' >&2
    exit 1
fi
"#,
            );
            let mut client = CliRexClient::with_binary(bin).with_daemon_url("unix:///fixture.sock");
            client.selected_wrapper = Some("/fixture/vapor".into());
            let plan = RoutePlan {
                project: "proj".into(),
                cwd: "/proj".into(),
                session_label: "proj".into(),
                window_label: "work".into(),
                pane_label: "check".into(),
                placement: RoutePlacement::NewSession,
            };
            let result = client
                .spawn_receipted_task(&plan, "task-123-1", ProviderKind::Codex)
                .unwrap();
            assert_eq!(result.block_id.as_deref(), Some("pane"));
            let request: Value =
                serde_json::from_slice(&std::fs::read(dir.join("request")).unwrap()).unwrap();
            assert_eq!(
                request["request"]["initial_windows"][0]["layout"]["block"]["options"]["command"],
                serde_json::json!([
                    "/usr/bin/env",
                    "VAPOR_TASK_ID=task-123-1",
                    "VAPOR_DAEMON_URL=unix:///fixture.sock",
                    "/fixture/vapor",
                    "model-wrapper",
                    "codex",
                    "--task",
                    "task-123-1"
                ])
            );
            assert_eq!(
                std::fs::read_to_string(dir.join("calls")).unwrap(),
                "do\ndo\n"
            );
            std::fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        #[ignore = "after the timed run: starts fake rex script processes (scripts/long-tests.sh)"]
        fn a_split_never_confirms_or_closes_the_anchor_as_the_new_pane() {
            let (dir, bin) = fake_rex(
                "dispatch-anchor",
                r#"#!/bin/sh
if [ "$1 $2 $3" = "api call server.status" ]; then
    echo '{"api_revision":31,"instance_id":"server-a"}'
    exit 0
fi
echo "$1 $2" >> "{dir}/calls"
echo '{"result":{"session_id":"s","block_id":"anchor"}}'
"#,
            );
            let client = CliRexClient::with_binary(bin);
            let plan = RoutePlan {
                project: "proj".into(),
                cwd: "/proj".into(),
                session_label: "proj".into(),
                window_label: "work".into(),
                pane_label: "edit".into(),
                placement: RoutePlacement::SplitBlock {
                    session_id: "s".into(),
                    window_id: "w".into(),
                    anchor_block_id: "anchor".into(),
                    direction: SplitDirection::Right,
                    replaces_anchor: true,
                },
            };
            let error = client
                .spawn_receipted_task(&plan, "task-b", ProviderKind::Codex)
                .unwrap_err();
            assert!(rex_no_answer_error(&error));
            assert_eq!(
                std::fs::read_to_string(dir.join("calls")).unwrap(),
                "do -e\ndo -e\n"
            );
            std::fs::remove_dir_all(dir).unwrap();
            for status in [r#"echo '{"api_revision":25,"instance_id":"a"}'"#, "exit 1"] {
                // The executable stays the same across replies. Each case starts
                // a fresh client, and the command log covers that case alone.
                let script = r#"#!/bin/sh
if [ "$1 $2 $3" = "api call server.status" ]; then
    STATUS
    exit 0
fi
echo "$1 $2" >> "{dir}/calls"
IFS= read -r answer < "{dir}/answer" || exit 2
printf '%s\n' "$answer"
"#
                .replace("STATUS", status);
                let (dir, bin) = fake_rex("legacy-anchor", &script);
                for (session, window, block) in [
                    ("s", "w", "anchor"),
                    ("s", "other", "b"),
                    ("other", "w", "b"),
                    ("s", "w", "  "),
                    ("s", "w", "b"),
                ] {
                    let answer = serde_json::json!({
                        "session_id": session, "window_id": window, "block_id": block
                    });
                    std::fs::write(dir.join("answer"), format!("{answer}\n")).unwrap();
                    let client = CliRexClient::with_binary(bin.clone());
                    let reply = client.spawn_receipted_task(&plan, "task-b", ProviderKind::Codex);
                    let calls = std::fs::read_to_string(dir.join("calls")).unwrap();
                    std::fs::remove_file(dir.join("calls")).unwrap();
                    if (session, window, block) == ("s", "w", "b") {
                        assert_eq!(reply.unwrap().block_id.as_deref(), Some("b"));
                    } else {
                        assert!(rex_no_answer_error(&reply.unwrap_err()));
                    }
                    // Only the daemon can verify the owner after a split.
                    // Even a valid receipt must leave the anchor untouched here.
                    assert_eq!(calls, "split --json\n");
                }
                std::fs::remove_dir_all(dir).unwrap();
            }
        }

        #[test]
        #[ignore = "after the timed run: starts fake rex script processes (scripts/long-tests.sh)"]
        fn refusal_or_lost_reply_then_restart_does_not_fall_back_to_another_launch() {
            for (label, initial, expected) in [
                (
                    "denied",
                    r#"echo '{"error":"placement denied"}'"#,
                    "do -e\n",
                ),
                (
                    "restarted",
                    "echo 'broken pipe' >&2; exit 1",
                    "do -e\ndo -e\n",
                ),
            ] {
                let (dir, bin) = fake_rex(
                    label,
                    &r#"#!/bin/sh
if [ "$1 $2 $3" = "api call server.status" ]; then
    echo '{"api_revision":31,"instance_id":"server-a"}'
    exit 0
fi
echo "$1 $2" >> "{dir}/calls"
if [ -e "{dir}/request" ]; then
    [ "$5" = "$(cat "{dir}/request")" ] || exit 4
    echo '{"error":"Rex restarted"}'
    exit 0
fi
printf '%s' "$5" > "{dir}/request"
INITIAL
"#
                    .replace("INITIAL", initial),
                );
                let client = CliRexClient::with_binary(bin);
                let plan = RoutePlan {
                    project: "p".into(),
                    cwd: "/p".into(),
                    session_label: "p".into(),
                    window_label: "w".into(),
                    pane_label: "edit".into(),
                    placement: RoutePlacement::NewSession,
                };
                let error = client
                    .spawn_receipted_task(&plan, "task-c", ProviderKind::Codex)
                    .unwrap_err();
                assert_eq!(rex_no_answer_error(&error), label == "restarted");
                assert!(error.contains(if label == "restarted" {
                    "Rex restarted"
                } else {
                    "placement denied"
                }));
                assert_eq!(
                    std::fs::read_to_string(dir.join("calls")).unwrap(),
                    expected
                );
                std::fs::remove_dir_all(dir).unwrap();
            }
        }

        #[test]
        #[ignore = "after the timed run: starts fake rex script processes (scripts/long-tests.sh)"]
        fn a_legacy_rex_gets_only_one_launch_after_a_lost_reply() {
            let (dir, bin) = fake_rex(
                "dispatch-legacy",
                r#"#!/bin/sh
if [ "$1 $2 $3" = "api call server.status" ]; then
    echo '{"api_revision":25,"instance_id":"old"}'
    exit 0
fi
echo "$1 $2" >> "{dir}/calls"
echo 'request timed out after 2s' >&2
exit 1
"#,
            );
            let client = CliRexClient::with_binary(bin);
            let plan = RoutePlan {
                project: "proj".into(),
                cwd: "/proj".into(),
                session_label: "proj".into(),
                window_label: "work".into(),
                pane_label: "check".into(),
                placement: RoutePlacement::NewSession,
            };
            let error = client
                .spawn_receipted_task(&plan, "task-123-2", ProviderKind::Claude)
                .unwrap_err();
            assert!(rex_no_answer_error(&error));
            assert_eq!(
                std::fs::read_to_string(dir.join("calls")).unwrap(),
                "session new\n"
            );
            std::fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        #[ignore = "after the timed run: starts fake rex script processes (scripts/long-tests.sh)"]
        fn a_resume_retries_the_exact_rex_request_after_a_lost_acknowledgement() {
            let (dir, bin) = fake_rex(
                "resume-idempotent",
                r#"#!/bin/sh
if [ "$1 $2 $3" = "api call server.status" ]; then
    echo '{"api_revision":31,"instance_id":"same-process"}'
    exit 0
fi
if [ "$1 $2 $3" = "api call session.create" ]; then
    case "$4" in *'"idempotency_key":"resume-abc"'*) ;; *) exit 4 ;; esac
    printf '%s' "$4" > "{dir}/request"
    echo 'session.create request timed out after 2s: deadline exceeded' >&2
    exit 1
fi
[ "$1 $2" = "do -e" ] || exit 3
case "$5" in
    *'"instance":"same-process"'*'"request":'"$(cat "{dir}/request")"*) ;;
    *) exit 5 ;;
esac
printf '%s\n' '{"result":{"session_id":"sess","initial_windows":[{"block_ids":["pane"],"window_id":"win"}]}}'
"#,
            );
            let client = CliRexClient::with_binary(bin);
            let plan = RoutePlan {
                project: "proj".into(),
                cwd: "/proj".into(),
                session_label: "proj".into(),
                window_label: "work".into(),
                pane_label: "resume".into(),
                placement: RoutePlacement::NewSession,
            };
            let result = client.spawn_resumed_task(&plan, "resume-abc").unwrap();
            assert_eq!(result.block_id.as_deref(), Some("pane"));
            assert_eq!(result.window_id.as_deref(), Some("win"));
            let _ = std::fs::remove_dir_all(dir);
        }

        #[test]
        #[ignore = "after the timed run: starts fake rex script processes (scripts/long-tests.sh)"]
        fn a_post_send_disconnect_uses_the_guarded_replay() {
            let (dir, bin) = fake_rex(
                "resume-disconnected",
                r#"#!/bin/sh
if [ "$1 $2 $3" = "api call server.status" ]; then
    echo '{"api_revision":31,"instance_id":"same-process"}'
    exit 0
fi
if [ "$1 $2 $3" = "api call session.create" ]; then
    echo 'decoding control frame: connection closed' >&2
    exit 1
fi
[ "$1 $2" = "do -e" ] || exit 3
printf '%s\n' '{"result":{"session_id":"sess","initial_windows":[{"block_ids":["pane"],"window_id":"win"}]}}'
"#,
            );
            let client = CliRexClient::with_binary(bin);
            let plan = RoutePlan {
                project: "proj".into(),
                cwd: "/proj".into(),
                session_label: "proj".into(),
                window_label: "work".into(),
                pane_label: "resume".into(),
                placement: RoutePlacement::NewSession,
            };
            let result = client
                .spawn_resumed_task(&plan, "resume-disconnected")
                .unwrap();
            assert_eq!(result.block_id.as_deref(), Some("pane"));
            let _ = std::fs::remove_dir_all(dir);
        }

        #[test]
        #[ignore = "after the timed run: starts fake rex script processes (scripts/long-tests.sh)"]
        fn retry_failure_does_not_turn_a_missing_launch_receipt_into_a_rejection() {
            let (dir, bin) = fake_rex(
                "resume-unknown",
                r#"#!/bin/sh
if [ "$1 $2 $3" = "api call server.status" ]; then
    echo '{"api_revision":31,"instance_id":"same-process"}'
    exit 0
fi
if [ ! -e "{dir}/called" ]; then
    : > "{dir}/called"
    printf '%s\n' '{}'
    exit 0
fi
echo 'connection closed' >&2
exit 1
"#,
            );
            let client = CliRexClient::with_binary(bin);
            let plan = RoutePlan {
                project: "proj".into(),
                cwd: "/proj".into(),
                session_label: "proj".into(),
                window_label: "work".into(),
                pane_label: "resume".into(),
                placement: RoutePlacement::NewSession,
            };
            let error = client
                .spawn_resumed_task(&plan, "resume-unknown")
                .unwrap_err();
            assert!(
                rex_no_answer_error(&error) && error.contains("connection closed"),
                "{error}"
            );
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Focus, title, and order scripts on a private Rex server. Requires cc. CI has no
    /// Rex, so this runs by hand: `VAPOR_TEST_REX=/path/to/rex cargo test -p vapord
    /// focus_script_on_a_rex_server -- --ignored`.
    #[cfg(unix)]
    #[test]
    #[ignore = "needs a Rex install; set VAPOR_TEST_REX"]
    fn focus_script_on_a_rex_server() {
        let rex = std::env::var_os("VAPOR_TEST_REX")
            .map(PathBuf::from)
            .or_else(find_rex_binary)
            .expect("a rex binary");
        // A Unix socket path has to stay short.
        let dir = PathBuf::from(format!("/tmp/vapor-rex-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("state")).unwrap();
        std::fs::write(dir.join("init.lua"), "").unwrap();
        let server_url = format!("unix://{}", dir.join("s.sock").display());
        let mut server = Command::new(&rex)
            .args(["server", "run", "--restore=false", "--listen", &server_url])
            .arg("--state-dir")
            .arg(dir.join("state"))
            .arg("--config")
            .arg(dir.join("init.lua"))
            .env_remove("REX_SERVER")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start a rex server");
        let started = Instant::now();
        while !dir.join("s.sock").exists() && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // Every `rex` the client starts talks to this server and no other.
        let wrapper = dir.join("rex");
        vapor_test_support::write_executable(
            &wrapper,
            format!(
                "#!/bin/sh\nREX_SERVER='{server_url}' exec '{}' \"$@\"\n",
                rex.display()
            ),
            0o755,
        );
        let client = CliRexClient::with_binary(wrapper);
        let new_session = |label: &str| -> (String, String, String) {
            let raw = client
                .run_rex(
                    &[
                        "new", label, "-c", "/tmp", "--window", "main", "--json", "--", "sleep",
                        "600",
                    ]
                    .map(String::from),
                )
                .expect("rex new");
            let value: Value = serde_json::from_str(&raw).unwrap();
            let window = &value["initial_windows"][0];
            (
                value["session_id"].as_str().unwrap().to_string(),
                window["window_id"].as_str().unwrap().to_string(),
                window["block_ids"][0].as_str().unwrap().to_string(),
            )
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (first, first_window, _) = new_session("vapor");
            let (second, second_window, second_block) = new_session("vapor");
            let (only, only_window, _) = new_session("docs");

            // The record names the wrong session and tab: the pane wins.
            let moved = client
                .focus_block(&first, Some(&first_window), Some(&second_block))
                .expect("focus by pane");
            assert!(moved.focused_block);
            assert_eq!(moved.rex_session, second);
            assert_eq!(moved.rex_window.as_deref(), Some(second_window.as_str()));
            assert_eq!(moved.rex_session_label.as_deref(), Some("vapor"));
            // No app is attached, so the caller is told to bring Rex forward.
            assert!(moved.needs_app_activate);

            let exact = client.focus_exact_block(&second_block).unwrap();
            assert!(exact.focused_block);
            assert_eq!(exact.rex_session, second);
            let absent = client
                .focus_exact_block("block:01a25af8-0000-7000-8000-000000000000")
                .unwrap();
            assert!(!absent.focused_block);
            assert!(absent.rex_session.is_empty());
            assert!(absent.rex_window.is_none());

            // The pane is gone: the recorded session and tab are shown.
            let closed_pane = client
                .focus_block(
                    &first,
                    Some("main"),
                    Some("block:01a25af8-0000-7000-8000-000000000000"),
                )
                .expect("focus by session");
            assert!(!closed_pane.focused_block);
            assert_eq!(closed_pane.rex_session, first);
            assert_eq!(
                closed_pane.rex_window.as_deref(),
                Some(first_window.as_str())
            );

            // Two sessions are labelled "vapor": the label finds neither.
            let shared = client.focus_block("vapor", Some("main"), None).unwrap();
            assert_eq!(shared.rex_session, "");
            // One is labelled "docs".
            let by_label = client.focus_block("docs", Some("main"), None).unwrap();
            assert_eq!(by_label.rex_session, only);
            assert_eq!(by_label.rex_window.as_deref(), Some(only_window.as_str()));

            let gone = client
                .focus_block("session:01a25af8-0000-7000-8000-000000000000", None, None)
                .unwrap();
            assert_eq!(gone.rex_session, "");

            // Two direct terminal children stand in for wrappers. Use the real
            // process probe and wire format, including the runtime's second name.
            let source = dir.join("wait.c");
            std::fs::write(
                &source,
                "#include <unistd.h>\nint main(void){return sleep(120);}\n",
            )
            .unwrap();
            let program = dir.join("vapor");
            let alias = dir.join("vapord");
            assert!(
                Command::new("cc")
                    .arg(&source)
                    .arg("-o")
                    .arg(&program)
                    .status()
                    .unwrap()
                    .success()
            );
            vapor_test_support::copy_executable(&program, &alias);
            let request = |args: &[&str]| -> Value {
                let args = args.iter().map(ToString::to_string).collect::<Vec<_>>();
                serde_json::from_str(&client.run_rex(&args).unwrap()).unwrap()
            };
            let session = request(&[
                "new",
                "grid",
                "--json",
                "--shell=none",
                "--",
                program.to_str().unwrap(),
            ]);
            let sid = session["session_id"].as_str().unwrap();
            let left = session["initial_windows"][0]["block_ids"][0]
                .as_str()
                .unwrap();
            request(&[
                "split",
                "--json",
                "-s",
                sid,
                "-b",
                left,
                "--split",
                "right",
                "--shell=none",
                "--",
                alias.to_str().unwrap(),
            ]);
            let inspect = || request(&["session", "inspect", sid, "--json"]);
            let before = inspect();
            let right = before["windows"][0]["layers"][0]["layout"]["split"]["after"]["block_id"]
                .as_str()
                .unwrap();
            let pane = |id: &str, rank, title: &str| RexPane {
                block: id.into(),
                pid: client.block_root_pid(sid, id).unwrap().unwrap(),
                title: Some(title.into()),
                rank: Some(rank),
                previous: None,
            };
            let mut panes = [pane(right, 0, "Café review"), pane(left, 1, "修复排序")];
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let pid = panes[0].pid;
            panes[0].pid = 1;
            let written = rt.block_on(client.present_panes(&panes));
            assert_eq!(written.written, [1]);
            let held = inspect();
            let window = &held["windows"][0];
            assert_eq!(
                window["layers"][0]["layout"]["split"]["before"]["block_id"],
                left
            );
            assert!(
                window["layers"][0]["blocks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|b| b["label"] != panes[0].title.as_deref().unwrap())
            );
            panes[0].pid = pid;
            let written = rt.block_on(client.present_panes(&panes));
            assert_eq!(written.written, [0]);
            assert_eq!(written.matched, [1]);
            let after = inspect();
            let window = &after["windows"][0];
            assert_eq!(
                window["focused_block_id"],
                before["windows"][0]["focused_block_id"]
            );
            assert_eq!(
                window["layers"][0]["layout"]["split"]["before"]["block_id"],
                right
            );
            for pane in &panes {
                assert!(
                    window["layers"][0]["blocks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|b| b["block_id"] == pane.block
                            && b["label"] == pane.title.as_deref().unwrap())
                );
            }
            let written = rt.block_on(client.present_panes(&panes));
            assert!(written.written.is_empty());
            assert_eq!(written.matched.len(), 2);
            assert_eq!(inspect()["revision"], after["revision"]);
        }));
        let _ = server.kill();
        let _ = server.wait();
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}
