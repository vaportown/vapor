//! The `run` action: a trigger's command, run in the plugin sandbox with the event on
//! standard input, off the evaluator's pass and off the async runtime's threads.
//!
//! The pass records a firing of a trigger that runs a command as `starting` and
//! moves on. [`DaemonState::spawn_runs`] then starts the firings whose turn has
//! come, in the order they were recorded: at most [`MAX_RUNS`] commands at once
//! across every trigger, and for each trigger as many as its overlap policy allows.
//! Each firing's actions run in order on a task of their own; a command waits on its
//! pipes and its process, never on a lock.
//!
//! Lock order: `RunNotes::live`, then the store's lock, one short transaction at a
//! time. A running command holds neither, nor the pass lock, the report lock, or the
//! publish order lock. Nothing takes `live` while holding the store's lock.

use std::collections::HashMap;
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
use vapor_store::triggers::FiringRow;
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
}

struct Running {
    trigger: String,
    stop: watch::Sender<bool>,
}

/// What the daemon keeps about running commands.
#[derive(Default)]
pub(crate) struct RunNotes {
    live: StdMutex<Live>,
    /// Told each time a command's end is recorded.
    ended: Notify,
    /// Tests run commands through this instead of the sandbox.
    #[cfg(test)]
    pub(crate) runner: StdMutex<Option<Arc<dyn Runner>>>,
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
}

/// How much of each stream a command's firing keeps.
const KEEP: crate::plugins::Keep = crate::plugins::Keep::Truncate(KEEP_OUTPUT);

