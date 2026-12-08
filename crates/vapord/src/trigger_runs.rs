//! The `run` action: a trigger's command, run in the plugin sandbox with the event on
//! standard input, off the evaluator's pass and off the async runtime's threads.
//!
//! The pass records a firing of a trigger that runs a command as `starting` and
//! moves on. [`DaemonState::start_runs`] then starts the firings whose turn has
//! come, in the order they were recorded: at most [`MAX_RUNS`] commands at once
//! across every trigger, and for each trigger as many as its overlap policy allows.
//! Each firing's actions run in order on a task of their own; a command waits on its
//! pipes and its process, never on a lock.
//!
//! Lock order: an admission holds `RunNotes::admitting` (on the blocking pool only),
//! and under it takes either `RunNotes::live` or the store's lock, never both at
//! once. Elsewhere `live` is held only to read or change the map. A running command
//! holds no lock: not these, the pass lock, the report lock, or the publish order
//! lock.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
#[cfg(test)]
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{Notify, watch};
use vapor_events::Append;
use vapor_store::triggers::{Claim, FiringRow, RunEnd};
use vapor_store::{EventFilter, VaporStore};
use vapor_triggers::{Action, Armed, Definition, may_start};

use crate::state::DaemonState;
use crate::triggers_v2::{action_append, armed, finish, now};

/// The most trigger commands that run at once on one host, across every trigger.
/// The rest wait, in the order their firings were recorded.
pub(crate) const MAX_RUNS: usize = 4;
/// The bytes of standard output, and of standard error, a firing keeps of its
/// command. The rest is read and dropped, and the firing says how much.
pub(crate) const KEEP_OUTPUT: u64 = 2048;
/// How long shutdown waits for running commands to be stopped and recorded.
pub(crate) const STOP_BUDGET: Duration = Duration::from_secs(2);
/// How many times a command marked safe to repeat is run again after it was
/// interrupted (a crash or a shutdown while it ran). Past that its result is unknown,
/// so a daemon that keeps crashing never runs it without end.
pub(crate) const MAX_INTERRUPTIONS: u64 = 3;
/// The first wait before a firing whose store work failed is tried again, doubled
/// at each failed attempt up to [`RETRY_MAX`], as the evaluator waits after a
/// failed pass.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// How many times a firing's store work may fail before the firing is settled as
/// failed with the reason, so its trigger is not held for ever. A settle that
/// cannot be written either is tried again every [`RETRY_MAX`].
pub(crate) const MAX_ATTEMPTS: u32 = 5;
/// The sandbox policy every trigger command runs under: its folder readable, the
/// folder's `data` writable, nothing else written.
const POLICY: &str = "private-data";
/// What a firing whose command's result cannot be known says.
pub(crate) const UNKNOWN_REASON: &str = "the daemon stopped while the command ran, so whether it finished is not known; it is not run again";
const STOPPED_REASON: &str =
    "the daemon shut down while the command ran and stopped it; the actions after it did not run";

/// One command to run.
pub(crate) struct Job {
    pub(crate) argv: Vec<String>,
    /// The trigger's folder: the command's working directory and sandbox root.
    pub(crate) dir: Option<PathBuf>,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) stdin: String,
    pub(crate) timeout: Duration,
}

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ended {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// It ran past its timeout and was stopped.
    TimedOut,
    /// It could not be started, or its output could not be read.
    Failed(String),
}

/// What a command left: how it ended and its output, within [`KEEP_OUTPUT`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ran {
    pub(crate) ended: Ended,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) stdout_dropped: u64,
    pub(crate) stderr_dropped: u64,
}

impl Ran {
    pub(crate) fn ended(ended: Ended) -> Self {
        Self {
            ended,
            stdout: String::new(),
            stderr: String::new(),
            stdout_dropped: 0,
            stderr_dropped: 0,
        }
    }
}

pub(crate) type RunFuture = Pin<Box<dyn Future<Output = Ran> + Send>>;

/// Runs one command in place of the sandbox, so a test holds a command open and
/// ends it when it chooses. Dropping the future stops the command.
#[cfg(test)]
pub(crate) trait Runner: Send + Sync {
    fn run(&self, job: Job) -> RunFuture;
}

/// The commands this process runs, by firing id.
#[derive(Default)]
struct Live {
    firings: HashMap<String, Running>,
    /// Shutdown began: nothing more starts.
    stopping: bool,
    /// Firings whose store work failed, waiting before they are tried again.
    troubled: HashMap<String, Trouble>,
}

struct Running {
    stop: watch::Sender<bool>,
}

struct Trouble {
    reason: String,
    until: Instant,
    /// Failed attempts so far, kept across claims until the firing settles.
    attempts: u32,
}

/// What the daemon keeps about running commands.
///
/// Lock order: `admitting`, then `live` or the store's lock, never both of those
/// at once. `admitting` is held for a whole admission and is taken only on the
/// blocking pool. `live` is held only to read or change the map, never across
/// store work or an await, so the async threads that take it never wait on the
/// store.
#[derive(Default)]
pub(crate) struct RunNotes {
    admitting: StdMutex<()>,
    live: StdMutex<Live>,
    /// Told each time a command's end is recorded.
    ended: Notify,
    /// Tests run commands through this instead of the sandbox.
    #[cfg(test)]
    pub(crate) runner: StdMutex<Option<Arc<dyn Runner>>>,
    /// Tests set the wait before a troubled firing is tried again.
    #[cfg(test)]
    pub(crate) retry: StdMutex<Option<Duration>>,
    /// Tests run this as a firing's task leaves, once the live map shows it.
    #[cfg(test)]
    left: StdMutex<Option<Box<dyn Fn() + Send>>>,
}

impl std::fmt::Debug for RunNotes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunNotes")
    }
}

impl RunNotes {
    fn live(&self) -> std::sync::MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many commands this process runs at this moment.
    pub(crate) fn running(&self) -> usize {
        self.live().firings.len()
    }

    fn run(&self, job: Job) -> RunFuture {
        #[cfg(test)]
        if let Some(runner) = self
            .runner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return runner.run(job);
        }
        Box::pin(run_in_sandbox(job))
    }

    /// Notes a failed attempt at a firing's store work: one more attempt, a
    /// doubled wait, and `err` as the reason in [`store_trouble`]'s words. Returns
    /// the wait.
    fn note_trouble(&self, id: &str, err: &str) -> Duration {
        self.note_trouble_reason(id, store_trouble(err))
    }

    fn note_trouble_reason(&self, id: &str, reason: String) -> Duration {
        let first = self.first_retry();
        note_trouble_in(&mut self.live(), first, id, reason)
    }

    fn first_retry(&self) -> Duration {
        #[cfg(test)]
        if let Some(wait) = *self.retry.lock().unwrap_or_else(|e| e.into_inner()) {
            return wait;
        }
        RETRY_FIRST
    }
}

/// Records that a firing's store work failed once more and returns how long it
/// waits: `first`, doubled after each failure up to [`RETRY_MAX`]. The last of
/// [`MAX_ATTEMPTS`] failures waits for nothing, since the next admission settles
/// the firing; a firing that cannot be settled waits [`RETRY_MAX`] each time.
fn note_trouble_in(live: &mut Live, first: Duration, id: &str, reason: String) -> Duration {
    let attempts = live.troubled.get(id).map_or(0, |t| t.attempts) + 1;
    let wait = match attempts.cmp(&MAX_ATTEMPTS) {
        std::cmp::Ordering::Greater => RETRY_MAX,
        std::cmp::Ordering::Equal => Duration::ZERO,
        std::cmp::Ordering::Less => first
            .saturating_mul(1 << (attempts - 1).min(16))
            .min(RETRY_MAX),
    };
    live.troubled.insert(
        id.to_owned(),
        Trouble {
            reason,
            until: Instant::now() + wait,
            attempts,
        },
    );
    wait
}

/// How much of each stream a command's firing keeps.
const KEEP: crate::plugins::Keep = crate::plugins::Keep::Truncate(KEEP_OUTPUT);

/// Makes the trigger's folder, readable only by the daemon's user, and checks that
/// it and `triggers/` are real folders that user owns and that no other user can
/// write to. The helper takes the folder as the sandbox's root, so a link placed
/// there would move the root elsewhere, and a folder others can write to would let
/// them change the program. A folder the person made keeps its mode. Reasons name
/// the folders as `triggers/<name>`, since any local program can read them.
fn prepare_folder(dir: &std::path::Path) -> Result<(), String> {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let shown = format!("triggers/{name}");
    // `triggers/` and then the folder, each made and checked before anything is
    // made inside it, so nothing is ever made through a link.
    for (path, recursive, shown) in dir
        .parent()
        .map(|p| (p, true, "triggers"))
        .into_iter()
        .chain([(dir, false, shown.as_str())])
    {
        let mut folder = std::fs::DirBuilder::new();
        folder.recursive(recursive);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        match folder.create(path) {
            Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(format!("could not make {shown}: {}", err.kind()));
            }
            _ => {}
        }
        let meta = std::fs::symlink_metadata(path)
            .map_err(|err| format!("could not check {shown}: {}", err.kind()))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "{shown} is a link or a file, not a folder, so the command did not run"
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid has no preconditions.
            if meta.uid() != unsafe { nix::libc::geteuid() } {
                return Err(format!(
                    "{shown} belongs to another user, so the command did not run"
                ));
            }
            if meta.mode() & 0o022 != 0 {
                return Err(format!(
                    "{shown} can be written by other users, so the command did not run; run `chmod go-w` on it"
                ));
            }
        }
    }
    Ok(())
}

