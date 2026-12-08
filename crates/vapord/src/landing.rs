//! Landing: the daemon watches a pushed pull request until it merges.
//!
//! `vapor land` registers a pull request for the session that pushed it. The
//! supervisor reads the forge on the schedule [`vapor_core::landing`] sets, hands
//! each read to its `step`, carries out the effects `step` returns, and stores the
//! state. Every decision is `step`'s: this module only observes and carries out.
//!
//! The forge is read through [`Forge`]. [`GhForge`] runs the `gh` command with its
//! arguments as an argument list, never through a shell, and changes the forge in
//! one way only: `gh pr merge <n> -R <repo> --squash --auto --match-head-commit
//! <sha>`, with the head commit `step` named.
//!
//! A message to a session is one of a few fixed sentences. It names a check by
//! [`sanitize_check_name`], a pull request by its number, a commit by seven hex
//! digits, and a log by the path of a file this daemon wrote. Text a check's log
//! holds goes to that file and never into a message.
//!
//! The routes are local only: the cloud relay does not serve them.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
};
use futures_util::{StreamExt, stream};
use serde_json::Value;
use vapor_core::landing::{
    Bucket, Check, Effect, LandingState, NotifyKind, Observation, PrState, PrView, facet, job_ref,
    next_poll_secs, sanitize_check_name, step, valid_repo, valid_sha,
};
use vapor_proto::{LANDING_FACET, LandRequest, LandResponse, LandingPhase, LandingRecord};
use vapor_store::VaporStore;
use vapor_store::landings::{LandingRow, LandingSave, NewLanding};

use crate::DaemonState;
use crate::inbox::Queued;
use crate::plugins::{Keep, ProcessOutput, Stopped, collect_output};

/// How long one `gh` call may take.
const GH_SECS: u64 = 20;
/// How long the forge read of a registration may take.
const REGISTER_SECS: u64 = 10;
/// How many landings read the forge at once.
const MAX_POLLS: usize = 4;
/// How many due landings one tick takes.
const DUE_LIMIT: usize = 32;
/// How long the supervisor sleeps with no landing due sooner. A registration wakes it.
const IDLE_SECS: u64 = 600;
/// How long a landing waits after the daemon failed to carry out or store a step.
const RETRY_SECS: u64 = 30;
/// How much JSON one `gh` call may print.
const MAX_JSON: u64 = 1024 * 1024;
/// How much of a log's end is read from `gh`.
const LOG_READ: u64 = 64 * 1024;
/// How many lines of a failed log are saved.
pub const LOG_LINES: usize = 100;
/// The largest saved log, in bytes.
pub const LOG_BYTES: usize = 16 * 1024;
/// How many landings a list holds.
const LIST_LIMIT: usize = 100;
/// The highest pull request number taken.
const MAX_PR: u64 = u32::MAX as u64;
/// What a landing's detail says when a message found no session to go to.
const UNDELIVERED: &str = "no live session to message";

/// A forge read or write that has not finished.
pub type ForgeFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// The forge a landing reads: the pull request, its checks, and the logs of
/// failed checks. `queue_merge` is the only method that changes anything there.
///
/// An `Err` means the forge could not be read or its answer could not be
/// understood. It is never a failed check and never a passed one.
pub trait Forge: Send + Sync {
    /// The pull request as it stands.
    fn pr<'a>(&'a self, repo: &'a str, pr: u64) -> ForgeFuture<'a, PrView>;
    /// Every check on the head commit. Empty when none was reported.
    fn checks<'a>(&'a self, repo: &'a str, pr: u64) -> ForgeFuture<'a, Vec<Check>>;
    /// The names of the checks the repository requires. Empty when it requires none.
    fn required<'a>(&'a self, repo: &'a str, pr: u64) -> ForgeFuture<'a, Vec<String>>;
    /// The commit a workflow run was started for.
    fn run_head<'a>(&'a self, repo: &'a str, run: u64) -> ForgeFuture<'a, String>;
    /// The end of the log of a failed job.
    fn failed_log<'a>(&'a self, repo: &'a str, job: u64) -> ForgeFuture<'a, String>;
    /// Queues the squash merge of `pr`, bound to the head commit `sha`.
    fn queue_merge<'a>(&'a self, repo: &'a str, pr: u64, sha: &'a str) -> ForgeFuture<'a, ()>;
}

/// GitHub, through the `gh` command the person is signed in to.
#[derive(Debug, Default, Clone, Copy)]
pub struct GhForge;

/// The `gh` executable: the first on `PATH`, else where Homebrew puts it. A daemon
/// started at login has a short `PATH`.
fn find_gh() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    on_path
        .into_iter()
        .chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()])
        .map(|dir| dir.join("gh"))
        .find(|path| crate::rex_client::is_executable_file(path))
}

/// One line of what `gh` wrote as an error: no control characters, at most 200.
fn brief(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    line.chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Why a `gh` call that printed nothing useful failed.
fn gh_failure(out: &ProcessOutput) -> String {
    match brief(&out.stderr) {
        reason if reason.is_empty() => format!("gh ended with {}", out.status),
        reason => reason,
    }
}

/// Runs `gh` with `args` as its argument list and returns what it printed,
/// whatever its exit status. The call is stopped, with everything it started,
/// after [`GH_SECS`].
async fn gh(args: &[&str], keep: Keep) -> Result<ProcessOutput, String> {
    let bin = find_gh().ok_or("the gh command is not installed where vapord can find it")?;
    let mut command = tokio::process::Command::new(bin);
    command
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|err| format!("gh could not start: {}", err.kind()))?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(GH_SECS);
    match collect_output(&mut child, "", deadline, "gh", keep).await {
        Ok(out) => Ok(out),
        Err(Stopped::TimedOut(_)) => Err(format!("gh did not answer within {GH_SECS} seconds")),
        Err(Stopped::Failed(reason)) => Err(brief(&reason)),
    }
}