/// Makes the trigger's folder, readable only by the daemon's user, and checks that
/// it and `triggers/` are real folders that user owns. The helper takes the folder
/// as the sandbox's root, so a link placed there would move the root elsewhere.
fn prepare_folder(dir: &std::path::Path) -> Result<(), String> {
    // `triggers/` and then the folder, each made and checked before anything is
    // made inside it, so nothing is ever made through a link.
    for (path, recursive) in dir
        .parent()
        .map(|p| (p, true))
        .into_iter()
        .chain([(dir, false)])
    {
        let mut folder = std::fs::DirBuilder::new();
        folder.recursive(recursive);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        match folder.create(path) {
            Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(format!("could not make the trigger's folder: {err}"));
            }
            _ => {}
        }
        let meta = std::fs::symlink_metadata(path)
            .map_err(|err| format!("could not check the trigger's folder: {err}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "{} is a link or a file, not a folder, so the command did not run",
                path.display()
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            // SAFETY: geteuid has no preconditions.
            if meta.uid() != unsafe { nix::libc::geteuid() } {
                return Err(format!(
                    "{} belongs to another user, so the command did not run",
                    path.display()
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
        Err(err) => return Ran::ended(Ended::Failed(err)),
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
        Err(err) => return Ran::ended(Ended::Failed(format!("could not start: {err}"))),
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
        Err(crate::plugins::Stopped::Failed(err)) => Ran::ended(Ended::Failed(err)),
    }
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

/// A command an earlier process started and never recorded the end of: the daemon
/// crashed or was stopped while it ran. Its firing goes back to waiting when its
/// trigger marks the command safe to repeat; otherwise it is finished as unknown,
/// its chain stops, and a `trigger.action.failed` event with the outcome `unknown`
/// reports it.
// spec[impl trigger.fire.unknown-reported]
// spec[impl trigger.fire.unknown-no-repeat]
// spec[impl trigger.action.chain-stops]
fn recover(state: &DaemonState, db: &VaporStore, triggers: &[Armed], firing: &FiringRow) {
    let mut results = match &firing.result {
        Some(Value::Array(list)) => list.clone(),
        _ => Vec::new(),
    };
    let index = results.len().saturating_sub(1);
    let trigger = triggers.iter().find(|t| t.id == firing.trigger);
    // An empty result: the firing was claimed and none of its actions had started.
    let outcome = if results.is_empty() || safe_to_repeat(trigger, firing, index) {
        db.requeue_firing(&firing.id, &json!([]), now())
            .map(|_| None)
    } else {
        if let Some(slot) = results.get_mut(index) {
            *slot = json!({ "run": "unknown" });
        }
        let name = trigger.map_or("", |t| t.definition.name.as_str());
        ended_event(
            &state.host_id().0,
            firing,
            name,
            index,
            true,
            json!({ "outcome": "unknown" }),
        )
        .and_then(|report| {
            db.finish_unknown(
                &firing.id,
                &[report],
                UNKNOWN_REASON,
                &Value::Array(results),
                now(),
            )
        })
        .map(|done| done.and_then(|(_, last)| last))
    };
    match outcome {
        Ok(Some(seq)) => state.event_log().note_head(seq),
        Ok(None) => {}
        // The next admission finds it again.
        Err(err) => eprintln!("vapord: could not settle firing {}: {err}", firing.id),
    }
}

/// Settles what an earlier process left running and picks the firings to start
/// now, marking them live. Runs on the blocking pool.
fn admit(state: &DaemonState) -> Result<Vec<(String, watch::Receiver<bool>)>, String> {
    let notes = &state.triggers().runs;
    let db = state.vapor_store().map_err(|e| e.to_string())?;
    let mut live = notes.live();
    if live.stopping {
        return Ok(Vec::new());
    }
    let (_, triggers) = armed(state, &db)?;
    // A firing the store holds as running and this process does not run was
    // started by an earlier process. Each firing is settled on its own: one that
    // cannot be is retried at the next admission, and the others go on.
    for firing in db.running_firings()? {
        if !live.firings.contains_key(&firing.id) {
            recover(state, &db, &triggers, &firing);
        }
    }
    let mut running: HashMap<String, usize> = HashMap::new();
    for run in live.firings.values() {
        *running.entry(run.trigger.clone()).or_default() += 1;
    }
    let mut started = Vec::new();
    for firing in db.starting_firings()? {
        if live.firings.len() >= MAX_RUNS {
            break;
        }
        if firing.state != "starting" {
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
        // Claimed in the store as it is admitted, so no event folds into a firing
        // whose command has read its count. One changed since it was recorded is
        // started all the same: its task finishes it with the reason.
        db.begin_run(&firing.id, &[], &json!([]), now())?;
        *count += 1;
        let (stop, stopped) = watch::channel(false);
        live.firings.insert(
            firing.id.clone(),
            Running {
                trigger: firing.trigger.clone(),
                stop,
            },
        );
        started.push((firing.id, stopped));
    }
    Ok(started)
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

impl DaemonState {
    /// Starts every firing whose turn has come, each on a task of its own, and
    /// returns how many started. The evaluator calls it after each pass.
    pub(crate) async fn start_runs(&self) -> usize {
        let admitted = {
            let state = self.clone();
            blocking(move || admit(&state)).await
        };
        match admitted {
            Ok(admitted) => {
                let started = admitted.len();
                for (firing, stop) in admitted {
                    let state = self.clone();
                    crate::spawn_background(async move { state.run_firing(firing, stop).await });
                }
                started
            }
            Err(err) => {
                eprintln!("vapord: could not start trigger commands: {err}");
                0
            }
        }
    }

    /// [`Self::start_runs`] on a task of its own, for a command that ended.
    fn spawn_runs(&self) {
        let state = self.clone();
        crate::spawn_background(async move {
            state.start_runs().await;
        });
    }

    /// The folder a trigger's commands run in: `triggers/<name>` beside `vapor.db`.
    pub(crate) fn trigger_folder(&self, name: &str) -> Option<PathBuf> {
        let db = self.database_path()?;
        Some(db.parent()?.join("triggers").join(name))
    }

    async fn run_firing(&self, id: String, stop: watch::Receiver<bool>) {
        if let Err(err) = self.run_chain(&id, stop).await {
            // The firing stays as the store last recorded it: waiting, so the next
            // admission starts it, or running, so the next admission settles it.
            eprintln!("vapord: trigger firing {id} stopped: {err}");
        }
        let notes = &self.triggers().runs;
        let stopping = {
            let mut live = notes.live();
            live.firings.remove(&id);
            live.stopping
        };
        notes.ended.notify_waiters();
        if !stopping {
            self.spawn_runs();
        }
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

    /// Runs one firing's actions in order, recording each command's start and end.
    /// A failure, a timeout, or shutdown stops the chain.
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
        let mut results: Vec<Value> = Vec::new();
        let mut effects: Vec<Append> = Vec::new();
        let finish_with = |effects: Vec<Append>, failed: Option<String>, results: Vec<Value>| {
            let (state, db, id) = (self.clone(), db.clone(), id.to_owned());
            blocking(move || {
                let done = db.finish_firing(
                    &id,
                    &effects,
                    failed.as_deref(),
                    &Value::Array(results),
                    now(),
                )?;
                if let Some((_, Some(seq))) = done {
                    state.event_log().note_head(seq);
                }
                Ok(())
            })
        };
        for (index, action) in definition.actions.iter().enumerate() {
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
            results.push(json!({ "run": "running", "started": now().millis() }));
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
                // Changed or finished since it was read: the pass's finish says why.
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
            let started = Instant::now();
            let ran = tokio::select! {
                ran = self.triggers().runs.run(job) => Some(ran),
                _ = stop.wait_for(|stop| *stop) => None,
            };
            let Some(ran) = ran else {
                // Shutdown: dropping the run stopped its process group, as the
                // plugin helper stops a cancelled hook. A command safe to repeat
                // waits for the next start; any other fails, never `done`.
                let (state, db, firing, name) = (
                    self.clone(),
                    db.clone(),
                    firing.clone(),
                    loaded.name.clone(),
                );
                results[index] = json!({ "run": "stopped" });
                return blocking(move || {
                    if repeat {
                        db.requeue_firing(&firing.id, &json!([]), now())?;
                        return Ok(());
                    }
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
            effects.push(ended_event(
                &host,
                &firing,
                &loaded.name,
                index,
                failed.is_some(),
                outcome,
            )?);
            if failed.is_some() {
                return finish_with(effects, failed, results).await;
            }
        }
        finish_with(effects, None, results).await
    }

    /// Stops every running command and waits, up to [`STOP_BUDGET`], for each
    /// firing to record that it was stopped. Nothing starts after this.
    pub async fn stop_trigger_runs(&self) {
        let notes = &self.triggers().runs;
        {
            let mut live = notes.live();
            live.stopping = true;
            for run in live.firings.values() {
                let _ = run.stop.send(true);
            }
        }
        let _ = tokio::time::timeout(STOP_BUDGET, self.runs_settled(0)).await;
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
    // against the store as the pages before it left it, and no command starts
    // between pages of a pass.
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
            let dir = temp_dir(&format!("unknown-{safe}"));
            let first = file_state(&dir);
            let mut first_started = held(&first);
            let mut spec = runner_spec("r", json!({}));
            spec["do"][1]["safe_to_repeat"] = json!(safe);
            create_with(&first, spec);
            first.run_triggers().await.unwrap();
            ended(&first);
            first.run_triggers().await.unwrap();
            let _still_running = first_started.recv().await.unwrap();

            let second = file_state(&dir);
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
            let _ = std::fs::remove_dir_all(dir);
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