/// Runs a command through the plugin sandbox helper, as a sandboxed plugin runs:
/// `vapor-plugin-host --native-helper` enters the platform's sandbox with the
/// trigger's folder as its root, then executes the program. The environment holds
/// only `PATH` and the firing's own variables, never a token. The command runs in
/// a process group of its own, which its deadline, or dropping this future, stops.
// spec[impl plugin.isolation.sandbox]
// spec[impl plugin.isolation.out-of-process]
async fn run_in_sandbox(job: Job) -> Ran {
    let Some(dir) = job.dir else {
        return Ran::ended(Ended::Failed(
            "this daemon keeps no state folder, so it has no folder to run the command in".into(),
        ));
    };
    // A mkdir and two stats, once per command: quick enough for an async thread.
    if let Err(err) = prepare_folder(&dir) {
        return Ran::ended(Ended::Failed(err));
    }
    let mut command = match crate::plugin_host::helper_command() {
        Ok(command) => command,
        Err(err) => return Ran::ended(Ended::Failed(logged(SANDBOX_MISSING.into(), &err))),
    };
    let (program, args) = job.argv.split_first().unwrap_or((&job.argv[0], &[]));
    command
        .arg("--native-helper")
        .arg(POLICY)
        .arg(crate::plugins::resolve_program(program, Some(&dir)))
        .args(args)
        .env("PATH", "/usr/bin:/bin")
        .envs(job.env)
        .current_dir(&dir);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => return Ran::ended(Ended::Failed(start_trouble(&err))),
    };
    let deadline = tokio::time::Instant::now() + job.timeout;
    let keep = KEEP;
    match crate::plugins::collect_output(&mut child, &job.stdin, deadline, "trigger command", keep)
        .await
    {
        Ok(out) => {
            #[cfg(unix)]
            let signal = std::os::unix::process::ExitStatusExt::signal(&out.status);
            #[cfg(not(unix))]
            let signal = None;
            Ran {
                ended: Ended::Exited {
                    code: out.status.code(),
                    signal,
                },
                stdout: out.stdout,
                stderr: out.stderr,
                stdout_dropped: out.stdout_dropped,
                stderr_dropped: out.stderr_dropped,
            }
        }
        Err(crate::plugins::Stopped::TimedOut(_)) => Ran::ended(Ended::TimedOut),
        Err(crate::plugins::Stopped::Failed(err)) => {
            Ran::ended(Ended::Failed(logged(LOST_TRACK.into(), &err)))
        }
    }
}

/// Why a command did not run when the daemon could not find its sandbox helper.
const SANDBOX_MISSING: &str = "the daemon could not find its sandbox helper";
/// Why a command's end is not known when the daemon could not read its output or
/// wait for it.
const LOST_TRACK: &str = "the daemon could not read the command's output or wait for it to end";

/// A firing's reason, which any local program can read, for a command that could
/// not start: the kind of failure, never the error's own text, which can name a
/// file. The full text goes to the daemon's log.
fn start_trouble(err: &std::io::Error) -> String {
    logged(
        format!("the command could not start ({})", err.kind()),
        &err.to_string(),
    )
}

/// Logs `detail` and returns `reason`, a fixed account of it for a firing.
fn logged(reason: String, detail: &str) -> String {
    eprintln!("vapord: trigger command: {reason}: {detail}");
    reason
}

/// Kept output with a mark where it was cut.
fn kept(text: &str, dropped: u64) -> String {
    if dropped == 0 {
        text.to_owned()
    } else {
        format!("{text}\n[{dropped} more bytes not kept]")
    }
}

/// The result a firing keeps for one command, whether it succeeded, the outcome its
/// event names, and the reason a failure gives.
fn summarize(ran: &Ran, ms: u64, timeout_secs: u32) -> (Value, Option<String>, Value) {
    let (outcome, failed, mut detail) = match &ran.ended {
        Ended::Exited {
            code: Some(0),
            signal: None,
        } => ("exited", None, json!({ "exit_code": 0 })),
        Ended::Exited {
            code: Some(code), ..
        } => (
            "exited",
            Some(format!("the command exited with status {code}")),
            json!({ "exit_code": code }),
        ),
        Ended::Exited { signal, .. } => (
            "signalled",
            Some(format!(
                "the command was ended by signal {}",
                signal.unwrap_or_default()
            )),
            json!({ "signal": signal }),
        ),
        Ended::TimedOut => (
            "timed_out",
            Some(format!(
                "the command ran past its timeout of {timeout_secs} seconds and was stopped"
            )),
            json!({}),
        ),
        Ended::Failed(err) => (
            "failed",
            Some(format!("the command could not run: {err}")),
            json!({}),
        ),
    };
    let event = {
        let mut data = detail.clone();
        data["outcome"] = json!(outcome);
        data
    };
    detail["run"] = json!(outcome);
    detail["ms"] = json!(ms);
    detail["stdout"] = json!(kept(&ran.stdout, ran.stdout_dropped));
    detail["stderr"] = json!(kept(&ran.stderr, ran.stderr_dropped));
    if let Ended::Failed(err) = &ran.ended {
        detail["error"] = json!(err);
    }
    (detail, failed, event)
}

/// The event for the end of the command at `index`, as the firing's other actions
/// record theirs: its id derived from the firing, so it is recorded at most once.
/// It carries how the command ended, never its output.
fn ended_event(
    host: &str,
    firing: &FiringRow,
    name: &str,
    index: usize,
    failed: bool,
    outcome: Value,
) -> Result<Append, String> {
    let mut data = json!({
        "trigger": firing.trigger,
        "name": name,
        "firing": firing.id,
        "action": index,
        "kind": "run",
    });
    if let (Some(data), Some(outcome)) = (data.as_object_mut(), outcome.as_object()) {
        data.extend(outcome.clone());
    }
    let event_type = if failed {
        "trigger.action.failed"
    } else {
        "trigger.action.finished"
    };
    action_append(host, firing, index, event_type, data)
}

/// Whether the action at `index` of `trigger`, as the firing recorded it, is a
/// command its trigger marks safe to repeat.
fn safe_to_repeat(trigger: Option<&Armed>, firing: &FiringRow, index: usize) -> bool {
    trigger
        .filter(|t| t.revision == firing.revision)
        .and_then(|t| t.definition.actions.get(index))
        .is_some_and(|a| {
            matches!(
                a,
                Action::Run {
                    safe_to_repeat: true,
                    ..
                }
            )
        })
}

/// Where a firing's actions resume: the index of the first action its stored
/// result has not finished, and how many times the command there was interrupted.
/// A command left running or interrupted is that action; otherwise the action after
/// the last one the result holds.
fn resume_point(results: &[Value]) -> (usize, u64) {
    match results.last() {
        Some(last) if matches!(last["run"].as_str(), Some("running" | "interrupted")) => {
            (results.len() - 1, last["interrupted"].as_u64().unwrap_or(0))
        }
        _ => (results.len(), 0),
    }
}

/// A result entry for a command put back to wait after its `n`th interruption.
fn interrupted(n: u64) -> Value {
    json!({ "run": "interrupted", "interrupted": n })
}

/// A firing this process does not run and the store holds as claimed: an earlier
/// process, or a task of this one that failed (`trouble` says why), left it.
///
/// - No command was in flight: the firing goes back to waiting, to resume where it
///   stopped.
/// - A command marked safe to repeat was in flight and has been interrupted at most
///   [`MAX_INTERRUPTIONS`] times: the firing goes back to waiting and resumes at
///   that command, keeping what the actions before it did.
/// - Otherwise the firing finishes as unknown, its chain stops, and a
///   `trigger.action.failed` event with the outcome `unknown` reports it.
///
/// Returns whether the firing was settled; `false` when it waits again.
// spec[impl trigger.fire.unknown-reported]
// spec[impl trigger.fire.unknown-no-repeat]
// spec[impl trigger.action.chain-stops]
fn recover(
    state: &DaemonState,
    db: &VaporStore,
    triggers: &[Armed],
    firing: &FiringRow,
    trouble: Option<&str>,
) -> Result<bool, String> {
    let mut results = match &firing.result {
        Some(Value::Array(list)) => list.clone(),
        _ => Vec::new(),
    };
    let in_flight = results.last().is_some_and(|r| r["run"] == "running");
    if !in_flight {
        db.requeue_firing(&firing.id, None, now())?;
        return Ok(false);
    }
    let index = results.len() - 1;
    let times = results[index]["interrupted"].as_u64().unwrap_or(0) + 1;
    let trigger = triggers.iter().find(|t| t.id == firing.trigger);
    let safe = safe_to_repeat(trigger, firing, index);
    if safe && times <= MAX_INTERRUPTIONS {
        results[index] = interrupted(times);
        db.requeue_firing(&firing.id, Some(&Value::Array(results)), now())?;
        return Ok(false);
    }
    let reason = match (safe, trouble) {
        (true, _) => format!(
            "the command was interrupted {times} times, so whether it finished is not known; it is not run again"
        ),
        (false, Some(trouble)) => {
            format!("{trouble}, so whether the command finished is not known; it is not run again")
        }
        (false, None) => UNKNOWN_REASON.to_owned(),
    };
    results[index] = json!({ "run": "unknown" });
    let name = trigger.map_or("", |t| t.definition.name.as_str());
    let report = ended_event(
        &state.host_id().0,
        firing,
        name,
        index,
        true,
        json!({ "outcome": "unknown" }),
    )?;
    let done = db.finish_unknown(
        &firing.id,
        &[report],
        &reason,
        &Value::Array(results),
        now(),
    )?;
    if let Some((_, Some(seq))) = done {
        state.event_log().note_head(seq);
    }
    Ok(true)
}