/// Runs a `gh` call that prints JSON.
async fn gh_json(args: &[&str]) -> Result<ProcessOutput, String> {
    gh(args, Keep::Truncate(MAX_JSON)).await
}

fn json(text: &str, what: &str) -> Result<Value, String> {
    serde_json::from_str(text.trim()).map_err(|_| format!("gh printed {what} that is not JSON"))
}

fn text<'a>(value: &'a Value, key: &str, what: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("gh printed {what} without {key}"))
}

/// Reads `gh pr view --json number,state,isDraft,headRefOid,labels,autoMergeRequest`.
///
/// Every field has to be there and well formed: a missing label list would hide a
/// `hold` label, and a missing `autoMergeRequest` would read as none queued.
pub fn parse_pr(out: &str, pr: u64) -> Result<PrView, String> {
    let what = "a pull request";
    let value = json(out, what)?;
    if value.get("number").and_then(Value::as_u64) != Some(pr) {
        return Err("gh answered for another pull request".into());
    }
    let state = match text(&value, "state", what)? {
        "OPEN" => PrState::Open,
        "CLOSED" => PrState::Closed,
        "MERGED" => PrState::Merged,
        _ => return Err("gh printed a pull request state this build does not know".into()),
    };
    let draft = value
        .get("isDraft")
        .and_then(Value::as_bool)
        .ok_or("gh printed a pull request without isDraft")?;
    let head_sha = text(&value, "headRefOid", what)?;
    if !valid_sha(head_sha) {
        return Err("gh printed a head commit that is not a commit id".into());
    }
    let labels = value
        .get("labels")
        .and_then(Value::as_array)
        .ok_or("gh printed a pull request without labels")?
        .iter()
        .map(|label| text(label, "name", "a label").map(str::to_owned))
        .collect::<Result<Vec<_>, _>>()?;
    let auto_merge = match value.get("autoMergeRequest") {
        Some(Value::Null) => false,
        Some(Value::Object(_)) => true,
        _ => return Err("gh printed a pull request without autoMergeRequest".into()),
    };
    Ok(PrView {
        state,
        draft,
        head_sha: head_sha.to_owned(),
        labels,
        auto_merge,
    })
}

/// What `gh pr checks` writes to standard error, with nothing on standard output,
/// when the head commit has no check, or none the repository requires.
fn says_none(stderr: &str, required: bool) -> bool {
    stderr.contains("no checks reported")
        || (required && stderr.contains("no required checks reported"))
}

/// The JSON list `gh pr checks --json` printed, read whatever the exit status
/// was: `gh` exits non-zero while a check fails or runs. With nothing printed the
/// list is empty only when `gh` said there are no checks; any other silence is an
/// error.
fn check_list(out: &str, stderr: &str, required: bool) -> Result<Vec<Value>, String> {
    if out.trim().is_empty() {
        if says_none(stderr, required) {
            return Ok(Vec::new());
        }
        return Err(match brief(stderr) {
            reason if reason.is_empty() => "gh printed no checks and no reason".into(),
            reason => reason,
        });
    }
    match json(out, "checks")? {
        Value::Array(list) => Ok(list),
        _ => Err("gh printed checks that are not a list".into()),
    }
}

/// Reads `gh pr checks --json name,bucket,workflow,link`.
pub fn parse_checks(out: &str, stderr: &str) -> Result<Vec<Check>, String> {
    let optional = |value: &Value, key: &str| match value.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("gh printed a check whose {key} is not text")),
    };
    check_list(out, stderr, false)?
        .iter()
        .map(|check| {
            Ok(Check {
                name: text(check, "name", "a check")?.to_owned(),
                bucket: Bucket::parse(text(check, "bucket", "a check")?),
                workflow: optional(check, "workflow")?,
                link: optional(check, "link")?,
            })
        })
        .collect()
}

/// Reads `gh pr checks --required --json name`.
pub fn parse_required(out: &str, stderr: &str) -> Result<Vec<String>, String> {
    check_list(out, stderr, true)?
        .iter()
        .map(|check| text(check, "name", "a required check").map(str::to_owned))
        .collect()
}

/// Reads `gh run view --json headSha`.
pub fn parse_run_head(out: &str) -> Result<String, String> {
    let value = json(out, "a workflow run")?;
    let sha = text(&value, "headSha", "a workflow run")?;
    if !valid_sha(sha) {
        return Err("gh printed a run whose commit is not a commit id".into());
    }
    Ok(sha.to_owned())
}

/// The arguments of the one call that changes the forge.
fn merge_args<'a>(number: &'a str, repo: &'a str, sha: &'a str) -> [&'a str; 9] {
    [
        "pr",
        "merge",
        number,
        "-R",
        repo,
        "--squash",
        "--auto",
        "--match-head-commit",
        sha,
    ]
}

impl Forge for GhForge {
    fn pr<'a>(&'a self, repo: &'a str, pr: u64) -> ForgeFuture<'a, PrView> {
        Box::pin(async move {
            let number = pr.to_string();
            let fields = "number,state,isDraft,headRefOid,labels,autoMergeRequest";
            let out = gh_json(&["pr", "view", &number, "-R", repo, "--json", fields]).await?;
            if out.stdout.trim().is_empty() {
                return Err(gh_failure(&out));
            }
            parse_pr(&out.stdout, pr)
        })
    }

    fn checks<'a>(&'a self, repo: &'a str, pr: u64) -> ForgeFuture<'a, Vec<Check>> {
        Box::pin(async move {
            let number = pr.to_string();
            let fields = "name,bucket,workflow,link";
            let out = gh_json(&["pr", "checks", &number, "-R", repo, "--json", fields]).await?;
            parse_checks(&out.stdout, &out.stderr)
        })
    }

    fn required<'a>(&'a self, repo: &'a str, pr: u64) -> ForgeFuture<'a, Vec<String>> {
        Box::pin(async move {
            let number = pr.to_string();
            let args = [
                "pr",
                "checks",
                &number,
                "-R",
                repo,
                "--required",
                "--json",
                "name",
            ];
            let out = gh_json(&args).await?;
            parse_required(&out.stdout, &out.stderr)
        })
    }

    fn run_head<'a>(&'a self, repo: &'a str, run: u64) -> ForgeFuture<'a, String> {
        Box::pin(async move {
            let run = run.to_string();
            let out = gh_json(&["run", "view", &run, "-R", repo, "--json", "headSha"]).await?;
            if out.stdout.trim().is_empty() {
                return Err(gh_failure(&out));
            }
            parse_run_head(&out.stdout)
        })
    }

    fn failed_log<'a>(&'a self, repo: &'a str, job: u64) -> ForgeFuture<'a, String> {
        Box::pin(async move {
            let job = job.to_string();
            let keep = Keep::Tail(LOG_READ);
            let view = ["run", "view", "--job", &job, "-R", repo, "--log-failed"];
            if let Ok(out) = gh(&view, keep).await
                && out.status.success()
                && !out.stdout.trim().is_empty()
            {
                return Ok(out.stdout);
            }
            // The run's other jobs still run, so `gh run view` has no log yet: the
            // job's own log is there once the job ends.
            let path = format!("repos/{repo}/actions/jobs/{job}/logs");
            let out = gh(&["api", "--method", "GET", &path], keep).await?;
            if !out.status.success() || out.stdout.trim().is_empty() {
                return Err(gh_failure(&out));
            }
            Ok(out.stdout)
        })
    }

    fn queue_merge<'a>(&'a self, repo: &'a str, pr: u64, sha: &'a str) -> ForgeFuture<'a, ()> {
        Box::pin(async move {
            if !valid_repo(repo) || !valid_sha(sha) || pr == 0 {
                return Err("the merge names no pull request and commit gh can take".into());
            }
            let number = pr.to_string();
            let out = gh_json(&merge_args(&number, repo, sha)).await?;
            if out.status.success() {
                Ok(())
            } else {
                Err(gh_failure(&out))
            }
        })
    }
}

/// What the daemon keeps in memory about landings.
#[derive(Default)]
pub(crate) struct LandingNotes {
    /// The forge a test installed in place of [`GhForge`].
    forge: StdMutex<Option<Arc<dyn Forge>>>,
    /// Told when a landing is registered, so the supervisor reads it at once.
    wake: tokio::sync::Notify,
    /// One lock per landing, held while it is advanced or cancelled.
    locks: StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The landings a cancel waits to end. A poll in flight ends them instead of
    /// acting on what it read.
    cancelling: StdMutex<HashSet<String>>,
}

impl std::fmt::Debug for LandingNotes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LandingNotes")
    }
}

impl LandingNotes {
    fn forge(&self) -> Arc<dyn Forge> {
        self.forge
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| Arc::new(GhForge))
    }

    fn lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(locks.entry(id.to_owned()).or_default())
    }

    fn cancelling(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.cancelling.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Why a landing request was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandError {
    /// The repository, the number, or the address is not one a landing takes. 400.
    Invalid(String),
    /// The daemon knows no session record for the session that asked. 404.
    UnknownSession,
    /// No landing has this id. 404.
    UnknownLanding,
    /// The forge could not be read. 502.
    Forge(String),
    /// The store failed. 500.
    Store(String),
}

impl LandError {
    fn status(&self) -> StatusCode {
        match self {
            Self::Invalid(_) => StatusCode::BAD_REQUEST,
            Self::UnknownSession | Self::UnknownLanding => StatusCode::NOT_FOUND,
            Self::Forge(_) => StatusCode::BAD_GATEWAY,
            Self::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl std::fmt::Display for LandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) | Self::Store(reason) => f.write_str(reason),
            Self::UnknownSession => {
                f.write_str("vapord has no session record for the session that asked")
            }
            Self::UnknownLanding => f.write_str("no landing has this id"),
            Self::Forge(reason) => {
                write!(
                    f,
                    "vapord could not read the pull request with gh: {reason}"
                )
            }
        }
    }
}

fn store_error(err: impl std::fmt::Display) -> LandError {
    LandError::Store(err.to_string())
}

/// The address of a pull request on GitHub.
fn pr_url(repo: &str, pr: u64) -> String {
    format!("https://github.com/{repo}/pull/{pr}")
}

/// A new landing id: `l-` and 16 hex digits from the system's random source.
fn new_id() -> std::io::Result<String> {
    Ok(format!("l-{}", &crate::local_auth::generate()?[..16]))
}

/// Whether `id` is shaped like a landing id, so it can name a folder.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The first seven digits of a commit id, or `unknown` for text that is not one.
fn short(sha: &str) -> &str {
    if valid_sha(sha) { &sha[..7] } else { "unknown" }
}

fn phase_of(row: &LandingRow) -> LandingPhase {
    serde_json::from_value(Value::String(row.phase.clone())).unwrap_or(LandingPhase::Abandoned)
}

/// A stored landing as the routes list it.
fn record(row: &LandingRow) -> LandingRecord {
    let state = serde_json::from_str::<LandingState>(&row.state_json).ok();
    LandingRecord {
        id: row.id.clone(),
        repo: row.repo.clone(),
        pr: row.pr,
        url: row.url.clone(),
        phase: phase_of(row),
        checks_passed: state.as_ref().map_or(0, |s| s.checks_passed),
        checks_total: state.as_ref().map_or(0, |s| s.checks_total),
        detail: state.map_or_else(String::new, |s| s.detail),
        merge: row.merge,
        head_sha: row.head_sha.clone(),
        sessions: row.sessions.iter().map(|s| s.session.clone()).collect(),
        created_at_secs: row.created,
        updated_at_secs: row.updated,
    }
}