/// One admission: settles what this process does not run and the store holds as
/// claimed, then claims and starts the waiting firings whose turn has come, each on
/// a task of its own, and returns how many started. Runs on the blocking pool.
///
/// A firing is claimed in the store, marked live, and given its task with nothing
/// between that can fail, so a live firing always has a task. A store error stops
/// the scan; the firings started before it run. A trigger's overlap policy counts
/// every firing of it the store holds as claimed (live ones, and troubled ones
/// waiting to be tried again); only live ones take one of the [`MAX_RUNS`] slots.
fn admit(state: &DaemonState) -> usize {
    let notes = &state.triggers().runs;
    let _admitting = notes.admitting.lock().unwrap_or_else(|e| e.into_inner());
    let at = Instant::now();
    let (live_ids, troubled, mut free) = {
        let live = notes.live();
        if live.stopping {
            return 0;
        }
        let troubled: HashMap<String, (String, bool, u32)> = live
            .troubled
            .iter()
            .map(|(id, t)| (id.clone(), (t.reason.clone(), t.until > at, t.attempts)))
            .collect();
        let ids: HashSet<String> = live.firings.keys().cloned().collect();
        (ids, troubled, MAX_RUNS.saturating_sub(live.firings.len()))
    };
    let waiting = |id: &str| troubled.get(id).is_some_and(|(_, wait, _)| *wait);
    let mut started = 0;
    let mut running: HashMap<String, usize> = HashMap::new();
    let mut open: HashSet<String> = HashSet::new();
    let scanned = (|| -> Result<(), String> {
        let db = state.vapor_store().map_err(|e| e.to_string())?;
        let (_, triggers) = armed(state, &db)?;
        // Each left firing is settled on its own: one that cannot be is tried
        // again after a wait, and the others go on.
        for firing in db.running_firings()? {
            open.insert(firing.id.clone());
            let claimed = if live_ids.contains(&firing.id) || waiting(&firing.id) {
                true
            } else {
                let trouble = troubled.get(&firing.id);
                let settled = match trouble {
                    Some((reason, _, attempts)) if *attempts >= MAX_ATTEMPTS => {
                        give_up(state, &db, &triggers, &firing, reason)
                    }
                    _ => recover(
                        state,
                        &db,
                        &triggers,
                        &firing,
                        trouble.map(|(reason, ..)| reason.as_str()),
                    ),
                };
                match settled {
                    Ok(true) => {
                        notes.live().troubled.remove(&firing.id);
                        false
                    }
                    Ok(false) => false,
                    Err(err) => {
                        eprintln!("vapord: could not settle firing {}: {err}", firing.id);
                        let wait = notes.note_trouble(&firing.id, &err);
                        state.start_runs_after(wait);
                        true
                    }
                }
            };
            if claimed {
                *running.entry(firing.trigger.clone()).or_default() += 1;
            }
        }
        for firing in db.starting_firings()? {
            open.insert(firing.id.clone());
            if free == 0 {
                continue;
            }
            // A live firing is its task's own, whatever the store says of it.
            if firing.state != "starting" || live_ids.contains(&firing.id) || waiting(&firing.id) {
                continue;
            }
            let Some(trigger) = triggers
                .iter()
                .find(|t| t.id == firing.trigger && t.definition.runs())
            else {
                continue;
            };
            let count = running.entry(trigger.id.clone()).or_default();
            if !may_start(trigger.definition.overlap, *count) {
                continue;
            }
            // Claimed in the store as it is admitted, so no event folds into a
            // firing whose command has read its count.
            match db.claim_firing(&firing.id, now())? {
                Claim::Claimed => {}
                Claim::Changed => {
                    if let Err(err) = finish(state, &db, &firing) {
                        eprintln!("vapord: could not finish firing {}: {err}", firing.id);
                    }
                    continue;
                }
                Claim::Taken => continue,
            }
            *count += 1;
            free -= 1;
            let stopped = {
                let mut live = notes.live();
                // A shutdown that began during this admission stops it at once.
                let (stop, stopped) = watch::channel(live.stopping);
                live.firings.insert(firing.id.clone(), Running { stop });
                stopped
            };
            let task = state.clone();
            crate::spawn_background(async move { task.run_firing(firing.id, stopped).await });
            started += 1;
        }
        // A troubled firing that finished, or whose trigger went, is not tried again.
        let mut live = notes.live();
        let Live {
            firings, troubled, ..
        } = &mut *live;
        troubled.retain(|id, _| open.contains(id) || firings.contains_key(id));
        Ok(())
    })();
    if let Err(err) = scanned {
        eprintln!("vapord: could not start trigger commands: {err}");
    }
    started
}

/// A short, fixed account of a store error for a firing's reason, which any local
/// program can read: the kind of failure, never the error's own text, which can
/// name a file. The full text goes to the daemon's log.
fn store_trouble(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    let kind = if lower.contains("locked") || lower.contains("busy") {
        "the database was busy"
    } else if lower.contains("full") {
        "the disk was full"
    } else if lower.contains("disk") || lower.contains("i/o") {
        "a disk error"
    } else if lower.contains("constraint") {
        "a constraint failed"
    } else {
        "a database error"
    };
    format!("the daemon could not record the firing ({kind})")
}

/// Settles a firing whose store work failed [`MAX_ATTEMPTS`] times, so its trigger
/// is not held for ever: unknown when a command was in flight, since its end could
/// not be recorded, and failed otherwise. A change to the trigger meanwhile leaves
/// an unknown result unknown. Returns whether it was settled.
fn give_up(
    state: &DaemonState,
    db: &VaporStore,
    triggers: &[Armed],
    firing: &FiringRow,
    trouble: &str,
) -> Result<bool, String> {
    let mut results = match &firing.result {
        Some(Value::Array(list)) => list.clone(),
        _ => Vec::new(),
    };
    let done = if results.last().is_some_and(|r| r["run"] == "running") {
        let index = results.len() - 1;
        results[index] = json!({ "run": "unknown" });
        let trigger = triggers.iter().find(|t| t.id == firing.trigger);
        let name = trigger.map_or("", |t| t.definition.name.as_str());
        let report = ended_event(
            &state.host_id().0,
            firing,
            name,
            index,
            true,
            json!({ "outcome": "unknown" }),
        )?;
        let reason = format!(
            "{trouble} {MAX_ATTEMPTS} times, so whether the command finished is not known; it is not run again"
        );
        db.finish_unknown(
            &firing.id,
            &[report],
            &reason,
            &Value::Array(results),
            now(),
        )?
    } else {
        let reason = format!("{trouble} {MAX_ATTEMPTS} times; it is not tried again");
        db.finish_firing(
            &firing.id,
            &[],
            Some(&reason),
            &Value::Array(results),
            now(),
        )?
    };
    if let Some((_, Some(seq))) = done {
        state.event_log().note_head(seq);
    }
    Ok(true)
}

/// Runs `work` on the blocking pool.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    crate::blocking::run(work)
        .await
        .map_err(|e| e.to_string())?
}

/// What a firing's actions need, read from the store.
struct Loaded {
    firing: FiringRow,
    name: String,
    definition: Result<Definition, String>,
    folder: Option<PathBuf>,
    event: String,
}

/// Takes a firing's task out of the live map however the task ends: done, failed
/// (`trouble`), or dropped without finishing (a panic, or the runtime closing),
/// then lets the next firing start, after a wait when it failed.
struct Leaving {
    state: DaemonState,
    id: String,
    trouble: Option<String>,
    done: bool,
}

impl Drop for Leaving {
    fn drop(&mut self) {
        let trouble = self.trouble.take().or_else(|| {
            (!self.done).then(|| "the task running the firing's actions failed".to_owned())
        });
        let notes = &self.state.triggers().runs;
        let first = notes.first_retry();
        // One change to the map, so an admission never sees the firing neither
        // live nor waiting: it would settle or claim what is due a wait.
        let (stopping, wait) = {
            let mut live = notes.live();
            live.firings.remove(&self.id);
            let wait = match trouble {
                Some(reason) => Some(note_trouble_in(&mut live, first, &self.id, reason)),
                None => {
                    // It ended cleanly: settled, finished, or put back to wait by shutdown.
                    live.troubled.remove(&self.id);
                    None
                }
            };
            (live.stopping, wait)
        };
        #[cfg(test)]
        if let Some(left) = &*notes.left.lock().unwrap_or_else(|e| e.into_inner()) {
            left();
        }
        notes.ended.notify_waiters();
        if stopping {
            return;
        }
        self.state.start_runs_after(wait.unwrap_or_default());
    }
}

impl DaemonState {
    /// Starts every firing whose turn has come, each on a task of its own, and
    /// returns how many started. The evaluator calls it after each pass, and each
    /// firing's task when it ends.
    pub(crate) async fn start_runs(&self) -> usize {
        let state = self.clone();
        blocking(move || Ok(admit(&state)))
            .await
            .unwrap_or_else(|err| {
                eprintln!("vapord: could not start trigger commands: {err}");
                0
            })
    }

    /// Starts the firings whose turn has come after `wait`, on a task of its own.
    fn start_runs_after(&self, wait: Duration) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let state = self.clone();
        crate::spawn_background(async move {
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            state.start_runs().await;
        });
    }

    /// The folder a trigger's commands run in: `triggers/<name>` beside `vapor.db`.
    pub(crate) fn trigger_folder(&self, name: &str) -> Option<PathBuf> {
        let db = self.database_path()?;
        Some(db.parent()?.join("triggers").join(name))
    }

    async fn run_firing(&self, id: String, stop: watch::Receiver<bool>) {
        let mut leaving = Leaving {
            state: self.clone(),
            id: id.clone(),
            trouble: None,
            done: false,
        };
        if let Err(err) = self.run_chain(&id, stop).await {
            // The firing stays as the store last recorded it, claimed: the next
            // admission after the wait settles it with this reason. The reason is
            // readable by any local program, so it names the kind of failure; the
            // log has the full text.
            eprintln!("vapord: trigger firing {id} stopped: {err}");
            leaving.trouble = Some(store_trouble(&err));
        }
        leaving.done = true;
    }

    fn load(&self, db: &VaporStore, id: &str) -> Result<Option<Loaded>, String> {
        let Some(firing) = db.firing(id)? else {
            return Ok(None);
        };
        if !matches!(firing.state.as_str(), "starting" | "running") {
            return Ok(None);
        }
        let Some(trigger) = db.trigger(&firing.trigger)? else {
            return Ok(None);
        };
        let event = match firing.first_event {
            Some(seq) => db
                .events_after(&self.host_id().0, seq - 1, 1, &EventFilter::default())?
                .events
                .into_iter()
                .find(|e| e.seq == seq)
                .map(|e| serde_json::to_string(&e).map_err(|e| e.to_string()))
                .transpose()?,
            None => None,
        };
        Ok(Some(Loaded {
            name: trigger.name.clone(),
            folder: self.trigger_folder(&trigger.name),
            definition: Definition::parse(&trigger.definition),
            firing,
            event: event.unwrap_or_else(|| "null".into()),
        }))
    }

    /// Puts the firing back to wait with `result`, or with what the store holds:
    /// shutdown came before a command started, or stopped one safe to repeat.
    async fn requeue(
        &self,
        db: &VaporStore,
        id: &str,
        result: Option<Vec<Value>>,
    ) -> Result<(), String> {
        let (db, id) = (db.clone(), id.to_owned());
        blocking(move || {
            db.requeue_firing(&id, result.map(Value::Array).as_ref(), now())
                .map(|_| ())
        })
        .await
    }

    /// Runs one firing's actions in order, from where an earlier attempt stopped,
    /// recording each command's start and end. A failure, a timeout, a change to the
    /// trigger, or shutdown stops the chain.
    // spec[impl trigger.action.chain-stops]
    async fn run_chain(&self, id: &str, mut stop: watch::Receiver<bool>) -> Result<(), String> {
        let db = self.vapor_store().map_err(|e| e.to_string())?;
        let host = self.host_id().0.clone();
        let loaded = {
            let (state, db, id) = (self.clone(), db.clone(), id.to_owned());
            blocking(move || state.load(&db, &id)).await?
        };
        let Some(loaded) = loaded else {
            return Ok(());
        };
        let firing = loaded.firing;
        let definition = match loaded.definition {
            Ok(definition) if definition.runs() => definition,
            // A definition this build cannot read, or one changed since: the pass's
            // own finish says why and runs nothing.
            _ => {
                let (state, db) = (self.clone(), db.clone());
                return blocking(move || finish(&state, &db, &firing).map(|_| ())).await;
            }
        };
        // What an earlier attempt finished stays, and its actions do not run again.
        let stored = match &firing.result {
            Some(Value::Array(list)) => list.clone(),
            _ => Vec::new(),
        };
        let (resume, times) = resume_point(&stored);
        let mut results: Vec<Value> = stored[..resume].to_vec();
        let mut effects: Vec<Append> = Vec::new();
        for (index, action) in definition.actions.iter().enumerate().skip(resume) {
            let (argv, timeout_secs, repeat) = match action {
                Action::Emit { event_type, data } => {
                    effects.push(action_append(
                        &host,
                        &firing,
                        index,
                        event_type,
                        data.clone().unwrap_or_else(|| json!({})),
                    )?);
                    results.push(json!({ "emit": event_type }));
                    continue;
                }
                Action::Notify { title } => {
                    results.push(json!({ "notify": title, "recorded": true }));
                    continue;
                }
                Action::Run {
                    argv,
                    timeout_secs,
                    safe_to_repeat,
                } => (argv, *timeout_secs, *safe_to_repeat),
            };
            let times = if index == resume { times } else { 0 };
            // Shutdown before this command starts: the store holds what this
            // attempt recorded, and the firing resumes after it. Actions since the
            // last write run again then and are recorded once, by their ids.
            if *stop.borrow() {
                return self.requeue(&db, id, None).await;
            }
            let mut entry = json!({ "run": "running", "started": now().millis() });
            if times > 0 {
                entry["interrupted"] = json!(times);
            }
            results.push(entry);
            let begun = {
                let (state, db, id) = (self.clone(), db.clone(), id.to_owned());
                let (effects, results) = (std::mem::take(&mut effects), results.clone());
                blocking(move || {
                    let begun = db.begin_run(&id, &effects, &Value::Array(results), now())?;
                    if let Some((_, Some(seq))) = &begun {
                        state.event_log().note_head(*seq);
                    }
                    Ok(begun)
                })
                .await?
            };
            if begun.is_none() {
                // Changed or settled since it was read: the pass's finish says why,
                // keeping what the commands before did.
                let (state, db, firing) = (self.clone(), db.clone(), firing.clone());
                return blocking(move || finish(&state, &db, &firing).map(|_| ())).await;
            }
            let job = Job {
                argv: argv.clone(),
                dir: loaded.folder.clone(),
                env: vec![
                    ("VAPOR_TRIGGER".into(), firing.trigger.clone()),
                    ("VAPOR_TRIGGER_NAME".into(), loaded.name.clone()),
                    // The firing id is the action's idempotency key.
                    ("VAPOR_FIRING".into(), firing.id.clone()),
                    ("VAPOR_FIRING_COUNT".into(), firing.count.to_string()),
                    (
                        "VAPOR_EVENT_SEQ".into(),
                        firing.first_event.map_or(String::new(), |s| s.to_string()),
                    ),
                    (
                        "VAPOR_LAST_EVENT_SEQ".into(),
                        firing.last_event.map_or(String::new(), |s| s.to_string()),
                    ),
                ],
                stdin: loaded.event.clone(),
                timeout: Duration::from_secs(u64::from(timeout_secs)),
            };
            if *stop.borrow() {
                // Recorded as started and never started: it resumes here, its count
                // of interruptions unchanged.
                let mut kept = results[..index].to_vec();
                if times > 0 {
                    kept.push(interrupted(times));
                }
                return self.requeue(&db, id, Some(kept)).await;
            }
            let started = Instant::now();
            // Stop first: a command is never started once shutdown began.
            let ran = tokio::select! {
                biased;
                _ = stop.wait_for(|stop| *stop) => None,
                ran = self.triggers().runs.run(job) => Some(ran),
            };
            let Some(ran) = ran else {
                // Shutdown: dropping the run stopped its process group, as the
                // plugin helper stops a cancelled hook. A command safe to repeat,
                // interrupted fewer than the limit, waits for the next start; any
                // other fails, never `done`.
                if repeat && times < MAX_INTERRUPTIONS {
                    let mut kept = results[..index].to_vec();
                    kept.push(interrupted(times + 1));
                    return self.requeue(&db, id, Some(kept)).await;
                }
                let (state, db, firing, name) = (
                    self.clone(),
                    db.clone(),
                    firing.clone(),
                    loaded.name.clone(),
                );
                results[index] = json!({ "run": "stopped" });
                return blocking(move || {
                    let report = ended_event(
                        &state.host_id().0,
                        &firing,
                        &name,
                        index,
                        true,
                        json!({ "outcome": "stopped" }),
                    )?;
                    let done = db.finish_firing(
                        &firing.id,
                        &[report],
                        Some(STOPPED_REASON),
                        &Value::Array(results),
                        now(),
                    )?;
                    if let Some((_, Some(seq))) = done {
                        state.event_log().note_head(seq);
                    }
                    Ok(())
                })
                .await;
            };
            let ms = started.elapsed().as_millis() as u64;
            let (summary, failed, outcome) = summarize(&ran, ms, timeout_secs);
            results[index] = summary;
            let report = ended_event(
                &host,
                &firing,
                &loaded.name,
                index,
                failed.is_some(),
                outcome,
            )?;
            // The command's end and its event are recorded as soon as it ends, so a
            // change to the trigger or a crash after it never loses them.
            let next = {
                let (state, db, id) = (self.clone(), db.clone(), id.to_owned());
                let results = Value::Array(results.clone());
                blocking(move || {
                    let ended = db.end_run(&id, &[report], failed.as_deref(), &results, now())?;
                    if let Some((_, Some(seq))) = &ended {
                        state.event_log().note_head(*seq);
                    }
                    Ok(matches!(ended, Some((RunEnd::Next, _))))
                })
                .await?
            };
            if !next {
                return Ok(());
            }
        }
        let (state, db, id) = (self.clone(), db.clone(), id.to_owned());
        blocking(move || {
            let done = db.finish_firing(&id, &effects, None, &Value::Array(results), now())?;
            if let Some((_, Some(seq))) = done {
                state.event_log().note_head(seq);
            }
            Ok(())
        })
        .await
    }

    /// Stops every running command and waits, up to [`STOP_BUDGET`], for each
    /// firing to record that it was stopped. Nothing starts after this.
    pub async fn stop_trigger_runs(&self) {
        self.begin_stop();
        let _ = tokio::time::timeout(STOP_BUDGET, self.runs_settled(0)).await;
    }

    /// Tells every running firing to stop, and nothing more to start.
    fn begin_stop(&self) {
        let mut live = self.triggers().runs.live();
        live.stopping = true;
        for run in live.firings.values() {
            let _ = run.stop.send(true);
        }
    }

    /// Waits until at most `n` commands run in this process.
    #[doc(hidden)]
    pub async fn runs_settled(&self, n: usize) {
        let notes = &self.triggers().runs;
        loop {
            let ended = notes.ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if notes.running() <= n {
                return;
            }
            ended.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::Writer;
    use crate::triggers_v2::tests::{count, create_with, ended, file_state, firings_of, temp_dir};
    use axum::body::Bytes;
    use tokio::sync::{mpsc, oneshot};
    use vapor_core::RoutingPolicy;

    type Started = mpsc::UnboundedReceiver<(Job, oneshot::Sender<Ran>)>;

    /// A runner that hands each command to the test, which ends it by sending how it
    /// ended, or keeps it running by holding the sender.
    struct Held(mpsc::UnboundedSender<(Job, oneshot::Sender<Ran>)>);

    impl Runner for Held {
        fn run(&self, job: Job) -> RunFuture {
            let (end, ended) = oneshot::channel();
            let _ = self.0.send((job, end));
            Box::pin(async move {
                ended
                    .await
                    .unwrap_or_else(|_| Ran::ended(Ended::Failed("the test let it go".into())))
            })
        }
    }

    fn held(state: &DaemonState) -> Started {
        let (tx, rx) = mpsc::unbounded_channel();
        *state.triggers().runs.runner.lock().unwrap() = Some(Arc::new(Held(tx)));
        rx
    }

    fn exited(code: i32, stdout: &str) -> Ran {
        Ran {
            stdout: stdout.into(),
            ..Ran::ended(Ended::Exited {
                code: Some(code),
                signal: None,
            })
        }
    }

    fn states(state: &DaemonState, name: &str) -> Vec<(String, u64)> {
        let mut firings: Vec<(String, u64)> = firings_of(state, name)
            .iter()
            .map(|f| (f.state.clone(), f.count))
            .collect();
        firings.reverse();
        firings
    }

    fn runner_spec(name: &str, overlap: Value) -> Value {
        let mut spec = json!({"name": name, "on": [{"event": "session.ended"}],
            "do": [{"emit": "before"}, {"run": ["./cmd.sh", "--fast"]}, {"emit": "after"}]});
        if let Some(map) = overlap.as_object() {
            for (k, v) in map {
                spec[k] = v.clone();
            }
        }
        spec
    }

    async fn with_trigger(spec: Value) -> (DaemonState, Started) {
        let state = DaemonState::new(RoutingPolicy::default(), None, None);
        let started = held(&state);
        create_with(&state, spec);
        state.run_triggers().await.unwrap();
        (state, started)
    }

    // The pass records the firing and moves on; the command gets the event as the
    // log serves it, and the firing's id, and nothing that is a token. Each action
    // runs in order: the emit before the command is recorded when it starts, and
    // the one after only once it ends. The output stays on the firing.
    // spec[ref trigger.action.kinds]
    // spec[verify trigger.action.chain]
    #[tokio::test]
    async fn a_command_gets_its_event_and_its_end_is_recorded_on_the_firing() {
        let (state, mut started) = with_trigger(runner_spec("r", json!({}))).await;
        ended(&state);
        assert_eq!(state.run_triggers().await.unwrap(), 1);
        let (job, end) = started.recv().await.unwrap();
        assert_eq!(job.argv, vec!["./cmd.sh", "--fast"]);
        let event: Value = serde_json::from_str(&job.stdin).unwrap();
        assert_eq!(event["type"], "session.ended");
        let firing = &firings_of(&state, "r")[0];
        assert_eq!(event["seq"], json!(firing.first_event));
        assert_eq!(firing.state, "running");
        let env: HashMap<_, _> = job.env.iter().cloned().collect();
        assert_eq!(env["VAPOR_FIRING"], firing.id);
        assert_eq!(env["VAPOR_FIRING_COUNT"], "1");
        assert!(
            job.env
                .iter()
                .all(|(k, _)| k.starts_with("VAPOR_") && !k.contains("TOKEN")),
            "{:?}",
            job.env
        );
        assert_eq!(job.timeout, Duration::from_secs(60));
        assert_eq!(
            (count(&state, "user.before"), count(&state, "user.after")),
            (1, 0)
        );
        end.send(exited(0, "built")).unwrap();
        state.runs_settled(0).await;
        let firing = &firings_of(&state, "r")[0];
        assert_eq!(firing.state, "done");
        let result = firing.result.as_ref().unwrap();
        assert_eq!(result[1]["stdout"], "built");
        assert_eq!(result[1]["exit_code"], 0);
        assert_eq!(count(&state, "user.after"), 1);
        assert_eq!(count(&state, "trigger.action.finished"), 1);
        let db = state.vapor_store().unwrap();
        let filter = EventFilter {
            event_type: Some("trigger.action.finished".into()),
            subject: None,
        };
        let finished = &db.events_after("", 0, 10, &filter).unwrap().events[0];
        assert!(
            !finished.data.to_string().contains("built"),
            "output never goes in an event"
        );
        assert_eq!(finished.data["outcome"], "exited");
    }

    // spec[verify trigger.action.chain-stops]
    #[tokio::test]
    async fn a_failed_command_stops_the_actions_after_it() {
        let (state, mut started) = with_trigger(runner_spec("r", json!({}))).await;
        ended(&state);
        state.run_triggers().await.unwrap();
        let (_, end) = started.recv().await.unwrap();
        end.send(exited(2, "")).unwrap();
        state.runs_settled(0).await;
        let firing = &firings_of(&state, "r")[0];
        assert_eq!(firing.state, "failed");
        assert!(firing.reason.as_deref().unwrap().contains("status 2"));
        assert_eq!(count(&state, "user.after"), 0);
        assert_eq!(count(&state, "trigger.action.failed"), 1);
    }

    // What each overlap policy does to events decided while a command runs, the
    // same whether one page decides them all or a page each: a page is decided
    // against the store as the pages before it left it, and a waiting firing counts
    // as unfinished as a running one does.
    // spec[verify trigger.overlap.policy]
    #[tokio::test]
    async fn overlap_decides_what_events_do_while_a_command_runs() {
        let cases = [
            (json!({}), vec![("running", 1), ("starting", 2)], 1),
            (
                json!({"overlap": "skip"}),
                vec![("running", 1), ("suppressed", 1), ("suppressed", 1)],
                1,
            ),
            (
                json!({"overlap": "parallel", "parallel": 2}),
                vec![("running", 1), ("starting", 2)],
                2,
            ),
        ];
        for (overlap, expected, then_running) in cases {
            let mut seen = Vec::new();
            for together in [true, false] {
                let (state, _started) = with_trigger(runner_spec("r", overlap.clone())).await;
                ended(&state);
                state.run_triggers().await.unwrap();
                assert_eq!(state.triggers().runs.running(), 1);
                for _ in 0..2 {
                    ended(&state);
                    if !together {
                        crate::triggers_v2::pass(&state).unwrap();
                    }
                }
                crate::triggers_v2::pass(&state).unwrap();
                seen.push(states(&state, "r"));
                state.run_triggers().await.unwrap();
                assert_eq!(state.triggers().runs.running(), then_running, "{overlap}");
            }
            let expected: Vec<(String, u64)> =
                expected.into_iter().map(|(s, n)| (s.into(), n)).collect();
            assert_eq!(seen[0], expected, "{overlap} in one page");
            assert_eq!(seen[1], expected, "{overlap} in a page each");
        }
    }

    // A coalesced firing runs once, after the command it waited for, with the count
    // of the events folded into it.
    #[tokio::test]
    async fn a_coalesced_firing_runs_once_when_the_running_one_ends() {
        let (state, mut started) = with_trigger(runner_spec("r", json!({}))).await;
        ended(&state);
        state.run_triggers().await.unwrap();
        let (_, first) = started.recv().await.unwrap();
        ended(&state);
        ended(&state);
        state.run_triggers().await.unwrap();
        // The admission that followed the pass claimed nothing more: the waiting
        // firing's command does not start while the first runs.
        assert_eq!(state.triggers().runs.running(), 1, "one at a time");
        assert_eq!(
            states(&state, "r"),
            vec![("running".into(), 1), ("starting".into(), 2)]
        );
        assert!(started.try_recv().is_err(), "one at a time");
        first.send(exited(0, "")).unwrap();
        let (job, second) = started.recv().await.unwrap();
        let env: HashMap<_, _> = job.env.iter().cloned().collect();
        assert_eq!(env["VAPOR_FIRING_COUNT"], "2");
        assert_ne!(env["VAPOR_EVENT_SEQ"], env["VAPOR_LAST_EVENT_SEQ"]);
        second.send(exited(0, "")).unwrap();
        state.runs_settled(0).await;
        assert!(started.try_recv().is_err());
        assert_eq!(
            states(&state, "r"),
            vec![("done".into(), 1), ("done".into(), 2)]
        );
    }

    // At most MAX_RUNS commands run at once; the next starts, in recorded order,
    // when one ends.
    #[tokio::test]
    async fn at_most_the_limit_of_commands_run_at_once() {
        let spec = runner_spec("r", json!({"overlap": "parallel", "parallel": 8}));
        let (state, mut started) = with_trigger(spec).await;
        for _ in 0..MAX_RUNS + 2 {
            ended(&state);
        }
        state.run_triggers().await.unwrap();
        let mut ends = Vec::new();
        for _ in 0..MAX_RUNS {
            ends.push(started.recv().await.unwrap());
        }
        state.run_triggers().await.unwrap();
        assert_eq!(state.triggers().runs.running(), MAX_RUNS);
        assert!(started.try_recv().is_err());
        let first_waiting = firings_of(&state, "r")
            .into_iter()
            .filter(|f| f.state == "starting")
            .map(|f| f.id)
            .min_by_key(|id| id.clone());
        ends.remove(0).1.send(exited(0, "")).unwrap();
        let (job, _) = started.recv().await.unwrap();
        let env: HashMap<_, _> = job.env.iter().cloned().collect();
        assert_eq!(Some(&env["VAPOR_FIRING"]), first_waiting.as_ref());
    }

    // The daemon stopped while a command ran: the next process cannot tell whether
    // it finished, so it records the firing unknown, reports it with an event, and
    // runs neither it nor the actions after it. A command marked safe to repeat
    // runs again instead.
    // spec[verify trigger.fire.unknown-reported]
    // spec[verify trigger.fire.unknown-no-repeat]
    #[tokio::test]
    async fn a_command_left_running_by_an_earlier_process_is_unknown_unless_safe() {
        for safe in [false, true] {
            let first = DaemonState::new(RoutingPolicy::default(), None, None);
            let mut first_started = held(&first);
            let mut spec = runner_spec("r", json!({}));
            spec["do"][1]["safe_to_repeat"] = json!(safe);
            create_with(&first, spec);
            first.run_triggers().await.unwrap();
            ended(&first);
            first.run_triggers().await.unwrap();
            let _still_running = first_started.recv().await.unwrap();

            let second = first.restarted();
            let mut second_started = held(&second);
            second.run_triggers().await.unwrap();
            if safe {
                let (job, _) = second_started.recv().await.unwrap();
                let firing = &firings_of(&second, "r")[0];
                assert_eq!(job.env[2], ("VAPOR_FIRING".into(), firing.id.clone()));
                assert_eq!(firing.state, "running");
            } else {
                let firing = &firings_of(&second, "r")[0];
                assert_eq!(firing.state, "unknown");
                assert_eq!(firing.reason.as_deref(), Some(UNKNOWN_REASON));
                assert_eq!(firing.result.as_ref().unwrap()[1]["run"], "unknown");
                assert_eq!(count(&second, "trigger.action.failed"), 1);
                assert_eq!(count(&second, "user.after"), 0);
                second.run_triggers().await.unwrap();
                assert!(second_started.try_recv().is_err(), "it never runs again");
            }
        }
    }

    // Shutdown stops a running command and records its firing as failed, never
    // done; one safe to repeat waits for the next start.
    #[tokio::test]
    async fn shutdown_stops_a_command_and_never_records_it_done() {
        for safe in [false, true] {
            let mut spec = runner_spec("r", json!({}));
            spec["do"][1]["safe_to_repeat"] = json!(safe);
            let (state, mut started) = with_trigger(spec).await;
            ended(&state);
            state.run_triggers().await.unwrap();
            let (_, _held_open) = started.recv().await.unwrap();
            state.stop_trigger_runs().await;
            assert_eq!(state.triggers().runs.running(), 0);
            let firing = &firings_of(&state, "r")[0];
            if safe {
                assert_eq!(firing.state, "starting");
            } else {
                assert_eq!(firing.state, "failed");
                assert!(firing.reason.as_deref().unwrap().contains("shut down"));
                assert_eq!(count(&state, "trigger.action.failed"), 1);
            }
            assert_eq!(count(&state, "user.after"), 0);
            state.run_triggers().await.unwrap();
            assert!(started.try_recv().is_err(), "nothing starts after shutdown");
        }
    }

    // A firing by hand of a trigger that runs a command is recorded, answered as
    // starting, and run off the request with no event on standard input.
    #[tokio::test]
    async fn a_firing_by_hand_runs_its_command_off_the_request() {
        let (state, mut started) = with_trigger(runner_spec("r", json!({}))).await;
        let db = state.vapor_store().unwrap();
        let id = db.trigger("r").unwrap().unwrap().id;
        let body = Bytes::from_static(br#"{"request_id": "go"}"#);
        let answer = crate::triggers_v2::tests::fire_as(&state, &Writer::Person, &id, &body);
        assert_eq!(answer.unwrap()["state"], "starting");
        state.run_triggers().await.unwrap();
        let (job, end) = started.recv().await.unwrap();
        assert_eq!(job.stdin, "null");
        end.send(exited(0, "")).unwrap();
        state.runs_settled(0).await;
        assert_eq!(firings_of(&state, "r")[0].state, "done");
    }

    // Only the person writes or fires a trigger that runs a command. The routes
    // refuse wrapper and session tokens for every trigger write; this check stands
    // behind that one, so it holds whatever later versions let those writers do.
    #[tokio::test]
    async fn only_the_person_writes_or_fires_a_trigger_that_runs_a_command() {
        let (state, _started) = with_trigger(runner_spec("r", json!({}))).await;
        let id = state
            .vapor_store()
            .unwrap()
            .trigger("r")
            .unwrap()
            .unwrap()
            .id;
        let create = |name: &str| {
            Bytes::from(
                json!({"request_id": format!("c-{name}"), "command": "create",
                       "definition": runner_spec(name, json!({}))})
                .to_string(),
            )
        };
        let fire = Bytes::from_static(br#"{"request_id": "x"}"#);
        for writer in [
            Writer::Wrapper {
                session: "s1".into(),
            },
            Writer::Session {
                session: "s1".into(),
            },
        ] {
            let (status, message) =
                crate::triggers_v2::tests::command_as(&state, &writer, &create("other"))
                    .unwrap_err();
            assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
            assert!(message.contains("runs a command"), "{message}");
            let (status, message) =
                crate::triggers_v2::tests::fire_as(&state, &writer, &id, &fire).unwrap_err();
            assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
            assert!(message.contains("runs a command"), "{message}");
        }
        assert!(
            crate::triggers_v2::tests::command_as(&state, &Writer::Person, &create("mine")).is_ok()
        );
        // Enable and update are covered on their own: a wrapper may change its own
        // triggers, so a disabled command trigger it owns (written here straight to
        // the store) is still not its to enable, and a trigger of its own that runs
        // no command is not its to change into one.
        let wrapper = Writer::Wrapper {
            session: "s1".into(),
        };
        let db = state.vapor_store().unwrap();
        for (name, spec) in [
            ("theirs-runs", runner_spec("theirs-runs", json!({}))),
            (
                "theirs-plain",
                chain("theirs-plain", json!([{"emit": "plain"}])),
            ),
        ] {
            let cmd = vapor_store::triggers::TriggerCommand {
                request_id: format!("seed-{name}"),
                owner: "wrapper/s1".into(),
                target: None,
                expected_revision: None,
                change: vapor_store::triggers::TriggerChange::Create {
                    name: name.into(),
                    spec,
                    enabled: false,
                },
                body: name.into(),
            };
            db.trigger_command("h", &cmd, now()).unwrap();
        }
        let enable = Bytes::from_static(
            br#"{"request_id": "on", "command": "enable", "trigger": "theirs-runs"}"#,
        );
        let (status, message) =
            crate::triggers_v2::tests::command_as(&state, &wrapper, &enable).unwrap_err();
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
        assert!(message.contains("cannot enable"), "{message}");
        let plain_on = Bytes::from_static(
            br#"{"request_id": "on2", "command": "enable", "trigger": "theirs-plain"}"#,
        );
        assert!(
            crate::triggers_v2::tests::command_as(&state, &wrapper, &plain_on).is_ok(),
            "its own trigger that runs nothing is its to enable"
        );
        let update = Bytes::from(
            json!({"request_id": "up", "command": "update", "trigger": "theirs-plain",
                   "definition": runner_spec("theirs-plain", json!({}))})
            .to_string(),
        );
        let (status, message) =
            crate::triggers_v2::tests::command_as(&state, &wrapper, &update).unwrap_err();
        assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
        assert!(message.contains("runs a command"), "{message}");
    }

    fn chain(name: &str, actions: Value) -> Value {
        json!({"name": name, "on": [{"event": "session.ended"}], "do": actions})
    }

    fn sql(state: &DaemonState, statement: &str) {
        let path = state.database_path().unwrap();
        rusqlite::Connection::open(path)
            .unwrap()
            .execute_batch(statement)
            .unwrap();
    }

    // A command marked safe to repeat that a crash interrupted resumes on its own:
    // the command before it, which finished, never runs again, and its end and
    // result stay. After MAX_INTERRUPTIONS such restarts its result is unknown.
    // spec[verify trigger.fire.unknown-no-repeat]
    #[tokio::test]
    async fn a_safe_command_resumes_without_running_the_finished_ones_again() {
        let first = DaemonState::new(RoutingPolicy::default(), None, None);
        let mut first_started = held(&first);
        create_with(
            &first,
            chain(
                "r",
                json!([{"run": ["./a.sh"]}, {"run": ["./b.sh"], "safe_to_repeat": true},
                       {"emit": "after"}]),
            ),
        );
        first.run_triggers().await.unwrap();
        ended(&first);
        first.run_triggers().await.unwrap();
        let (job, a) = first_started.recv().await.unwrap();
        assert_eq!(job.argv, vec!["./a.sh"]);
        a.send(exited(0, "a")).unwrap();
        // Each daemon below starts where the one before it crashed, with b running.
        let mut crashed = vec![first_started.recv().await.unwrap()];
        let mut daemons = vec![first];
        for restart in 1..=MAX_INTERRUPTIONS + 1 {
            let next = daemons.last().unwrap().restarted();
            let mut started = held(&next);
            next.run_triggers().await.unwrap();
            let firing = &firings_of(&next, "r")[0];
            let result = firing.result.clone().unwrap();
            assert_eq!(result[0]["stdout"], "a", "a's result stays");
            assert_eq!(count(&next, "trigger.action.finished"), 1, "a ran once");
            if restart <= MAX_INTERRUPTIONS {
                let (job, b) = started.recv().await.unwrap();
                assert_eq!(job.argv, vec!["./b.sh"], "restart {restart}");
                crashed.push((job, b));
            } else {
                assert_eq!(firing.state, "unknown");
                let reason = firing.reason.clone().unwrap();
                assert!(reason.contains("interrupted 4 times"), "{reason}");
                assert_eq!(count(&next, "trigger.action.failed"), 1);
                assert_eq!(count(&next, "user.after"), 0);
                assert!(started.try_recv().is_err());
            }
            daemons.push(next);
        }
        drop((crashed, daemons));
    }

    // A store error partway through an admission leaves no firing marked live
    // without a task: the firings claimed before it run, and the one the error hit
    // waits for the next admission.
    #[tokio::test]
    async fn a_store_error_while_admitting_leaves_no_firing_without_its_task() {
        let dir = temp_dir("admit-error");
        let state = file_state(&dir);
        let mut started = held(&state);
        create_with(&state, runner_spec("r1", json!({})));
        create_with(&state, runner_spec("r2", json!({})));
        state.run_triggers().await.unwrap();
        sql(
            &state,
            "CREATE TRIGGER second_claim BEFORE UPDATE OF phase ON trigger_firings \
             WHEN NEW.phase = 'running' AND \
               (SELECT count(*) FROM trigger_firings WHERE phase = 'running') >= 1 \
             BEGIN SELECT RAISE(ABORT, 'refused for the test'); END;",
        );
        ended(&state);
        state.run_triggers().await.unwrap();
        // Bounded only so a firing claimed without its task fails here, not hangs.
        let (_, first) = tokio::time::timeout(Duration::from_secs(10), started.recv())
            .await
            .expect("the firing claimed before the error got no task")
            .unwrap();
        assert_eq!(
            state.triggers().runs.running(),
            1,
            "no live firing lacks a task"
        );
        let waiting: Vec<String> = ["r1", "r2"]
            .iter()
            .map(|name| firings_of(&state, name)[0].state.clone())
            .collect();
        assert!(waiting.contains(&"starting".to_owned()), "{waiting:?}");
        sql(&state, "DROP TRIGGER second_claim");
        first.send(exited(0, "")).unwrap();
        let (_, second) = started.recv().await.unwrap();
        second.send(exited(0, "")).unwrap();
        state.runs_settled(0).await;
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A runner whose command panics.
    struct Panics;

    impl Runner for Panics {
        fn run(&self, _: Job) -> RunFuture {
            Box::pin(async { panic!("a command's task failed, for the test") })
        }
    }

    // A firing's task that panics leaves the live map, and its firing is settled
    // with a reason that says what happened, never left claimed.
    #[tokio::test]
    async fn a_task_that_panics_leaves_no_live_firing_and_its_firing_is_settled() {
        let (state, _started) = with_trigger(runner_spec("r", json!({}))).await;
        *state.triggers().runs.runner.lock().unwrap() = Some(Arc::new(Panics));
        *state.triggers().runs.retry.lock().unwrap() = Some(Duration::ZERO);
        ended(&state);
        state.run_triggers().await.unwrap();
        state.runs_settled(0).await;
        state.start_runs().await;
        let firing = &firings_of(&state, "r")[0];
        assert_eq!(firing.state, "unknown");
        let reason = firing.reason.clone().unwrap();
        assert!(
            reason.contains("task running the firing's actions failed"),
            "{reason}"
        );
        assert_eq!(state.triggers().runs.running(), 0);
    }

    // A trigger changed while its command runs keeps that command's end, its event,
    // and its result, and the command after it never starts.
    #[tokio::test]
    async fn a_change_while_a_command_runs_keeps_its_end_and_runs_nothing_after() {
        let spec = chain("r", json!([{"run": ["./a.sh"]}, {"run": ["./b.sh"]}]));
        let (state, mut started) = with_trigger(spec).await;
        ended(&state);
        state.run_triggers().await.unwrap();
        let (_, a) = started.recv().await.unwrap();
        let off =
            Bytes::from_static(br#"{"request_id": "off", "command": "disable", "trigger": "r"}"#);
        crate::triggers_v2::tests::command_as(&state, &Writer::Person, &off).unwrap();
        a.send(exited(0, "a")).unwrap();
        state.runs_settled(0).await;
        let firing = &firings_of(&state, "r")[0];
        assert_eq!(firing.state, "failed");
        assert_eq!(
            firing.reason.as_deref(),
            Some(vapor_store::triggers::CHANGED_WHILE_RAN)
        );
        assert_eq!(firing.result.as_ref().unwrap()[0]["stdout"], "a");
        assert_eq!(count(&state, "trigger.action.finished"), 1);
        assert!(started.try_recv().is_err(), "b never starts");
    }

    /// A runner whose command ends at once with status 0, and which begins the
    /// daemon's shutdown as it ends; any other command it hands to the test, when
    /// the command is first polled, as the sandbox starts a process.
    struct StopsAsItEnds(DaemonState, mpsc::UnboundedSender<Job>);

    impl Runner for StopsAsItEnds {
        fn run(&self, job: Job) -> RunFuture {
            let (state, tx) = (self.0.clone(), self.1.clone());
            Box::pin(async move {
                if job.argv[0] == "./a.sh" {
                    state.begin_stop();
                    return exited(0, "a");
                }
                let _ = tx.send(job);
                std::future::pending().await
            })
        }
    }

    // Shutdown that begins as one command ends starts no command after it: the
    // firing keeps the finished command's end and waits to resume at the next.
    #[tokio::test]
    async fn no_command_starts_once_shutdown_began() {
        let spec = chain("r", json!([{"run": ["./a.sh"]}, {"run": ["./b.sh"]}]));
        let (state, _started) = with_trigger(spec).await;
        let (tx, mut polled) = mpsc::unbounded_channel();
        *state.triggers().runs.runner.lock().unwrap() =
            Some(Arc::new(StopsAsItEnds(state.clone(), tx)));
        ended(&state);
        state.run_triggers().await.unwrap();
        state.runs_settled(0).await;
        assert!(polled.try_recv().is_err(), "b started after shutdown began");
        let firing = &firings_of(&state, "r")[0];
        assert_eq!(firing.state, "starting");
        assert_eq!(
            firing.result.as_ref().unwrap(),
            &json!([{"run": "exited", "exit_code": 0, "ms": firing.result.as_ref().unwrap()[0]["ms"], "stdout": "a", "stderr": ""}])
        );
        assert_eq!(count(&state, "trigger.action.finished"), 1);
        *state.triggers().runs.runner.lock().unwrap() = None;
    }

    // A store error after a command ran is reported as that, not as a daemon stop,
    // and the firing is tried again only after a wait, never in a tight loop.
    #[tokio::test]
    async fn a_store_error_is_reported_as_one_and_waited_on() {
        let dir = temp_dir("store-error");
        let state = file_state(&dir);
        let mut started = held(&state);
        create_with(&state, runner_spec("r", json!({})));
        state.run_triggers().await.unwrap();
        ended(&state);
        state.run_triggers().await.unwrap();
        let (_, end) = started.recv().await.unwrap();
        sql(
            &state,
            "CREATE TRIGGER no_end BEFORE UPDATE OF result ON trigger_firings \
             WHEN NEW.result LIKE '%exit_code%' \
             BEGIN SELECT RAISE(ABORT, 'refused for the test'); END;",
        );
        end.send(exited(0, "")).unwrap();
        state.runs_settled(0).await;
        sql(&state, "DROP TRIGGER no_end");
        state.start_runs().await;
        assert_eq!(
            firings_of(&state, "r")[0].state,
            "running",
            "settled before its wait"
        );
        {
            let mut live = state.triggers().runs.live();
            let trouble = live.troubled.values_mut().next().unwrap();
            assert_eq!(trouble.attempts, 1);
            trouble.until = Instant::now();
        }
        state.start_runs().await;
        let firing = &firings_of(&state, "r")[0];
        assert_eq!(firing.state, "unknown");
        let reason = firing.reason.clone().unwrap();
        assert!(reason.contains("could not record"), "{reason}");
        assert!(!reason.contains("daemon stopped"), "{reason}");
        assert!(started.try_recv().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    // R1: a firing waiting to resume after shutdown takes no new events; they wait
    // in a firing of their own, which runs every action for them.
    #[tokio::test]
    async fn events_after_a_firing_ran_part_of_its_actions_wait_in_a_new_firing() {
        let first = DaemonState::new(RoutingPolicy::default(), None, None);
        let (tx, _polled) = mpsc::unbounded_channel();
        *first.triggers().runs.runner.lock().unwrap() =
            Some(Arc::new(StopsAsItEnds(first.clone(), tx)));
        create_with(
            &first,
            chain("r", json!([{"run": ["./a.sh"]}, {"run": ["./b.sh"]}])),
        );
        first.run_triggers().await.unwrap();
        ended(&first);
        first.run_triggers().await.unwrap();
        first.runs_settled(0).await;
        assert_eq!(states(&first, "r"), vec![("starting".into(), 1)]);
        let second = first.restarted();
        let mut started = held(&second);
        ended(&second);
        ended(&second);
        second.run_triggers().await.unwrap();
        let (job, b) = started.recv().await.unwrap();
        assert_eq!(job.argv, vec!["./b.sh"]);
        let env: HashMap<_, _> = job.env.iter().cloned().collect();
        assert_eq!(env["VAPOR_FIRING_COUNT"], "1");
        assert_eq!(
            states(&second, "r"),
            vec![("running".into(), 1), ("starting".into(), 2)]
        );
        b.send(exited(0, "")).unwrap();
        let (job, a) = started.recv().await.unwrap();
        assert_eq!(job.argv, vec!["./a.sh"], "the new firing runs every action");
        a.send(exited(0, "")).unwrap();
        let (_, b) = started.recv().await.unwrap();
        b.send(exited(0, "")).unwrap();
        second.runs_settled(0).await;
        drop(first);
    }

    // R2: a firing claimed in the store and waiting to be tried again after a store
    // error still counts for its trigger's overlap policy, so a one-at-a-time
    // trigger starts nothing else meanwhile; it holds none of the host's slots.
    #[tokio::test]
    async fn a_troubled_firing_counts_for_its_triggers_overlap() {
        let (state, mut started) = with_trigger(runner_spec("r", json!({}))).await;
        ended(&state);
        crate::triggers_v2::pass(&state).unwrap();
        let a = firings_of(&state, "r")[0].id.clone();
        let db = state.vapor_store().unwrap();
        assert_eq!(db.claim_firing(&a, now()).unwrap(), Claim::Claimed);
        state.triggers().runs.note_trouble(&a, "database is locked");
        ended(&state);
        crate::triggers_v2::pass(&state).unwrap();
        assert_eq!(state.start_runs().await, 0, "b waits for a");
        assert!(started.try_recv().is_err());
        assert_eq!(
            states(&state, "r"),
            vec![("running".into(), 1), ("starting".into(), 1)]
        );
        // Another trigger still has all the host's slots.
        create_with(&state, runner_spec("other", json!({})));
        state.run_triggers().await.unwrap();
        ended(&state);
        state.run_triggers().await.unwrap();
        let (job, _other) = started.recv().await.unwrap();
        assert_eq!(job.env[1], ("VAPOR_TRIGGER_NAME".into(), "other".into()));
    }

    // R3: each failed attempt at a firing's store work doubles the wait before the
    // next, the count is kept across claims, and the last of MAX_ATTEMPTS failures
    // waits for nothing: the firing is settled at once as failed, with a reason that
    // names the kind of failure and no path, so its trigger is not held for ever.
    // The test moves each wait's end instead of sleeping.
    #[tokio::test]
    async fn a_firing_whose_store_work_keeps_failing_waits_longer_then_fails() {
        let dir = temp_dir("backoff");
        let state = file_state(&dir);
        let mut started = held(&state);
        create_with(&state, runner_spec("r", json!({})));
        state.run_triggers().await.unwrap();
        sql(
            &state,
            "CREATE TRIGGER no_start BEFORE UPDATE OF result ON trigger_firings \
             WHEN NEW.result LIKE '%\"running\"%' \
             BEGIN SELECT RAISE(ABORT, 'refused for the test'); END;",
        );
        // Each wait as the failed attempt's task leaves, in whole seconds.
        let waits = Arc::new(StdMutex::new(Vec::new()));
        let (seen, notes) = (Arc::clone(&waits), state.clone());
        *state.triggers().runs.left.lock().unwrap() = Some(Box::new(move || {
            let live = notes.triggers().runs.live();
            let trouble = live.troubled.values().next().unwrap();
            let left = trouble.until.saturating_duration_since(Instant::now());
            seen.lock()
                .unwrap()
                .push((trouble.attempts, left.as_secs_f64().ceil() as u64));
        }));
        ended(&state);
        state.run_triggers().await.unwrap();
        for _ in 1..MAX_ATTEMPTS {
            state.runs_settled(0).await;
            for trouble in state.triggers().runs.live().troubled.values_mut() {
                trouble.until = Instant::now();
            }
            state.start_runs().await;
        }
        state.runs_settled(0).await;
        // The admission the last failure asked for, or this one, settles it.
        state.start_runs().await;
        assert_eq!(
            *waits.lock().unwrap(),
            vec![(1, 1), (2, 2), (3, 4), (4, 8), (5, 0)]
        );
        let firing = &firings_of(&state, "r")[0];
        assert_eq!(firing.state, "failed");
        assert_eq!(
            firing.reason.as_deref(),
            Some(
                "the daemon could not record the firing (a database error) 5 times; it is not tried again"
            )
        );
        assert!(started.try_recv().is_err(), "the command never started");
        assert!(state.triggers().runs.live().troubled.is_empty());
        *state.triggers().runs.left.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(dir);
    }

    // F1: a firing given up on while its command was in flight is unknown, since
    // the command's end could not be recorded: its run entry is unknown, the end is
    // reported as unknown, and the reason says why. A change to the trigger
    // meanwhile does not hide that.
    // spec[verify trigger.fire.unknown-reported]
    #[tokio::test]
    async fn a_firing_given_up_with_its_command_in_flight_is_unknown() {
        for changed in [false, true] {
            let dir = temp_dir(&format!("give-up-{changed}"));
            let state = file_state(&dir);
            let mut started = held(&state);
            create_with(&state, runner_spec("r", json!({})));
            state.run_triggers().await.unwrap();
            sql(
                &state,
                "CREATE TRIGGER no_end BEFORE UPDATE OF result ON trigger_firings \
                 WHEN OLD.result LIKE '%\"running\"%' \
                 BEGIN SELECT RAISE(ABORT, 'refused for the test'); END;",
            );
            ended(&state);
            state.run_triggers().await.unwrap();
            let (_, end) = started.recv().await.unwrap();
            end.send(exited(0, "")).unwrap();
            state.runs_settled(0).await;
            assert_eq!(firings_of(&state, "r")[0].state, "running");
            for trouble in state.triggers().runs.live().troubled.values_mut() {
                trouble.attempts = MAX_ATTEMPTS;
                trouble.until = Instant::now();
            }
            sql(&state, "DROP TRIGGER no_end");
            if changed {
                let off = Bytes::from_static(
                    br#"{"request_id": "off", "command": "disable", "trigger": "r"}"#,
                );
                crate::triggers_v2::tests::command_as(&state, &Writer::Person, &off).unwrap();
            }
            state.start_runs().await;
            let firing = &firings_of(&state, "r")[0];
            assert_eq!(firing.state, "unknown", "changed: {changed}");
            assert_eq!(firing.result.as_ref().unwrap()[1]["run"], "unknown");
            assert_eq!(
                firing.reason.as_deref(),
                Some(
                    "the daemon could not record the firing (a database error) 5 times, so whether the command finished is not known; it is not run again"
                )
            );
            assert_eq!(count(&state, "trigger.action.failed"), 1);
            assert_eq!(count(&state, "user.after"), 0);
            assert!(state.triggers().runs.live().troubled.is_empty());
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    // F4: a firing's task records its trouble in the same change to the live map
    // that removes it, so an admission right after it leaves finds it waiting: it
    // neither settles it as stopped by the daemon nor claims it again at once.
    #[tokio::test]
    async fn an_admission_as_a_troubled_task_leaves_finds_it_waiting() {
        let dir = temp_dir("leave-trouble");
        let state = file_state(&dir);
        let mut started = held(&state);
        create_with(&state, runner_spec("r", json!({})));
        state.run_triggers().await.unwrap();
        sql(
            &state,
            "CREATE TRIGGER no_end BEFORE UPDATE OF result ON trigger_firings \
             WHEN OLD.result LIKE '%\"running\"%' AND NEW.result NOT LIKE '%\"unknown\"%' \
             BEGIN SELECT RAISE(ABORT, 'refused for the test'); END;",
        );
        // Only the command's end is refused: settling the firing unknown would work.
        let admitted = state.clone();
        *state.triggers().runs.left.lock().unwrap() =
            Some(Box::new(move || assert_eq!(admit(&admitted), 0)));
        ended(&state);
        state.run_triggers().await.unwrap();
        let (_, end) = started.recv().await.unwrap();
        end.send(exited(0, "")).unwrap();
        state.runs_settled(0).await;
        *state.triggers().runs.left.lock().unwrap() = None;
        let firing = &firings_of(&state, "r")[0];
        assert_eq!(firing.state, "running", "{:?}", firing.reason);
        assert!(
            state
                .triggers()
                .runs
                .live()
                .troubled
                .contains_key(&firing.id)
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // R3: a left firing that cannot be settled is tried again on the same timer,
    // not only at the next event.
    #[tokio::test]
    async fn a_firing_that_cannot_be_settled_is_tried_again_after_a_wait() {
        let dir = temp_dir("settle-error");
        let state = file_state(&dir);
        let _started = held(&state);
        create_with(&state, runner_spec("r", json!({})));
        state.run_triggers().await.unwrap();
        ended(&state);
        crate::triggers_v2::pass(&state).unwrap();
        let id = firings_of(&state, "r")[0].id.clone();
        // Claimed by a process that crashed before its first action.
        let db = state.vapor_store().unwrap();
        assert_eq!(db.claim_firing(&id, now()).unwrap(), Claim::Claimed);
        sql(
            &state,
            "CREATE TRIGGER no_requeue BEFORE UPDATE OF phase ON trigger_firings \
             WHEN NEW.phase IS NULL \
             BEGIN SELECT RAISE(ABORT, 'refused for the test'); END;",
        );
        state.start_runs().await;
        let live = state.triggers().runs.live();
        let trouble = live.troubled.get(&id).expect("waits to be tried again");
        assert_eq!(trouble.attempts, 1);
        assert!(trouble.until > Instant::now());
        drop(live);
        let _ = std::fs::remove_dir_all(dir);
    }

    // R4: a firing this process runs is its task's own: an admission never claims
    // it again, even when the store shows it waiting (its task put it back to wait
    // and has not yet left the live map).
    #[tokio::test]
    async fn an_admission_never_claims_a_live_firing() {
        let (state, mut started) = with_trigger(runner_spec("r", json!({}))).await;
        ended(&state);
        crate::triggers_v2::pass(&state).unwrap();
        let id = firings_of(&state, "r")[0].id.clone();
        let (stop, _stopped) = watch::channel(false);
        state
            .triggers()
            .runs
            .live()
            .firings
            .insert(id.clone(), Running { stop });
        assert_eq!(state.start_runs().await, 0);
        assert_eq!(firings_of(&state, "r")[0].state, "starting");
        assert!(started.try_recv().is_err());
        state.triggers().runs.live().firings.remove(&id);
    }

    // A reason for a command that could not start or be followed names the kind of
    // failure, never the error's text, which can name a file on this machine.
    #[test]
    fn a_reason_for_a_command_that_could_not_run_names_no_path() {
        let err = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "/private/folder/triggers/r/run.sh",
        );
        assert_eq!(
            start_trouble(&err),
            "the command could not start (permission denied)"
        );
    }

    // The cap applies where a command's output is read: 2048 bytes of each stream
    // are kept and the rest is counted and dropped.
    #[tokio::test]
    async fn a_command_keeps_at_most_2048_bytes_of_each_stream() {
        let sent = vec![b'x'; 5000];
        let (kept, dropped) = crate::plugins::read_stream(Some(&sent[..]), KEEP, 0, "stdout")
            .await
            .unwrap();
        assert_eq!((kept.len(), dropped), (2048, 2952));
        let (kept, dropped) = crate::plugins::read_stream(Some(&sent[..2048]), KEEP, 0, "stdout")
            .await
            .unwrap();
        assert_eq!((kept.len(), dropped), (2048, 0));
    }

    // A link, or a folder of another user, at the trigger's folder or at `triggers/`
    // would move the sandbox's root: the command does not run.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_at_the_trigger_folder_fails_the_firing_and_runs_nothing() {
        let base = temp_dir("folder-link");
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::create_dir_all(base.join("triggers")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, base.join("triggers/r")).unwrap();
        let job = |dir: PathBuf| Job {
            argv: vec!["./never.sh".into()],
            dir: Some(dir),
            env: vec![],
            stdin: "null".into(),
            timeout: Duration::from_secs(5),
        };
        let ran = run_in_sandbox(job(base.join("triggers/r"))).await;
        let Ended::Failed(reason) = ran.ended else {
            panic!("{:?}", ran.ended)
        };
        assert!(reason.contains("a link or a file"), "{reason}");
        assert!(
            reason.starts_with("triggers/r "),
            "no machine path: {reason}"
        );
        // The same for a link at `triggers/` itself.
        let other = base.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::os::unix::fs::symlink(&elsewhere, other.join("triggers")).unwrap();
        let ran = run_in_sandbox(job(other.join("triggers/r"))).await;
        assert!(matches!(&ran.ended, Ended::Failed(r) if r.contains("a link or a file")));
        assert_eq!(
            std::fs::read_dir(&elsewhere).unwrap().count(),
            0,
            "made through a link"
        );
        assert!(prepare_folder(&base.join("triggers/fresh")).is_ok());
        // A folder the person made that others can write to is refused, with how
        // to fix it, and keeps its mode.
        use std::os::unix::fs::PermissionsExt;
        let open = base.join("triggers/open");
        std::fs::create_dir_all(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let ran = run_in_sandbox(job(open.clone())).await;
        assert!(
            matches!(&ran.ended, Ended::Failed(r) if r == "triggers/open can be written by other users, so the command did not run; run `chmod go-w` on it"),
            "{:?}",
            ran.ended
        );
        let mode = std::fs::metadata(&open).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o777, "a folder the person made keeps its mode");
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            prepare_folder(&open).is_ok(),
            "readable by others is the person's choice"
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_result_keeps_bounded_output_with_a_mark_and_names_how_it_ended() {
        let ran = Ran {
            stdout_dropped: 10,
            ..exited(0, "x")
        };
        let (detail, failed, event) = summarize(&ran, 5, 60);
        assert_eq!(detail["stdout"], "x\n[10 more bytes not kept]");
        assert!(failed.is_none());
        assert_eq!(event, json!({"exit_code": 0, "outcome": "exited"}));
        let (_, failed, event) = summarize(&Ran::ended(Ended::TimedOut), 5, 9);
        assert!(failed.unwrap().contains("timeout of 9 seconds"));
        assert_eq!(event["outcome"], "timed_out");
    }
}