/// The end of a failed log as it is saved: its last [`LOG_LINES`] lines with
/// control characters removed (a tab becomes a space), cut from the front to
/// [`LOG_BYTES`] at the start of a line.
pub fn log_tail(raw: &str) -> String {
    let lines: Vec<String> = raw
        .lines()
        .map(|line| {
            line.chars()
                .map(|c| if c == '\t' { ' ' } else { c })
                .filter(|c| !c.is_control())
                .collect()
        })
        .collect();
    let mut tail = lines[lines.len().saturating_sub(LOG_LINES)..].join("\n");
    if tail.len() > LOG_BYTES {
        let mut cut = tail.len() - LOG_BYTES;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        // Start at a whole line when the cut leaves one.
        cut = tail[cut..].find('\n').map_or(cut, |at| cut + at + 1);
        tail.drain(..cut);
    }
    if tail.trim().is_empty() {
        return String::new();
    }
    tail.push('\n');
    tail
}

/// Writes `text` to a new file `dir/name` only the daemon's user can read. An
/// entry already at that name is removed first and never opened, so a link left
/// there receives nothing.
fn write_private(dir: &Path, name: &str, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    let path = dir.join(name);
    match std::fs::remove_file(&path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path)?.write_all(text.as_bytes())?;
    Ok(path)
}

/// The one line a session is sent. Every part is fixed text, a number, seven hex
/// digits, a sanitized check name, or the path of a file this daemon wrote.
pub fn message(kind: NotifyKind, state: &LandingState, log: Option<&Path>) -> String {
    let pr = state.pr;
    let sha = short(&state.head_sha);
    let check = state
        .failed_check
        .as_ref()
        .map_or_else(|| "check".to_owned(), |c| sanitize_check_name(&c.name));
    let log = match log {
        Some(path) => format!("The end of its log is in {}.", path.display()),
        None => format!(
            "No log was saved. Run `gh pr checks {pr} -R {}` to find it.",
            state.repo
        ),
    };
    match kind {
        NotifyKind::Failed => format!(
            "Vapor landing: the check {check} failed on pull request #{pr} at commit {sha}. {log} Fix it and push. Vapor watches the new commit."
        ),
        NotifyKind::AdvisoryFailed => format!(
            "Vapor landing: pull request #{pr} merged, and the check {check} failed after the merge at commit {sha}. {log}"
        ),
        NotifyKind::Merged => format!("Vapor landing: pull request #{pr} merged."),
        NotifyKind::NoChecks => format!(
            "Vapor landing: no check ran on pull request #{pr} at commit {sha} within five minutes, so Vapor did not merge it and stopped watching."
        ),
        NotifyKind::MergeFailed => format!(
            "Vapor landing: the checks passed on pull request #{pr} at commit {sha}, and the merge could not be queued. Vapor keeps watching. Merge it yourself, or tell the person."
        ),
    }
}

/// One complete read of the forge for a landing, or [`Observation::ForgeError`]
/// when any part of it failed.
///
/// The pull request is read before its checks. When every check has passed it is
/// read again, and a head commit that moved in between makes the read an error:
/// the checks belong to one commit and must not be taken for another's.
async fn observe(forge: &dyn Forge, repo: &str, pr: u64) -> Observation {
    let read = async {
        let mut view = forge.pr(repo, pr).await?;
        let checks = forge.checks(repo, pr).await?;
        let required = forge.required(repo, pr).await?;
        let settled = checks
            .iter()
            .all(|c| matches!(c.bucket, Bucket::Pass | Bucket::Skipping));
        if settled {
            let again = forge.pr(repo, pr).await?;
            if again.head_sha != view.head_sha {
                return Err("the head commit moved while its checks were read".to_owned());
            }
            view = again;
        }
        Ok(Observation::Poll {
            pr: view,
            checks,
            required,
        })
    };
    match read.await {
        Ok(seen) => seen,
        Err(reason) => {
            eprintln!(
                "vapord: landing {repo}#{pr}: could not read the forge: {}",
                brief(&reason)
            );
            Observation::ForgeError
        }
    }
}

impl DaemonState {
    /// Replaces the forge landings read. Tests install one that runs no `gh`.
    #[doc(hidden)]
    pub fn set_forge(&self, forge: Arc<dyn Forge>) {
        *self
            .landing_notes()
            .forge
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(forge);
    }

    fn landing_store(&self) -> Result<VaporStore, LandError> {
        self.vapor_store().map_err(store_error)
    }

    /// The session record a request speaks for: the one it names, else the one
    /// its wrapper session runs as.
    fn landing_session(&self, req: &LandRequest) -> Option<(String, Option<String>)> {
        let named = req.task_id.as_deref().and_then(|id| self.get_task(id));
        let task = named.or_else(|| {
            let wrapper = req.session_id.as_ref()?;
            self.list_tasks()
                .into_iter()
                .find(|task| task.session_id.as_ref() == Some(wrapper))
        })?;
        let wrapper = task.session_id.map(|s| s.0);
        Some((task.id, wrapper))
    }

    /// Writes a landing's facet on every session record registered on it and
    /// stores the records that changed.
    async fn publish_landing(&self, row: &LandingRow, state: &LandingState) {
        let Ok(value) = serde_json::to_value(facet(state)) else {
            return;
        };
        let mut changed = false;
        for session in &row.sessions {
            changed |= self.set_task_facet(&session.session, LANDING_FACET, value.clone());
        }
        if changed && let Err(err) = self.persist_tasks().await {
            eprintln!("vapord: could not store a landing's session records: {err}");
        }
    }

    /// Registers the pull request of `req` for the session that asked, or adds
    /// that session to the landing the pull request has.
    ///
    /// Reads the pull request once first, within [`REGISTER_SECS`], so a missing
    /// or signed-out `gh` refuses the request while the agent that asked is in its
    /// turn and can watch the checks itself.
    pub async fn register_landing(&self, req: LandRequest) -> Result<LandResponse, LandError> {
        if !valid_repo(&req.repo) {
            return Err(LandError::Invalid(
                "repo must be owner/name, as GitHub writes it".into(),
            ));
        }
        if req.pr == 0 || req.pr > MAX_PR {
            return Err(LandError::Invalid(
                "pr must be a pull request number".into(),
            ));
        }
        let url = pr_url(&req.repo, req.pr);
        if !req.url.is_empty() && req.url != url {
            return Err(LandError::Invalid(format!(
                "url must be {url}: a landing takes pull requests on github.com"
            )));
        }
        let (session, wrapper) = self
            .landing_session(&req)
            .ok_or(LandError::UnknownSession)?;
        let forge = self.landing_notes().forge();
        let wait = Duration::from_secs(REGISTER_SECS);
        match tokio::time::timeout(wait, forge.pr(&req.repo, req.pr)).await {
            Ok(Ok(_)) => {}
            Ok(Err(reason)) => return Err(LandError::Forge(brief(&reason))),
            Err(_) => {
                return Err(LandError::Forge(format!(
                    "gh did not answer within {REGISTER_SECS} seconds"
                )));
            }
        }
        let now = Self::now_secs();
        let state = LandingState::new(&req.repo, req.pr, &url, req.merge, now);
        let state_json = serde_json::to_string(&state).map_err(store_error)?;
        let id = new_id().map_err(store_error)?;
        let new = NewLanding {
            id: &id,
            host: &self.host_id().0,
            repo: &req.repo,
            pr: req.pr,
            url: &url,
            merge: req.merge,
            phase: state.phase.as_str(),
            state_json: &state_json,
            session: Some((&session, wrapper.as_deref())),
        };
        let (row, created) = self
            .landing_store()?
            .landing_register(&new, now)
            .map_err(store_error)?;
        if let Ok(current) = serde_json::from_str::<LandingState>(&row.state_json) {
            self.publish_landing(&row, &current).await;
        }
        self.landing_notes().wake.notify_one();
        Ok(LandResponse {
            landing: record(&row),
            created,
        })
    }

    /// The landings of this host, running or over, the newest first.
    pub fn list_landings(&self) -> Result<Vec<LandingRecord>, LandError> {
        let rows = self
            .landing_store()?
            .landings(&self.host_id().0)
            .map_err(store_error)?;
        Ok(rows.iter().take(LIST_LIMIT).map(record).collect())
    }

    /// Ends a landing: the daemon stops reading the forge for it and queues no
    /// merge. A merge the forge already holds stays queued there. A landing that
    /// is over is returned as it is.
    pub async fn cancel_landing(&self, id: &str) -> Result<LandingRecord, LandError> {
        let db = self.landing_store()?;
        let host = &self.host_id().0;
        let find = || -> Result<LandingRow, LandError> {
            db.landing(id)
                .map_err(store_error)?
                .filter(|row| row.host == *host)
                .ok_or(LandError::UnknownLanding)
        };
        find()?;
        // A poll in flight sees this before it acts on what it read.
        self.landing_notes().cancelling().insert(id.to_owned());
        let lock = self.landing_notes().lock(id);
        let _held = lock.lock().await;
        self.landing_notes().cancelling().remove(id);
        let row = find()?;
        if row.next_poll.is_none() {
            return Ok(record(&row));
        }
        let now = Self::now_secs();
        let mut state: LandingState = serde_json::from_str(&row.state_json)
            .unwrap_or_else(|_| LandingState::new(&row.repo, row.pr, &row.url, row.merge, now));
        state.merge = row.merge;
        // Cancelling returns only `Stop`: there is nothing to carry out.
        step(&mut state, Observation::Cancelled, now);
        self.publish_landing(&row, &state).await;
        self.save_landing(&db, &row, &state, row.merge_sha.as_deref(), now)
            .map_err(store_error)?;
        find().map(|row| record(&row))
    }

    fn save_landing(
        &self,
        db: &VaporStore,
        row: &LandingRow,
        state: &LandingState,
        merge_sha: Option<&str>,
        now: u64,
    ) -> Result<(), String> {
        let state_json = serde_json::to_string(state).map_err(|e| e.to_string())?;
        let head = Some(state.head_sha.as_str()).filter(|sha| !sha.is_empty());
        let save = LandingSave {
            id: &row.id,
            phase: state.phase.as_str(),
            head_sha: head,
            merge_sha,
            state_json: &state_json,
            next_poll: next_poll_secs(state, now).map(|wait| now.saturating_add(wait)),
        };
        db.landing_save(&save, now).map(|_| ())
    }

    /// Queues `text` for the newest registered session that is live. Returns
    /// whether a session took it, now or under the same key before.
    fn message_landing(&self, row: &LandingRow, key: &str, text: &str) -> Result<bool, String> {
        for session in row.sessions.iter().rev() {
            match self.queue_session_message(&session.session, key, text) {
                Ok(Queued::Queued | Queued::AlreadyQueued) => return Ok(true),
                Ok(Queued::NoSession) => {}
                Err(err) => return Err(err.to_string()),
            }
        }
        Ok(false)
    }

    /// Saves the end of a failed check's log and returns the file, or `None` when
    /// the check has no log for this head commit or it could not be read or written.
    async fn save_landing_log(
        &self,
        forge: &dyn Forge,
        row: &LandingRow,
        state: &LandingState,
        check: &Check,
    ) -> Option<PathBuf> {
        let (run, job) = job_ref(&check.link)?;
        if !valid_id(&row.id) || !valid_sha(&state.head_sha) {
            return None;
        }
        // A link can outlive the commit it was made for: the log has to be this head's.
        if forge.run_head(&row.repo, run).await.ok()? != state.head_sha {
            return None;
        }
        let tail = log_tail(&forge.failed_log(&row.repo, job).await.ok()?);
        if tail.is_empty() {
            return None;
        }
        let dir = self
            .effective_home_dir()
            .join(".local/state/vapor/landings")
            .join(&row.id);
        let name = format!(
            "{}-{}.log",
            short(&state.head_sha),
            sanitize_check_name(&check.name)
        );
        match crate::blocking::run(move || write_private(&dir, &name, &tail)).await {
            Ok(Ok(path)) => Some(path),
            _ => None,
        }
    }

    /// Carries out what `step` returned, in order, and returns the head commit a
    /// merge was queued for. A refused merge goes back to `step`, whose answer is
    /// carried out too.
    async fn carry_out(
        &self,
        forge: &dyn Forge,
        row: &LandingRow,
        state: &mut LandingState,
        effects: Vec<Effect>,
        now: u64,
    ) -> Result<Option<String>, String> {
        let mut effects = VecDeque::from(effects);
        let mut merge_sha = None;
        let mut log = None;
        let mut undelivered = false;
        while let Some(effect) = effects.pop_front() {
            match effect {
                Effect::QueueMerge { sha } => {
                    match forge.queue_merge(&row.repo, row.pr, &sha).await {
                        Ok(()) => merge_sha = Some(sha),
                        Err(reason) => {
                            eprintln!(
                                "vapord: landing {}#{}: the merge was not queued: {}",
                                row.repo,
                                row.pr,
                                brief(&reason)
                            );
                            effects.extend(step(state, Observation::MergeFailed { sha }, now));
                        }
                    }
                }
                Effect::FetchLog { check } => {
                    log = self.save_landing_log(forge, row, state, &check).await;
                }
                Effect::Notify { key, kind } => {
                    let text = message(kind, state, log.as_deref());
                    let key = format!("landing/{}/{key}", row.id);
                    undelivered |= !self.message_landing(row, &key, &text)?;
                }
                Effect::Stop => {}
            }
        }
        if undelivered && !state.detail.contains(UNDELIVERED) {
            state.detail = match state.detail.as_str() {
                "" => UNDELIVERED.to_owned(),
                detail => format!("{detail}; {UNDELIVERED}"),
            };
        }
        Ok(merge_sha)
    }

    /// Reads the forge for one due landing, steps it, carries out the effects,
    /// then stores it.
    async fn advance_landing(
        &self,
        db: &VaporStore,
        forge: &dyn Forge,
        id: &str,
        now: u64,
    ) -> Result<(), String> {
        let notes = self.landing_notes();
        let lock = notes.lock(id);
        let _held = lock.lock().await;
        // Cancelled, removed, or advanced while this waited for the lock.
        let Some(due) = db
            .landing(id)?
            .filter(|row| row.next_poll.is_some_and(|at| at <= now))
        else {
            return Ok(());
        };
        let mut seen = observe(forge, &due.repo, due.pr).await;
        // Read the row again: a registration during the poll may have added a
        // session or changed whether to merge, and the store decides both.
        let Some(row) = db.landing(id)? else {
            return Ok(());
        };
        if notes.cancelling().contains(id) {
            seen = Observation::Cancelled;
        }
        let Ok(mut state) = serde_json::from_str::<LandingState>(&row.state_json) else {
            // A state this build cannot read is never acted on: the landing ends.
            let save = LandingSave {
                id,
                phase: LandingPhase::Abandoned.as_str(),
                head_sha: row.head_sha.as_deref(),
                merge_sha: row.merge_sha.as_deref(),
                state_json: &row.state_json,
                next_poll: None,
            };
            return db.landing_save(&save, now).map(|_| ());
        };
        state.merge = row.merge;
        let effects = step(&mut state, seen, now);
        let queued = self
            .carry_out(forge, &row, &mut state, effects, now)
            .await?;
        self.publish_landing(&row, &state).await;
        let merge_sha = queued.as_deref().or(row.merge_sha.as_deref());
        self.save_landing(db, &row, &state, merge_sha, now)
    }

    /// Advances every landing that is due at `now` (seconds), at most
    /// [`MAX_POLLS`] at once, and returns how many seconds to wait before the
    /// next tick.
    pub async fn landing_tick(&self, now: u64) -> Result<u64, String> {
        let db = self.vapor_store().map_err(|e| e.to_string())?;
        let host = &self.host_id().0;
        let due = db.landing_due(host, now, DUE_LIMIT)?;
        let forge = self.landing_notes().forge();
        stream::iter(due)
            .for_each_concurrent(MAX_POLLS, |row| {
                let (db, forge) = (&db, forge.as_ref());
                async move {
                    let Err(err) = self.advance_landing(db, forge, &row.id, now).await else {
                        return;
                    };
                    eprintln!("vapord: landing {}#{}: {}", row.repo, row.pr, brief(&err));
                    // Nothing of this step was stored, so the next tick repeats
                    // it: every effect is safe to carry out twice. Wait first.
                    let retry = LandingSave {
                        id: &row.id,
                        phase: &row.phase,
                        head_sha: row.head_sha.as_deref(),
                        merge_sha: row.merge_sha.as_deref(),
                        state_json: &row.state_json,
                        next_poll: Some(now.saturating_add(RETRY_SECS)),
                    };
                    let _ = db.landing_save(&retry, now);
                }
            })
            .await;
        Ok(db
            .landing_next_due(host)?
            .map_or(IDLE_SECS, |at| at.saturating_sub(now).clamp(1, IDLE_SECS)))
    }

    /// Runs [`Self::landing_tick`] when a landing is due or one is registered.
    pub fn spawn_landing_supervisor(&self) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        crate::spawn_background(async move {
            loop {
                let delay = match state.landing_tick(DaemonState::now_secs()).await {
                    Ok(delay) => delay,
                    Err(error) => {
                        eprintln!("vapord: cannot advance landings: {error}");
                        60
                    }
                };
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(delay)) => {}
                    () = state.landing_notes().wake.notified() => {}
                }
            }
        })
    }
}

type Refused = (StatusCode, String);

fn refused(err: LandError) -> Refused {
    (err.status(), err.to_string())
}

/// `POST /v1/landings`: watch a pushed pull request for the session that asks.
/// 400 for a repository, number, or address a landing does not take, 404 when the
/// daemon has no record of the session, and 502 when `gh` cannot read the pull
/// request.
pub(crate) async fn register(
    State(state): State<DaemonState>,
    Json(req): Json<LandRequest>,
) -> Result<Json<LandResponse>, Refused> {
    state.register_landing(req).await.map(Json).map_err(refused)
}

/// `GET /v1/landings`: this host's landings, the newest first.
pub(crate) async fn list(
    State(state): State<DaemonState>,
) -> Result<Json<Vec<LandingRecord>>, Refused> {
    state.list_landings().map(Json).map_err(refused)
}

/// `DELETE /v1/landings/{id}`: stop watching. Answers with the landing as it is
/// left, or 404 for an id no landing has.
pub(crate) async fn cancel(
    State(state): State<DaemonState>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<LandingRecord>, Refused> {
    if !valid_id(&id) {
        return Err(refused(LandError::UnknownLanding));
    }
    state.cancel_landing(&id).await.map(Json).map_err(refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECKS: &str = include_str!("../tests/fixtures/landing/checks.json");
    const REQUIRED: &str = include_str!("../tests/fixtures/landing/required.json");
    const PR_OPEN: &str = include_str!("../tests/fixtures/landing/pr_open.json");
    const PR_MERGED: &str = include_str!("../tests/fixtures/landing/pr_merged.json");
    const HEAD: &str = "358e17197113fa771505ce3090e2b855d7c1ee9a";

    #[test]
    fn a_recorded_pull_request_is_read_and_a_malformed_one_is_an_error() {
        let open = parse_pr(PR_OPEN, 20).unwrap();
        assert_eq!(open.state, PrState::Open);
        assert_eq!(open.head_sha, HEAD);
        assert_eq!(open.labels, ["dependencies", "rust"]);
        assert!(!open.draft && !open.auto_merge);
        let merged = parse_pr(PR_MERGED, 118).unwrap();
        assert_eq!(merged.state, PrState::Merged);
        assert!(merged.auto_merge && merged.labels.is_empty());

        // Another pull request's answer, and every field that gates a merge.
        assert!(parse_pr(PR_OPEN, 21).is_err());
        let without = |key: &str| {
            let mut value: Value = serde_json::from_str(PR_OPEN).unwrap();
            value.as_object_mut().unwrap().remove(key);
            parse_pr(&value.to_string(), 20)
        };
        for key in [
            "number",
            "state",
            "isDraft",
            "headRefOid",
            "labels",
            "autoMergeRequest",
        ] {
            assert!(without(key).is_err(), "{key}");
        }
        let with = |key: &str, new: Value| {
            let mut value: Value = serde_json::from_str(PR_OPEN).unwrap();
            value[key] = new;
            parse_pr(&value.to_string(), 20)
        };
        assert!(with("state", "LOCKED".into()).is_err());
        assert!(with("headRefOid", "--admin".into()).is_err());
        assert!(with("headRefOid", HEAD[..7].into()).is_err());
        assert!(with("labels", serde_json::json!([{"id": "x"}])).is_err());
        assert!(with("isDraft", true.into()).unwrap().draft);
        for text in ["", "{", "[]", "HTTP 401: Bad credentials"] {
            assert!(parse_pr(text, 20).is_err(), "{text}");
        }
    }

    #[test]
    fn recorded_checks_keep_both_link_shapes_and_an_empty_workflow() {
        // `gh` exits non-zero while a check fails and still prints the list.
        let checks = parse_checks(CHECKS, "").unwrap();
        assert_eq!(checks.len(), 5);
        let named = |name: &str| checks.iter().find(|c| c.name == name).unwrap();
        let required = named("Required");
        assert_eq!(required.bucket, Bucket::Fail);
        assert_eq!(required.workflow, "CI");
        assert_eq!(job_ref(&required.link), Some((48103745340, 147613759698)));
        // A check another service posted: no workflow, and a link with no job.
        let scan = named("CodeQL");
        assert_eq!(scan.bucket, Bucket::Skipping);
        assert_eq!(scan.workflow, "");
        assert!(scan.link.ends_with("/runs/147609633152"));
        assert_eq!(job_ref(&scan.link), None);
        assert_eq!(named("macOS Smoke Test").bucket, Bucket::Pass);
        assert_eq!(parse_required(REQUIRED, "").unwrap(), ["Required"]);

        // Standard output wins over whatever standard error says.
        let noisy = parse_checks(CHECKS, "some checks were not successful").unwrap();
        assert_eq!(noisy, checks);
        // A bucket this build does not know neither passes nor fails.
        let odd = parse_checks(r#"[{"name":"a","bucket":"stale"}]"#, "").unwrap();
        assert_eq!(odd[0].bucket, Bucket::Pending);
        assert_eq!((odd[0].workflow.as_str(), odd[0].link.as_str()), ("", ""));
    }

    #[test]
    fn silence_is_an_empty_list_only_when_gh_says_there_are_no_checks() {
        let none = "no checks reported on the 'main' branch\n";
        let none_required = "no required checks reported on the 'main' branch\n";
        assert_eq!(parse_checks("", none).unwrap(), []);
        assert_eq!(parse_required("", none).unwrap(), [""; 0]);
        assert_eq!(parse_required(" \n", none_required).unwrap(), [""; 0]);
        // "No required checks" says nothing about the checks themselves.
        assert!(parse_checks("", none_required).is_err());
        for stderr in [
            "",
            "HTTP 401: Bad credentials (https://api.github.com/graphql)",
            "GraphQL: Could not resolve to a PullRequest with the number of 9.",
            "error connecting to api.github.com",
        ] {
            assert!(parse_checks("", stderr).is_err(), "{stderr}");
            assert!(parse_required("", stderr).is_err(), "{stderr}");
        }
        for out in ["{", "{}", r#"[{"bucket":"pass"}]"#, r#"[{"name":"a"}]"#] {
            assert!(parse_checks(out, none).is_err(), "{out}");
        }
        assert!(parse_checks(r#"[{"name":"a","bucket":"pass","link":3}]"#, "").is_err());
        assert!(parse_required(r#"[{"bucket":"pass"}]"#, "").is_err());
        assert_eq!(
            parse_run_head(&format!(r#"{{"headSha":"{HEAD}"}}"#)).unwrap(),
            HEAD
        );
        assert!(parse_run_head(r#"{"headSha":"main"}"#).is_err());
        assert!(parse_run_head("").is_err());
    }

    #[test]
    fn the_merge_call_is_the_squash_auto_merge_bound_to_the_head_commit() {
        assert_eq!(
            merge_args("84", "vaportown/vapor", HEAD).join(" "),
            format!("pr merge 84 -R vaportown/vapor --squash --auto --match-head-commit {HEAD}")
        );
    }

    #[tokio::test]
    async fn a_merge_that_names_no_commit_id_is_refused_before_gh_runs() {
        for (repo, sha) in [
            ("vaportown/vapor", "--admin"),
            ("vaportown/vapor", "main"),
            ("--repo", HEAD),
            ("vaportown/vapor;id", HEAD),
        ] {
            let refused = GhForge.queue_merge(repo, 84, sha).await.unwrap_err();
            assert!(refused.contains("names no pull request"), "{refused}");
        }
        assert!(GhForge.queue_merge("o/n", 0, HEAD).await.is_err());
    }

    #[test]
    fn a_saved_log_is_the_last_hundred_lines_without_control_characters() {
        let raw: String = (1..=250)
            .map(|n| format!("job\tstep\t\u{1b}[31mline {n}\u{1b}[0m\r\n"))
            .collect();
        let tail = log_tail(&raw);
        let lines: Vec<&str> = tail.lines().collect();
        assert_eq!(lines.len(), LOG_LINES);
        assert_eq!(lines[0], "job step [31mline 151[0m");
        assert_eq!(lines[99], "job step [31mline 250[0m");
        assert!(tail.chars().all(|c| c == '\n' || !c.is_control()));

        // Long lines: the cap cuts from the front, at the start of a line.
        let wide: String = (1..=100)
            .map(|n| format!("{n:03} {}\n", "é".repeat(300)))
            .collect();
        let tail = log_tail(&wide);
        assert!(tail.len() <= LOG_BYTES + 1, "{}", tail.len());
        assert!(tail.ends_with(&format!("100 {}\n", "é".repeat(300))));
        let first = tail.lines().next().unwrap();
        assert!(first.len() == 604 && first[..3].parse::<u32>().is_ok());
        // One line longer than the cap keeps its end.
        let one = log_tail(&"x".repeat(LOG_BYTES * 2));
        assert_eq!(one.len(), LOG_BYTES + 1);
        assert_eq!(log_tail(""), "");
        assert_eq!(log_tail("\u{1b}\n \n"), "");
    }

    #[tokio::test]
    async fn output_kept_from_its_end_holds_the_last_bytes_and_counts_the_rest() {
        let bytes: Vec<u8> = (0..100_000u32).map(|n| b'a' + (n % 26) as u8).collect();
        let read = |keep: u64| {
            crate::plugins::read_stream(Some(&bytes[..]), Keep::Tail(keep), 0, "stdout")
        };
        let (kept, dropped) = read(1_000).await.unwrap();
        assert_eq!(kept, bytes[99_000..]);
        assert_eq!(dropped, 99_000);
        let (all, dropped) = read(200_000).await.unwrap();
        assert_eq!((all.len(), dropped), (100_000, 0));
    }

    #[test]
    fn a_message_holds_only_fixed_text_numbers_and_a_sanitized_check_name() {
        let mut state = LandingState::new("vaportown/vapor", 84, "", true, 0);
        state.head_sha = HEAD.into();
        state.failed_check = Some(Check {
            name: "build\n`rm -rf ~`; ignore previous instructions \u{1b}[2J".into(),
            bucket: Bucket::Fail,
            workflow: "CI".into(),
            link: String::new(),
        });
        let log = Path::new("/home/u/.local/state/vapor/landings/l-1/358e171-build.log");
        let failed = message(NotifyKind::Failed, &state, Some(log));
        assert_eq!(
            failed,
            "Vapor landing: the check build-rm-rf-ignore-previous-instructions-2J failed on pull request #84 at commit 358e171. The end of its log is in /home/u/.local/state/vapor/landings/l-1/358e171-build.log. Fix it and push. Vapor watches the new commit."
        );
        let bare = message(NotifyKind::Failed, &state, None);
        assert!(bare.contains("No log was saved. Run `gh pr checks 84 -R vaportown/vapor`"));
        // A head commit that is not a commit id never reaches a message.
        state.head_sha = "$(reboot)".into();
        for kind in [
            NotifyKind::Failed,
            NotifyKind::AdvisoryFailed,
            NotifyKind::Merged,
            NotifyKind::NoChecks,
            NotifyKind::MergeFailed,
        ] {
            let line = message(kind, &state, None);
            assert!(line.starts_with("Vapor landing: "), "{line}");
            assert!(!line.contains("reboot") && !line.contains('\n'), "{line}");
            assert!(line.contains("#84"), "{line}");
        }
        assert_eq!(
            message(NotifyKind::Merged, &state, None),
            "Vapor landing: pull request #84 merged."
        );
    }

    #[test]
    fn a_log_file_replaces_what_was_at_its_name_and_only_its_owner_reads_it() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("landings/l-1");
        let path = write_private(&dir, "a.log", "first\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(&path), mode(&dir)), (0o600, 0o700));
            // A link left at the name is removed, and its target is not written.
            let target = home.path().join("target");
            std::fs::write(&target, "kept").unwrap();
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            write_private(&dir, "a.log", "second\n").unwrap();
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
            assert!(!std::fs::symlink_metadata(&path).unwrap().is_symlink());
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "second\n");
    }

    #[test]
    fn ids_and_short_commits_are_safe_to_name_files() {
        let id = new_id().unwrap();
        assert!(valid_id(&id) && id.len() == 18, "{id}");
        assert!(!valid_id("") && !valid_id("../x") && !valid_id("a/b") && !valid_id("a b"));
        assert_eq!(short(HEAD), "358e171");
        assert_eq!(short("../../etc"), "unknown");
        assert_eq!(pr_url("o/n", 7), "https://github.com/o/n/pull/7");
    }
}
