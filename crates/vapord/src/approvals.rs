// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The approval requests each session's wrapper reported, kept for timelines, and their
//! copy in the session's trail.
//!
//! The daemon keeps the newest copy of each request in memory, a bounded number per
//! session and a bounded number of sessions, and serves them at
//! `GET /v1/tasks/{id}/approvals`, to local callers only: the cloud relay does not serve the
//! route. Each change is also handed to the bundled `trail` binary's `record-approvals`,
//! one at a time in the order the changes came, which keeps one row per request and state. The bundled Trail has
//! that command; Trail 0.2.1 and earlier do not. The daemon asks the binary once whether it
//! has it, says so once if it does not, and then keeps the history in memory only. A
//! failure there never holds up a session.

use std::collections::{BTreeMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::post,
};
use futures_util::future::BoxFuture;
use tokio::process::Command;
use tokio::sync::mpsc;
use vapor_core::approval::{
    ApprovalContext, FloorFacts, MAX_REQUEST_CHARS, OversightLevel, Verdict,
    fast_allow_for_oversight, hard_floor_with, has_hidden_text, judge_prompt_with_branch,
    oversight_for_model, redact_secrets,
};
use vapor_events::Trust;
use vapor_proto::{
    AccountId, ApprovalActionKind, ApprovalRecord, ApprovalState, ApproveHookRequest,
    ApproveHookResponse, ModelTier, PoolEvent, SessionId, WithdrawalEvent,
};
use vapor_providers::approval_hook::{HOOK_CLIENT_TIMEOUT, HOOK_REVIEW_TIMEOUT};
use vapor_providers::judge::{ApprovalMode, ApprovalSettings};

use crate::home::needs::Place;

/// Requests kept per session.
const PER_SESSION: usize = 200;
/// Sessions kept; the one changed longest ago is dropped first.
const SESSIONS: usize = 256;

/// Stores one change of a request in the session's trail.
type TrailWriter = Arc<dyn Fn(ApprovalRecord) -> BoxFuture<'static, ()> + Send + Sync>;

pub(crate) struct ApprovalHistory {
    inner: Mutex<History>,
    /// When this daemon started.
    since: u64,
    trail: TrailWriter,
    /// Changes waiting for the trail, stored one at a time in the order they came.
    queue: Mutex<Option<mpsc::UnboundedSender<ApprovalRecord>>>,
}

impl Default for ApprovalHistory {
    fn default() -> Self {
        Self::with_trail(|record| Box::pin(append_to_trail(record)))
    }
}

#[derive(Clone)]
pub(crate) struct ObservedApproval {
    pub(crate) receipt: ApprovalRecord,
    pub(crate) trust: Trust,
}

#[derive(Default)]
struct History {
    sessions: BTreeMap<String, VecDeque<ObservedApproval>>,
    /// Session ids, the one changed longest ago first.
    order: VecDeque<String>,
    // A sweep can beat the first report. Keep recent exits separately so
    // sessions without approvals cannot evict any approval history.
    ended: VecDeque<(String, Trust)>,
}

impl ApprovalHistory {
    fn with_trail(
        write: impl Fn(ApprovalRecord) -> BoxFuture<'static, ()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Mutex::default(),
            since: crate::state::DaemonState::now_secs(),
            trail: Arc::new(write),
            queue: Mutex::default(),
        }
    }

    /// Hands `record` to Trail after every change handed over before it, from any session,
    /// so the trail lists a request's changes in the order they happened. Each write gives
    /// up after its own timeout, so a stuck `trail` delays later changes but never stops
    /// them. Must be called inside a Tokio runtime.
    pub(crate) fn send_to_trail(&self, record: ApprovalRecord) {
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        let record = match queue.as_ref() {
            Some(tx) => match tx.send(record) {
                Ok(()) => return,
                // The worker ended with the runtime that started it: start another.
                Err(mpsc::error::SendError(record)) => record,
            },
            None => record,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let write = Arc::clone(&self.trail);
        crate::spawn_background(async move {
            while let Some(record) = rx.recv().await {
                write(record).await;
            }
        });
        let _ = tx.send(record);
        *queue = Some(tx);
    }

    /// Records a new request or a change of state. A wrapper's first confirmed answer
    /// wins, even if session closure reached the daemon before that answer.
    pub(crate) fn record_from(&self, record: &ApprovalRecord, trust: Trust) -> bool {
        let Ok(mut history) = self.inner.lock() else {
            return false;
        };
        let session = record.session_id.0.clone();
        if !record.state.is_final()
            && history.ended.iter().any(|(id, exit)| {
                *id == session && (*exit == Trust::Internal || trust != Trust::Internal)
            })
        {
            return false;
        }
        let list = history.sessions.entry(session.clone()).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|r| r.receipt.approval_id == record.approval_id)
        {
            use ApprovalState::{Answered, Approved, Escalated, Reviewing, Withdrawn};
            if existing.trust == Trust::Internal && trust != Trust::Internal {
                return false;
            }
            // A legacy pane observation cannot settle a newer wrapper's authenticated report.
            let authenticated_replacement =
                existing.trust != Trust::Internal && trust == Trust::Internal;
            let advances = matches!(
                (existing.receipt.state, record.state),
                (Reviewing, Escalated | Withdrawn | Answered | Approved)
                    | (Escalated, Withdrawn | Answered | Approved)
                    | (Withdrawn, Answered | Approved)
            );
            // A final screen can reach the host after it closed the session.
            // Prefer that observation to an inference, regardless of clock order.
            let explains_exit = trust == Trust::Internal
                && existing.receipt.state == Withdrawn
                && existing.receipt.withdrawn_on == Some(WithdrawalEvent::SessionEnded)
                && record.state == Withdrawn
                && !matches!(
                    record.withdrawn_on,
                    None | Some(WithdrawalEvent::SessionEnded | WithdrawalEvent::Unmeasured)
                );
            if !authenticated_replacement && !advances && !explains_exit {
                return false;
            }
            *existing = ObservedApproval {
                receipt: record.clone(),
                trust,
            };
        } else {
            list.push_back(ObservedApproval {
                receipt: record.clone(),
                trust,
            });
            if list.len() > PER_SESSION {
                list.pop_front();
            }
        }
        history.order.retain(|id| *id != session);
        history.order.push_back(session.clone());
        while history.order.len() > SESSIONS {
            if let Some(oldest) = history.order.pop_front() {
                history.sessions.remove(&oldest);
            }
        }
        true
    }

    #[cfg(test)]
    fn record(&self, record: &ApprovalRecord) -> bool {
        self.record_from(record, Trust::Internal)
    }

    pub(crate) fn started(&self, session: &str, trust: Trust) {
        if let Ok(mut history) = self.inner.lock() {
            history.ended.retain(|(id, exit)| {
                id != session || (*exit == Trust::Internal && trust != Trust::Internal)
            });
        }
    }

    /// Marks the open requests of the session a wrapper ran as `session_id`, those under
    /// review and those left to a person, as withdrawn at `now_secs`, for a session that
    /// ended or whose process is gone: no one can answer them in that client. Returns the
    /// records it changed. Final records are left as they are; the first answer reported by its
    /// wrapper supersedes the withdrawal.
    pub(crate) fn settle_open(
        &self,
        session_id: &str,
        now_secs: u64,
        trust: Trust,
    ) -> Vec<ObservedApproval> {
        let Ok(mut history) = self.inner.lock() else {
            return Vec::new();
        };
        // Only an authenticated start can undo an authenticated exit. A
        // legacy repeat must not reduce the trust of a recorded exit.
        if session_id.len() <= crate::reports_v2::MAX_SESSION_ID {
            if let Some((_, exit)) = history.ended.iter_mut().find(|(id, _)| id == session_id) {
                if trust == Trust::Internal {
                    *exit = trust;
                }
            } else {
                history.ended.push_back((session_id.to_owned(), trust));
                if history.ended.len() > SESSIONS {
                    history.ended.pop_front();
                }
            }
        }
        let Some(list) = history.sessions.get_mut(session_id) else {
            return Vec::new();
        };
        list.iter_mut()
            .filter(|row| !row.receipt.state.is_final())
            .map(|row| {
                let r = &mut row.receipt;
                // An open review can carry a judge's recommendation. It
                // cannot explain why the session closed without an answer.
                if r.state == ApprovalState::Reviewing || r.rationale.is_none() {
                    r.rationale = Some("The session ended before an answer was confirmed.".into());
                }
                r.state = ApprovalState::Withdrawn;
                r.withdrawn_on = Some(WithdrawalEvent::SessionEnded);
                r.decided_at_secs = Some(now_secs);
                row.clone()
            })
            .collect()
    }

    /// Whether the person has answered `request` since a hook asked for a review at `asked_at`.
    pub(crate) fn answered(
        &self,
        session_id: &str,
        request: &str,
        asked_at: u64,
        home: &std::path::Path,
    ) -> bool {
        // The hook may have waited for this daemon to start. The wrapper repeats an answer
        // that came meanwhile.
        let wait = HOOK_CLIENT_TIMEOUT.as_secs();
        let from = if asked_at < self.since + wait {
            asked_at.saturating_sub(wait)
        } else {
            asked_at
        };
        self.inner.lock().is_ok_and(|history| {
            let mut rows = history.sessions.get(session_id).into_iter().flatten();
            rows.any(|ObservedApproval { receipt, .. }| {
                let folder = &receipt.cwd;
                receipt.state == ApprovalState::Answered
                    && receipt.decided_at_secs >= Some(from)
                    && Place { folder, home }.shows(&receipt.summary, request)
            })
        })
    }

    /// The requests of the session a wrapper ran as `session_id`, oldest first.
    pub(crate) fn for_session(&self, session_id: &str) -> Vec<ApprovalRecord> {
        self.inner
            .lock()
            .ok()
            .and_then(|history| history.sessions.get(session_id).cloned())
            .map(|list| list.into_iter().map(|observed| observed.receipt).collect())
            .unwrap_or_default()
    }
}

/// What a probe of the `trail` binary found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    Has,
    Lacks,
    /// The probe timed out or could not start: asked again after [`PROBE_RETRY`].
    Unknown,
}

/// How long after a probe that found nothing Vapor asks again.
const PROBE_RETRY: Duration = Duration::from_secs(60);

/// The answer a probe made at `at` still gives at `now`, if it still stands.
fn settled(probe: Option<(Probe, Instant)>, now: Instant) -> Option<bool> {
    match probe? {
        (Probe::Has, _) => Some(true),
        (Probe::Lacks, _) => Some(false),
        (Probe::Unknown, at) => (now.saturating_duration_since(at) < PROBE_RETRY).then_some(false),
    }
}

/// Whether the `trail` binary at `path` has `record-approvals`. A clear answer is kept for
/// the daemon's life; a probe that timed out is tried again later.
async fn records_approvals(path: &std::path::Path) -> bool {
    static ANSWER: Mutex<Option<(Probe, Instant)>> = Mutex::new(None);
    let last = ANSWER.lock().ok().and_then(|answer| *answer);
    if let Some(answer) = settled(last, Instant::now()) {
        return answer;
    }
    let probe = has_record_approvals(path).await;
    if probe == Probe::Lacks {
        eprintln!(
            "vapord: the bundled Trail has no record-approvals; approvals are kept in memory only"
        );
    }
    if let Ok(mut answer) = ANSWER.lock() {
        *answer = Some((probe, Instant::now()));
    }
    probe == Probe::Has
}

/// What `trail record-approvals --help` says at `path`.
async fn has_record_approvals(path: &std::path::Path) -> Probe {
    let probe = Command::new(path)
        .args(["record-approvals", "--help"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    match tokio::time::timeout(Duration::from_secs(5), probe).await {
        Ok(Ok(status)) if status.success() => Probe::Has,
        Ok(Ok(_)) => Probe::Lacks,
        Ok(Err(_)) | Err(_) => Probe::Unknown,
    }
}

/// Hands `record` to Trail. Best effort: a missing binary or command, a refusal or a
/// timeout is logged and otherwise ignored.
pub(crate) async fn append_to_trail(record: ApprovalRecord) {
    let Some(path) = crate::trail::executable() else {
        return;
    };
    if !records_approvals(&path).await {
        return;
    }
    let write = async {
        use tokio::io::AsyncWriteExt;
        let mut child = Command::new(path)
            .args(["record-approvals", "--include-text"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let data = serde_json::to_vec(&[record])?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("missing Trail stdin"))?;
        input.write_all(&data).await?;
        drop(input);
        child.wait().await
    };
    match tokio::time::timeout(Duration::from_secs(5), write).await {
        Ok(Ok(status)) if status.success() => {}
        _ => eprintln!("vapord: Trail could not record an approval"),
    }
}

static HOOK_APPROVAL_SEQ: AtomicU64 = AtomicU64::new(1);

/// Guarded local-only route for native harness approval hooks.
pub(crate) fn hook_routes() -> Router<crate::state::DaemonState> {
    // Both local listeners can start. Sweep abandoned standbys once, even
    // when no client ever asks for a review.
    #[cfg(unix)]
    if !vapor_os::secrets::TEST_BUILD && tokio::runtime::Handle::try_current().is_ok() {
        static SWEEP: std::sync::Once = std::sync::Once::new();
        SWEEP.call_once(|| {
            drop(crate::blocking::run(
                vapor_providers::judge::sweep_standby_folders,
            ));
        });
    }
    Router::new().route("/v1/sessions/{id}/approve-hook", post(evaluate_hook))
}

fn parse_action_kind(raw: &str) -> ApprovalActionKind {
    match raw.trim().to_ascii_lowercase().as_str() {
        "command" | "bash" | "run_command" => ApprovalActionKind::Command,
        "edit" | "write" => ApprovalActionKind::Edit,
        "fetch" | "web_fetch" => ApprovalActionKind::Fetch,
        _ => ApprovalActionKind::Tool,
    }
}

pub(crate) fn normalize_lexical(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.is_absolute() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn shell_quote_cwd(path: &str) -> String {
    if !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return path.to_owned();
    }
    let mut out = String::with_capacity(path.len() + 2);
    out.push('\'');
    for ch in path.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn resolve_hook_cwd(task_cwd: &str, req_cwd: Option<&str>, home: Option<&str>) -> (String, bool) {
    let base = normalize_lexical(std::path::Path::new(task_cwd));
    let Some(raw) = req_cwd.map(str::trim).filter(|s| !s.is_empty()) else {
        return (task_cwd.to_owned(), true);
    };
    if raw.contains(['$', '`']) {
        return (raw.to_owned(), false);
    }
    let expanded = if raw == "~" {
        let Some(home) = home.filter(|h| !h.is_empty()) else {
            return (raw.to_owned(), false);
        };
        std::path::PathBuf::from(home)
    } else if let Some(rest) = raw.strip_prefix("~/") {
        let Some(home) = home.filter(|h| !h.is_empty()) else {
            return (raw.to_owned(), false);
        };
        std::path::Path::new(home).join(rest)
    } else if raw.starts_with('~') {
        return (raw.to_owned(), false);
    } else {
        std::path::PathBuf::from(raw)
    };
    let joined = if expanded.is_absolute() {
        normalize_lexical(&expanded)
    } else {
        normalize_lexical(&base.join(&expanded))
    };
    let mut within = joined.starts_with(&base);
    if within
        && let Ok(canon_base) = std::fs::canonicalize(&base)
        && let Some(canon_target) = joined
            .ancestors()
            .find_map(|ancestor| std::fs::canonicalize(ancestor).ok())
    {
        within = canon_target.starts_with(&canon_base);
    }
    (joined.to_string_lossy().into_owned(), within)
}

fn format_effective_request(
    kind: ApprovalActionKind,
    summary: &str,
    effective_cwd: &str,
    within_task_workspace: bool,
) -> String {
    if within_task_workspace {
        return summary.to_owned();
    }
    match kind {
        ApprovalActionKind::Command => {
            format!("cd -- {} && {summary}", shell_quote_cwd(effective_cwd))
        }
        ApprovalActionKind::Edit
            if !std::path::Path::new(summary).is_absolute() && !summary.starts_with('~') =>
        {
            normalize_lexical(&std::path::Path::new(effective_cwd).join(summary))
                .to_string_lossy()
                .into_owned()
        }
        ApprovalActionKind::Edit => summary.to_owned(),
        ApprovalActionKind::Fetch | ApprovalActionKind::Tool => {
            format!("[cwd: {effective_cwd}] {summary}")
        }
    }
}

pub(crate) fn checked_out_branch(folder: &std::path::Path) -> Option<String> {
    let dot_git = folder
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|p| p.symlink_metadata().is_ok())?;
    if !dot_git.exists() {
        return None;
    }
    let git_dir = if dot_git.is_file() {
        let pointer = std::fs::read_to_string(&dot_git).ok()?;
        let target = std::path::PathBuf::from(pointer.strip_prefix("gitdir:")?.trim());
        if target.is_absolute() {
            target
        } else {
            dot_git.parent()?.join(target)
        }
    } else {
        dot_git
    };
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let branch = head.trim().strip_prefix("ref: refs/heads/")?;
    (!branch.is_empty()).then(|| branch.to_owned())
}

// A hook may run in another checkout, even inside the session workspace.
fn hook_branches(task_cwd: &str, effective_cwd: &str) -> (Option<String>, Option<String>) {
    let effective = checked_out_branch(std::path::Path::new(effective_cwd));
    let task = if task_cwd == effective_cwd {
        effective.clone()
    } else {
        checked_out_branch(std::path::Path::new(task_cwd))
    };
    (task, effective)
}

fn ask_response(
    rationale: impl Into<String>,
    judge: Option<vapor_proto::ApprovalJudge>,
) -> HookDecision {
    HookDecision::Ask(ask(rationale, judge))
}

fn unreviewed(why: &str) -> HookDecision {
    HookDecision::Unreviewed(ask(why, None))
}

fn ask(
    rationale: impl Into<String>,
    judge: Option<vapor_proto::ApprovalJudge>,
) -> ApproveHookResponse {
    ApproveHookResponse {
        decision: "ask".into(),
        rationale: rationale.into(),
        judge,
    }
}

// A verdict belongs to the session, launch and policy that requested it. Check
// the revision even when the person has already switched approval back on.
fn hook_is_current(
    state: &crate::state::DaemonState,
    task: &vapor_proto::TaskRecord,
    subject: &vapor_proto::session_approval::Subject,
    policy: &crate::session_approval::HookPolicy,
    settings: &ApprovalSettings,
) -> bool {
    let (current, problems) = ApprovalSettings::load_from(Some(&state.effective_home_dir()));
    let db = state.vapor_store();
    problems.is_empty()
        && current == *settings
        && state.with_approval_task(&subject.task_id, |live| {
            live.created_at_secs == subject.created_at_secs
                && live
                    .session_id
                    .as_ref()
                    .is_some_and(|s| s.0 == subject.session_id)
                && !matches!(
                    live.state,
                    vapor_proto::TaskState::Exited | vapor_proto::TaskState::Failed
                )
                && live.host_id == task.host_id
                && live.pid == task.pid
                && live.provider == task.provider
                && live.account_id == task.account_id
                && live.cwd == task.cwd
                && live.model == task.model
                && live.tier == task.tier
                && live.facets.get("vapor.native_auto_review")
                    != Some(&serde_json::Value::Bool(false))
                && db.is_ok_and(|db| {
                    state
                        .approval_controls()
                        .hook_policy(&db, subject, live.pid)
                        .is_ok_and(|current| &current == policy)
                })
        }) == Some(true)
}

/// What the agent hears after the reason for a no.
const TELL_THE_PERSON: &str = "Vapor leaves this to the person. Ask them to run it.";

enum HookDecision {
    /// The review leaves the request to the person, and its words say why.
    Ask(ApproveHookResponse),
    /// No review ran, so the person hears no reason.
    Unreviewed(ApproveHookResponse),
    /// The client would run the request without asking anybody, and the agent hears why not.
    Deny(ApproveHookResponse),
    Approve(Box<ApprovalRecord>),
}

// The request owns the only strong reference. Dropping the HTTP future
// cancels the review even if the blocking task has already started.
struct HookReview {
    caller: std::sync::Weak<()>,
    deadline: tokio::time::Instant,
    /// Claude Code lets a hook run on after the person's yes.
    answered: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl HookReview {
    fn active(&self) -> bool {
        self.caller.strong_count() != 0
            && tokio::time::Instant::now() < self.deadline
            && !(self.answered)()
    }

    async fn run<F: Future<Output = HookDecision>>(
        answered: Arc<dyn Fn() -> bool + Send + Sync>,
        work: impl FnOnce(Self) -> F,
    ) -> HookDecision {
        let caller = Arc::new(());
        let deadline = tokio::time::Instant::now() + HOOK_REVIEW_TIMEOUT;
        let review = Self {
            caller: Arc::downgrade(&caller),
            deadline,
            answered: Arc::clone(&answered),
        };
        // A ready future can win the timeout poll at the deadline. Check
        // the clock again before the handler publishes an approval.
        match tokio::time::timeout_at(deadline, work(review)).await {
            _ if answered() => unreviewed("The person has answered this request."),
            Ok(reply) if tokio::time::Instant::now() < deadline => reply,
            _ => ask_response(
                "The review timed out. Choose an answer in the terminal.",
                None,
            ),
        }
    }
}

/// Local-only guarded HTTP handler for native harness approval hooks
/// (`POST /v1/sessions/{id}/approve-hook`).
///
/// Evaluates the exact, untruncated tool call from Antigravity (`PreToolUse`) or Claude Code
/// (`PermissionRequest`) against:
/// 1. Caller authorization (`Writer::Person` or matching `Writer::Session`/`Writer::Wrapper`);
/// 2. Live session policy (per-session Vapor Approve toggle, launch `PermissionMode`,
///    private-mailbox confinement, and `~/.config/vapor/approvals.json`);
/// 3. Input size and hidden-character guards (`MAX_REQUEST_CHARS`, `has_hidden_text`);
/// 4. Deterministic safety floor (`hard_floor_with`) and workspace-bounded fast-allow
///    (`fast_allow_for_oversight`);
/// 5. The daemon's persistent warm mid-tier judge (`opus` / `gemini-4-neon-low` / `gpt-6.2-sol`).
///
/// Always answers `"ask"` if the session is unknown, store/policy reads fail,
/// Vapor Approve is off or in review mode, the safety floor blocks, the person has answered,
/// or no judge can decide. A client that never asks runs the request also after that, so the
/// safety floor answers `"deny"` there.
/// Only final `"allow"` decisions emit `ApprovalState::Approved`; `"ask"` defers to the
/// client's interactive prompt where the wrapper's PTY observer owns the `Escalated` ->
/// `Answered`/`Withdrawn` lifecycle.
pub(crate) async fn evaluate_hook(
    State(state): State<crate::state::DaemonState>,
    Extension(writer): Extension<crate::tokens::Writer>,
    Path(session_id): Path<String>,
    Json(req): Json<ApproveHookRequest>,
) -> Result<Json<ApproveHookResponse>, (StatusCode, String)> {
    let Some((task_id, wrapper_session)) = state.resolve_live_session(&session_id) else {
        return Ok(Json(ask(
            "Session is not active on this daemon; deferring to interactive prompt.",
            None,
        )));
    };
    match &writer {
        crate::tokens::Writer::Person => {}
        crate::tokens::Writer::Session { session } | crate::tokens::Writer::Wrapper { session }
            if session == &wrapper_session => {}
        _ => {
            return Err((
                StatusCode::FORBIDDEN,
                "token is not authorized for this session".to_owned(),
            ));
        }
    }
    let summary = req.summary.trim().to_owned();
    let answered = {
        let (state, session) = (state.clone(), wrapper_session.clone());
        // The wrapper reports what its client shows, without secrets.
        let (shown, now) = (
            redact_secrets(&summary),
            crate::state::DaemonState::now_secs(),
        );
        // Only Claude Code shows its menu during the review.
        let early = req.provider == vapor_proto::ProviderKind::Claude;
        Arc::new(move || early && state.person_answered(&session, &shown, now))
    };
    let decision = HookReview::run(answered, |review| {
        review_hook(&state, &task_id, wrapper_session, &summary, req, review)
    })
    .await;
    // The client asks the person now. Their screen says why.
    let why = match &decision {
        HookDecision::Ask(reply) => Some(reply.rationale.as_str()),
        HookDecision::Unreviewed(_) | HookDecision::Deny(_) | HookDecision::Approve(_) => None,
    };
    let held = &state.notifications().menus.held;
    if held.leave(&task_id, &summary, why) {
        crate::home::touch(&state);
    }
    Ok(Json(match decision {
        HookDecision::Ask(reply) | HookDecision::Unreviewed(reply) | HookDecision::Deny(reply) => {
            reply
        }
        HookDecision::Approve(record) => {
            let reply = ApproveHookResponse {
                decision: "allow".into(),
                rationale: record.rationale.clone().unwrap_or_default(),
                judge: record.judge.clone(),
            };
            state.emit_event(PoolEvent::ApprovalUpdated(*record));
            reply
        }
    }))
}

async fn review_hook(
    state: &crate::state::DaemonState,
    task_id: &str,
    wrapper_session: String,
    summary: &str,
    req: ApproveHookRequest,
    review: HookReview,
) -> HookDecision {
    if summary.is_empty() {
        return unreviewed("Empty tool request; deferring to interactive prompt.");
    }
    let Some(task) = state.get_task(task_id) else {
        return unreviewed("Task record is unavailable; deferring to interactive prompt.");
    };
    let task_cwd = task.cwd.trim();
    if task_cwd.is_empty() {
        return unreviewed(
            "Session working directory is unknown; deferring to interactive prompt.",
        );
    }
    if task.facets.get("vapor.native_auto_review") == Some(&serde_json::Value::Bool(false)) {
        return unreviewed("Automatic permission review is turned off for this task.");
    }
    let subject = vapor_proto::session_approval::Subject {
        host_id: state.host_id().0.clone(),
        task_id: task.id.clone(),
        created_at_secs: task.created_at_secs,
        session_id: wrapper_session.clone(),
    };
    let home_dir = state.effective_home_dir();
    let (settings, problems) = ApprovalSettings::load_from(Some(&home_dir));
    if !problems.is_empty() || settings.mode != ApprovalMode::Auto {
        return unreviewed("Auto-approval is not active in local approval settings.");
    }

    // Fail closed on store errors, disabled per-session approval, or private-mailbox runs.
    let Ok(db) = state.vapor_store() else {
        return unreviewed(
            "Approval policy store is unavailable; deferring to interactive prompt.",
        );
    };
    let policy = match state
        .approval_controls()
        .begin_hook(&db, &subject, task.pid, req.provider)
        .await
    {
        Ok(policy) => policy,
        Err(StatusCode::FORBIDDEN) => {
            return unreviewed("Vapor Approve is turned off for this session.");
        }
        Err(StatusCode::CONFLICT) => {
            return unreviewed("Session launch policy does not permit automatic approvals.");
        }
        Err(_) => {
            return unreviewed(
                "Could not verify session approval policy; deferring to interactive prompt.",
            );
        }
    };
    if summary.chars().count() > MAX_REQUEST_CHARS {
        return ask_response("The request is longer than a judge reads.", None);
    }
    if has_hidden_text(summary)
        || req.reason.as_deref().is_some_and(has_hidden_text)
        || req
            .cwd
            .as_deref()
            .is_some_and(|c| has_hidden_text(c) || c.chars().any(char::is_control))
    {
        return ask_response(
            "The request contains hidden or bidirectional control characters.",
            None,
        );
    }
    let revision = policy.revision;

    let session_account = task.account_id.clone().unwrap_or_else(|| {
        AccountId(format!(
            "{}:local",
            vapor_providers::import::provider_id_prefix(req.provider)
        ))
    });
    let home_str = home_dir.to_str();
    let (effective_cwd, within_task_workspace) =
        resolve_hook_cwd(task_cwd, req.cwd.as_deref(), home_str);
    let oversight = match (task.model.as_deref(), task.tier) {
        (Some(model), _) => oversight_for_model(Some(model)),
        (None, Some(ModelTier::Hydrogen)) => OversightLevel::Elevated,
        (None, _) => OversightLevel::Fast,
    };

    let kind = parse_action_kind(&req.kind);
    let effective_request =
        format_effective_request(kind, summary, &effective_cwd, within_task_workspace);
    if effective_request.chars().count() > MAX_REQUEST_CHARS {
        return ask_response("The request is longer than a judge reads.", None);
    }
    let requested_at = crate::state::DaemonState::now_secs();
    let seq = requested_at
        .saturating_mul(1_000_000)
        .saturating_add(HOOK_APPROVAL_SEQ.fetch_add(1, Ordering::Relaxed) % 1_000_000);
    let approval_id = format!("{wrapper_session}/{seq}");
    let (task_branch, effective_branch) = hook_branches(task_cwd, &effective_cwd);
    let disk = vapor_providers::links::Disk::default();
    let effective_facts = FloorFacts {
        cwd: &effective_cwd,
        home: home_str,
        branch: effective_branch.as_deref(),
        links: Some(&disk),
    };
    let task_facts = FloorFacts {
        cwd: task_cwd,
        branch: task_branch.as_deref(),
        ..effective_facts
    };

    // 1. Hard safety floor against both the authorized session workspace (`task_cwd`,
    //    with external `Cwd` folded into `effective_request`) and `effective_cwd` itself.
    let floor = hard_floor_with(kind, &effective_request, &task_facts).or_else(|| {
        (effective_cwd != task_cwd)
            .then(|| hard_floor_with(kind, summary, &effective_facts))
            .flatten()
    });
    match floor {
        Some(reason) if req.never_asks => {
            let mut no = ask(format!("{reason} {TELL_THE_PERSON}"), None);
            no.decision = "deny".into();
            return HookDecision::Deny(no);
        }
        Some(reason) => return ask_response(reason, None),
        None => {}
    }

    let approve = |judge: Option<vapor_proto::ApprovalJudge>, rationale: String| {
        if !hook_is_current(state, &task, &subject, &policy, &settings) {
            return ask_response(
                "The session or its approval settings changed. Decide in the terminal.",
                judge,
            );
        }
        HookDecision::Approve(Box::new(ApprovalRecord {
            approval_id: approval_id.clone(),
            session_id: SessionId(wrapper_session.clone()),
            provider: req.provider,
            account_id: session_account.clone(),
            kind,
            summary: redact_secrets(&effective_request),
            client_reason: req.reason.as_deref().map(redact_secrets),
            cwd: task_cwd.to_owned(),
            state: ApprovalState::Approved,
            judge,
            rationale: Some(rationale),
            withdrawn_on: None,
            requested_at_secs: requested_at,
            decided_at_secs: Some(crate::state::DaemonState::now_secs()),
        }))
    };

    // 2. Deterministic fast-allow only within the authorized session workspace.
    if settings.fast_allow
        && within_task_workspace
        && let Some(reason) = fast_allow_for_oversight(kind, summary, &effective_facts, oversight)
    {
        return approve(None, reason.into());
    }

    // 3. Mid-tier remote judge (`opus` / `gemini-4-neon-low` / `gpt-6.2-sol`) via warm standby.
    //    Always present the true authorized workspace (`task_cwd`) alongside `effective_request`
    //    so an external `Cwd` cannot mislead the judge into treating it as the session workspace.
    let task_desc = match (
        Some(task.title.trim()).filter(|s| !s.is_empty()),
        req.user_input
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (Some(title), Some(input)) if title != input => Some(format!("{title}: {input}")),
        (Some(title), _) => Some(title.to_owned()),
        (None, Some(input)) => Some(input.to_owned()),
        (None, None) => None,
    };
    let prompt = match judge_prompt_with_branch(
        &ApprovalContext {
            client: req.provider.as_str(),
            kind,
            request: &effective_request,
            client_reason: req.reason.as_deref(),
            cwd: task_cwd,
            task: task_desc.as_deref(),
            screen_tail: "",
        },
        effective_facts.branch,
    ) {
        Ok(prompt) => prompt,
        Err(reason) => return ask_response(reason, None),
    };
    let accounts = state.accounts().await;
    let config = settings.judges.effective_for(oversight);
    let ticket = {
        let mut standby = state
            .hook_judge_standby()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let runtime = tokio::runtime::Handle::current();
        standby.set_expiry_timer(move |at, expire| {
            runtime.spawn(async move {
                tokio::time::sleep_until(at.into()).await;
                let _ = crate::blocking::run(expire).await;
            });
        });
        let accounts_for_prewarm = accounts.clone();
        standby.ensure_activated(
            config.clone(),
            session_account.clone(),
            || true,
            move || Some(accounts_for_prewarm),
        );
        standby.ticket().with_deadline(review.deadline.into_std())
    };
    let session_for_judge = session_account.clone();
    let reviewed = subject.clone();
    let review_outcome = crate::blocking::run(move || {
        ticket.review_while(
            &config,
            &accounts,
            Some(&session_for_judge),
            &prompt,
            || review.active() && db.session_approval(&reviewed).ok() == Some((revision, true)),
        )
    })
    .await;

    match review_outcome {
        Ok(Ok((Verdict::Approve { rationale }, judge))) => approve(Some(judge), rationale),
        Ok(Ok((Verdict::Escalate { rationale }, judge))) => ask_response(rationale, Some(judge)),
        Ok(Err(err)) => ask_response(
            format!("No judge could decide: {}", err.into_message()),
            None,
        ),
        Err(_) => ask_response("Approval judge task failed.", None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_proto::{AccountId, ApprovalActionKind, ApprovalState, ProviderKind, SessionId};

    fn record(session: &str, n: u64, state: ApprovalState) -> ApprovalRecord {
        ApprovalRecord {
            approval_id: format!("{session}/{n}"),
            session_id: SessionId(session.into()),
            provider: ProviderKind::Claude,
            account_id: AccountId("claude:a".into()),
            kind: ApprovalActionKind::Command,
            summary: "cargo test".into(),
            client_reason: None,
            cwd: "/w".into(),
            state,
            judge: None,
            rationale: None,
            withdrawn_on: None,
            requested_at_secs: n,
            decided_at_secs: None,
        }
    }

    #[test]
    fn an_implicit_push_uses_the_checkout_where_the_hook_runs() {
        let workspace = tempfile::tempdir().unwrap();
        let nested = workspace.path().join("nested");
        for (dir, branch) in [(workspace.path(), "main"), (nested.as_path(), "topic")] {
            std::fs::create_dir_all(dir.join(".git")).unwrap();
            std::fs::write(dir.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
        }
        let context = ApprovalContext {
            client: "antigravity",
            kind: ApprovalActionKind::Command,
            request: "git push",
            client_reason: None,
            cwd: workspace.path().to_str().unwrap(),
            task: None,
            screen_tail: "",
        };
        let (task, effective) = hook_branches(context.cwd, nested.to_str().unwrap());
        assert_eq!(task.as_deref(), Some("main"));
        let prompt = judge_prompt_with_branch(&context, effective.as_deref()).unwrap();
        let data: serde_json::Value =
            serde_json::from_str(prompt.split_once("DATA:\n").unwrap().1).unwrap();
        assert_eq!(data["checked_out_branch"], "topic");
        assert_eq!(data["cwd"], context.cwd);
    }

    #[test]
    fn the_newest_copy_of_each_request_is_kept_in_order() {
        let history = ApprovalHistory::default();
        history.record(&record("s", 1, ApprovalState::Reviewing));
        history.record(&record("s", 2, ApprovalState::Reviewing));
        history.record(&record("s", 1, ApprovalState::Approved));
        let list = history.for_session("s");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].state, ApprovalState::Approved);
        assert_eq!(list[1].approval_id, "s/2");
        assert!(history.for_session("other").is_empty());
    }

    #[test]
    fn a_legacy_start_or_exit_cannot_override_the_wrappers_lifetime() {
        let history = ApprovalHistory::default();
        let review = record("s", 1, ApprovalState::Reviewing);
        history.settle_open("s", 10, Trust::Internal);
        history.settle_open("s", 10, Trust::Legacy);
        history.started("s", Trust::Legacy);
        assert!(!history.record(&review));
        assert!(!history.record_from(&review, Trust::Legacy));
        assert!(history.record(&record("other", 1, ApprovalState::Reviewing)));
        history.started("s", Trust::Internal);
        history.settle_open("s", 11, Trust::Legacy);
        assert!(!history.record_from(&review, Trust::Legacy));
        assert!(history.record(&review));

        for n in 0..=SESSIONS {
            history.settle_open(&format!("idle-{n}"), 12, Trust::Internal);
        }
        assert_eq!(history.inner.lock().unwrap().ended.len(), SESSIONS);
        assert_eq!(history.for_session("s"), [review]);
        assert_eq!(history.for_session("other").len(), 1);
    }

    #[test]
    fn a_replay_cannot_reopen_a_withdrawal_or_replace_the_first_answer() {
        use ApprovalState::{Answered, Approved, Escalated, Reviewing, Withdrawn};
        for (first, competing) in [(Answered, Approved), (Approved, Answered)] {
            let history = ApprovalHistory::default();
            assert!(history.record(&record("s", 1, Escalated)));
            assert!(!history.record(&record("s", 1, Reviewing)));
            assert!(history.record(&record("s", 2, Escalated)));
            history.settle_open("s", 50, Trust::Internal);
            assert!(!history.record(&record("s", 1, Escalated)));
            let mut answer = record("s", 1, first);
            answer.decided_at_secs = Some(40);
            assert!(history.record(&answer));
            for state in [first, competing, Withdrawn, Escalated, Reviewing] {
                let mut replay = record("s", 1, state);
                replay.decided_at_secs = Some(60);
                assert!(!history.record(&replay), "{first:?} then {state:?}");
            }
            assert_eq!(history.for_session("s")[0], answer);
            assert_eq!(history.for_session("s")[1].state, Withdrawn);
            assert!(history.record(&record("other", 1, Escalated)));
        }
    }

    #[test]
    fn closing_the_session_explains_the_withdrawal_and_preserves_the_handoff() {
        let history = ApprovalHistory::default();
        let mut open = record("s", 1, ApprovalState::Reviewing);
        open.rationale = Some("Tests.".into());
        history.record(&open);
        let mut handoff = record("s", 2, ApprovalState::Escalated);
        handoff.rationale = Some("Choose a destination.".into());
        history.record(&handoff);
        let closed = history.settle_open("s", 50, Trust::Internal);
        assert_eq!(closed.len(), 2);
        assert_eq!(
            closed[0].receipt.rationale.as_deref(),
            Some("The session ended before an answer was confirmed.")
        );
        assert_eq!(closed[1].receipt.rationale, handoff.rationale);
        for record in &closed {
            assert_eq!(
                serde_json::to_value(&record.receipt).unwrap()["withdrawn_on"],
                "session_ended"
            );
        }
        assert!(history.settle_open("s", 51, Trust::Internal).is_empty());
        let confirmed = record("s", 1, ApprovalState::Approved);
        assert!(history.record(&confirmed));
        assert_eq!(history.for_session("s")[0], confirmed);
    }

    #[test]
    fn a_late_wrapper_can_explain_an_inferred_withdrawal_once() {
        let history = ApprovalHistory::default();
        let mut report = record("s", 1, ApprovalState::Escalated);
        report.rationale = Some("Choose the destination.".into());
        assert!(history.record(&report));
        assert_eq!(history.settle_open("s", 50, Trust::Internal).len(), 1);
        report.state = ApprovalState::Withdrawn;
        report.withdrawn_on = Some(WithdrawalEvent::OtherDialog);
        report.decided_at_secs = Some(48);
        assert!(!history.record_from(&report, Trust::Legacy));
        assert!(history.record(&report));
        assert!(!history.record(&report));
        let mut different = report.clone();
        different.withdrawn_on = Some(WithdrawalEvent::ClientExited);
        assert!(!history.record(&different));
        assert_eq!(history.for_session("s"), [report]);
        let confirmed = record("s", 1, ApprovalState::Answered);
        assert!(history.record(&confirmed));
        assert!(!history.record(&different));
        assert_eq!(history.for_session("s"), [confirmed]);
    }

    #[test]
    fn an_ended_sessions_open_requests_are_withdrawn_and_a_later_report_wins() {
        let history = ApprovalHistory::default();
        history.record(&record("s", 1, ApprovalState::Reviewing));
        history.record(&record("s", 2, ApprovalState::Approved));
        history.record(&record("s", 3, ApprovalState::Escalated));
        history.record(&record("other", 1, ApprovalState::Reviewing));
        let changed = history.settle_open("s", 50, Trust::Internal);
        let changed: Vec<_> = changed.into_iter().map(|row| row.receipt).collect();
        let ids: Vec<_> = changed.iter().map(|r| r.approval_id.as_str()).collect();
        assert_eq!(ids, ["s/1", "s/3"]);
        assert!(changed.iter().all(|r| r.state == ApprovalState::Withdrawn));
        assert!(changed.iter().all(|r| r.decided_at_secs == Some(50)));
        let states: Vec<_> = history.for_session("s").iter().map(|r| r.state).collect();
        assert_eq!(
            states,
            [
                ApprovalState::Withdrawn,
                ApprovalState::Approved,
                ApprovalState::Withdrawn
            ]
        );
        assert_eq!(
            history.for_session("other")[0].state,
            ApprovalState::Reviewing
        );
        // Settling again changes nothing, and an unknown session has nothing to settle.
        assert!(history.settle_open("s", 60, Trust::Internal).is_empty());
        assert!(history.settle_open("gone", 60, Trust::Internal).is_empty());
        // A late report that the request is under review does not reopen it.
        assert!(!history.record(&record("s", 1, ApprovalState::Reviewing)));
        assert_eq!(history.for_session("s")[0].state, ApprovalState::Withdrawn);
        // A live wrapper's later final report of the same request replaces the withdrawn copy.
        assert!(history.record(&record("s", 1, ApprovalState::Approved)));
        assert_eq!(history.for_session("s")[0].state, ApprovalState::Approved);
    }

    #[test]
    fn an_answer_counts_for_the_hook_that_waited_for_it() {
        let history = ApprovalHistory {
            since: 1_000,
            ..ApprovalHistory::default()
        };
        let home = std::path::Path::new("/home");
        let answered = |request: &str, at| history.answered("s", request, at, home);
        let report = |n, state, at| {
            history.record(&ApprovalRecord {
                decided_at_secs: Some(at),
                ..record("s", n, state)
            })
        };
        assert!(report(1, ApprovalState::Withdrawn, 1_005));
        assert!(!answered("cargo test", 1_005), "the menu only went away");

        // The person answered while the hook waited for this daemon.
        assert!(report(2, ApprovalState::Answered, 990));
        assert!(answered("cargo test", 1_010));
        assert!(!answered("cargo test --workspace", 1_010));
        assert!(!history.answered("t", "cargo test", 1_010, home));

        // Later the client asks for the same thing again.
        assert!(!answered("cargo test", 1_060));
        assert!(report(3, ApprovalState::Answered, 2_000));
        assert!(answered("cargo test", 2_000));
        assert!(!answered("cargo test", 2_001));
    }

    // Regression: every approval was handed to a Trail without the command, which refused
    // each one.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "after the timed run: starts mock trail scripts (scripts/long-tests.sh)"]
    async fn a_trail_without_record_approvals_is_detected() {
        let dir = std::env::temp_dir().join(format!("vapord-trail-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old-trail");
        let new = dir.join("new-trail");
        vapor_test_support::write_executable(&old, "#!/bin/sh\nexit 2\n", 0o755);
        vapor_test_support::write_executable(
            &new,
            "#!/bin/sh\n[ \"$1\" = record-approvals ] && exit 0\nexit 2\n",
            0o755,
        );
        assert_eq!(has_record_approvals(&old).await, Probe::Lacks);
        assert_eq!(has_record_approvals(&new).await, Probe::Has);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Regression: a probe that timed out once left approvals out of Trail for the daemon's
    // life.
    #[test]
    fn a_probe_that_timed_out_is_asked_again_later() {
        let then = Instant::now();
        let soon = then + Duration::from_secs(1);
        let later = then + PROBE_RETRY;
        assert_eq!(settled(None, then), None);
        assert_eq!(settled(Some((Probe::Unknown, then)), soon), Some(false));
        assert_eq!(settled(Some((Probe::Unknown, then)), later), None);
        assert_eq!(settled(Some((Probe::Lacks, then)), later), Some(false));
        assert_eq!(settled(Some((Probe::Has, then)), later), Some(true));
    }

    // Regression: each change went to a Trail process of its own, all at once, so a request
    // reported as asked and then escalated in the same instant could reach the trail
    // escalated first, and `trail approvals --all` listed it out of order.
    #[tokio::test(start_paused = true)]
    async fn the_trail_receives_changes_in_the_order_they_were_reported() {
        let stored = Arc::new(Mutex::new(Vec::new()));
        let history = ApprovalHistory::with_trail({
            let stored = Arc::clone(&stored);
            move |record: ApprovalRecord| {
                let stored = Arc::clone(&stored);
                Box::pin(async move {
                    // The first change takes the longest to store.
                    if record.state == ApprovalState::Reviewing {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    stored.lock().unwrap().push(record.state);
                })
            }
        });
        history.send_to_trail(record("s", 1, ApprovalState::Reviewing));
        history.send_to_trail(record("s", 1, ApprovalState::Escalated));
        history.send_to_trail(record("s", 1, ApprovalState::Answered));
        for _ in 0..100 {
            if stored.lock().unwrap().len() == 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            *stored.lock().unwrap(),
            [
                ApprovalState::Reviewing,
                ApprovalState::Escalated,
                ApprovalState::Answered
            ]
        );
    }

    #[test]
    fn a_worker_whose_runtime_ended_is_started_again() {
        let stored = Arc::new(Mutex::new(Vec::new()));
        let history = ApprovalHistory::with_trail({
            let stored = Arc::clone(&stored);
            move |record: ApprovalRecord| {
                let stored = Arc::clone(&stored);
                Box::pin(async move { stored.lock().unwrap().push(record.state) })
            }
        });
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .start_paused(true)
                .build()
                .unwrap()
        };
        let send_and_wait = |state, count| {
            runtime().block_on(async {
                history.send_to_trail(record("s", 1, state));
                for _ in 0..100 {
                    if stored.lock().unwrap().len() == count {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
        };
        // Each call runs on a runtime of its own, dropped when it returns.
        send_and_wait(ApprovalState::Reviewing, 1);
        send_and_wait(ApprovalState::Approved, 2);
        assert_eq!(
            *stored.lock().unwrap(),
            [ApprovalState::Reviewing, ApprovalState::Approved]
        );
    }

    #[test]
    fn history_is_bounded_per_session_and_in_sessions() {
        let history = ApprovalHistory::default();
        for n in 0..(PER_SESSION as u64 + 5) {
            history.record(&record("s", n, ApprovalState::Reviewing));
        }
        let list = history.for_session("s");
        assert_eq!(list.len(), PER_SESSION);
        assert_eq!(list[0].approval_id, "s/5");
        for n in 0..=SESSIONS {
            history.record(&record(&format!("x{n}"), 1, ApprovalState::Reviewing));
        }
        // `s` was changed longest ago and is gone.
        assert!(history.for_session("s").is_empty());
        assert_eq!(history.for_session(&format!("x{SESSIONS}")).len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_hook_returns_the_decision_before_the_client_stops_waiting() {
        let start = tokio::time::Instant::now();
        let reply = tokio::time::timeout(
            vapor_providers::approval_hook::HOOK_CLIENT_TIMEOUT,
            HookReview::run(Arc::new(|| false), |_| std::future::pending()),
        )
        .await
        .expect("client stopped waiting");
        assert!(matches!(reply, HookDecision::Ask(r) if r.decision == "ask"));
        assert_eq!(start.elapsed(), Duration::from_secs(55));
    }

    #[tokio::test(start_paused = true)]
    async fn abandoning_a_hook_stops_its_reviewer() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let call = tokio::spawn(HookReview::run(
            Arc::new(|| false),
            move |review| async move {
                assert!(tx.send(review).is_ok());
                std::future::pending().await
            },
        ));
        let reviewer = rx.await.unwrap();
        assert!(reviewer.active());
        call.abort();
        assert!(call.await.is_err_and(|e| e.is_cancelled()));
        assert!(!reviewer.active());
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_at_the_hook_deadline_cannot_approve() {
        let reply = HookReview::run(Arc::new(|| false), |review| async move {
            tokio::time::advance(Duration::from_secs(55)).await;
            assert!(!review.active());
            HookDecision::Approve(Box::new(record("late", 1, ApprovalState::Approved)))
        })
        .await;
        assert!(matches!(reply, HookDecision::Ask(r) if r.decision == "ask"));
    }

    #[tokio::test(start_paused = true)]
    async fn the_persons_answer_stops_the_reviewer() {
        let answered = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = Arc::clone(&answered);
        let asks = Arc::new(move || seen.load(Ordering::Relaxed));
        let reply = HookReview::run(asks, |review| async move {
            assert!(review.active());
            answered.store(true, Ordering::Relaxed);
            assert!(!review.active());
            HookDecision::Approve(Box::new(record("s", 1, ApprovalState::Approved)))
        });
        assert!(matches!(reply.await, HookDecision::Unreviewed(_)));
    }

    // Claude Code ends a hook after the person's no. After their yes it lets the hook run on.
    #[tokio::test(start_paused = true)]
    async fn a_request_that_the_person_answered_gets_no_approval() {
        let home = tempfile::tempdir().unwrap();
        let state = crate::state::DaemonState::new(Default::default(), None, None)
            .with_home_dir(home.path().to_path_buf());
        let session = state.adopt_session(vapor_proto::AdoptSessionRequest {
            native_session_id: None,
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: SessionId("s".into()),
            account_id: AccountId("claude:a".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            rex_session: None,
            rex_block: None,
        });
        session.await.unwrap();
        let hook = async |kind: &str, summary: &str| {
            let request = ApproveHookRequest {
                provider: ProviderKind::Claude,
                tool_name: kind.into(),
                kind: kind.into(),
                summary: summary.into(),
                cwd: Some("/w".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            };
            let person = Extension(crate::tokens::Writer::Person);
            let reply = evaluate_hook(
                State(state.clone()),
                person,
                Path("s".into()),
                Json(request),
            );
            reply.await.unwrap().0.decision
        };
        for (n, kind, asked, shown) in [
            (1, "command", "cargo test", "cargo test"),
            (2, "edit", "/w/src/main.rs", "Edit file: src/main.rs"),
        ] {
            assert_eq!(hook(kind, asked).await, "allow", "{asked}");
            let answer = ApprovalRecord {
                summary: shown.into(),
                decided_at_secs: Some(crate::state::DaemonState::now_secs()),
                ..record("s", n, ApprovalState::Answered)
            };
            state.emit_event(PoolEvent::ApprovalUpdated(answer));
            assert_eq!(hook(kind, asked).await, "ask", "{asked}");
        }
        assert_eq!(hook("command", "cargo test --workspace").await, "allow");
    }

    #[tokio::test]
    async fn approve_hook_endpoint_enforces_guard_floor_cwd_settings_and_session_toggle() {
        let dir = tempfile::tempdir().unwrap();
        use axum::body::Body;
        use axum::http::Request;
        use http_body_util::BodyExt as _;
        use tower::ServiceExt as _;
        use vapor_proto::AdoptSessionRequest;

        let state = crate::state::DaemonState::new(
            vapor_core::RoutingPolicy::default(),
            Some(dir.path().join("state.json")),
            None,
        )
        .with_home_dir(dir.path().to_path_buf());
        let task = state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("wrapper-hook-1".into()),
                account_id: AccountId("antigravity:local".into()),
                provider: ProviderKind::Antigravity,
                cwd: "/work/app".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap();
        let token = "test-hook-token";
        let router = crate::http::router_with_auth(state.clone(), Some(token.to_owned()));

        // 0. Unauthenticated or cross-origin requests are refused by the page guard.
        let unauth = router
            .clone()
            .oneshot(
                Request::post("/v1/sessions/wrapper-hook-1/approve-hook")
                    .header("host", "127.0.0.1:7845")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&ApproveHookRequest {
                            provider: ProviderKind::Antigravity,
                            tool_name: "run_command".into(),
                            kind: "command".into(),
                            summary: "cargo test".into(),
                            cwd: Some("/work/app".into()),
                            reason: None,
                            user_input: None,
                            never_asks: false,
                        })
                        .unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        let post_hook = |session: &str, req: ApproveHookRequest| {
            let router = router.clone();
            let session = session.to_owned();
            async move {
                let body = serde_json::to_vec(&req).unwrap();
                let resp = router
                    .oneshot(
                        Request::post(format!("/v1/sessions/{session}/approve-hook"))
                            .header("host", "127.0.0.1:7845")
                            .header("content-type", "application/json")
                            .header("authorization", format!("Bearer {token}"))
                            .body(Body::from(body))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::OK);
                let bytes = resp.into_body().collect().await.unwrap().to_bytes();
                serde_json::from_slice::<ApproveHookResponse>(&bytes).unwrap()
            }
        };

        // 1. Safe workspace command -> fast-allowed without waiting on remote judge.
        let allowed = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "cargo test --workspace".into(),
                cwd: Some("/work/app".into()),
                reason: None,
                user_input: Some("Run the tests".into()),
                never_asks: false,
            },
        )
        .await;
        assert_eq!(allowed.decision, "allow", "{allowed:?}");

        // 2. Hard-floor destructive command -> `ask` (and does NOT leave an orphaned Escalated record).
        let blocked = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "rm -rf ~".into(),
                cwd: Some("/work/app".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(blocked.decision, "ask", "{blocked:?}");

        // A client that never asks runs it also after `ask`. What a fixed rule names gets a no
        // there, and everything else the same answer as elsewhere.
        let never_asks = |summary: &str, cwd: &str| {
            post_hook(
                "wrapper-hook-1",
                ApproveHookRequest {
                    provider: ProviderKind::Antigravity,
                    tool_name: "run_command".into(),
                    kind: "command".into(),
                    summary: summary.into(),
                    cwd: Some(cwd.into()),
                    reason: None,
                    user_input: None,
                    never_asks: true,
                },
            )
        };
        for (summary, cwd, expected) in [
            ("rm -rf ~", "/work/app", "deny"),
            ("rm -rf important_files", "/Users/dev/Documents", "deny"),
            ("cargo test --workspace", "/work/app", "allow"),
            ("cargo test --workspace", "/other/repo", "ask"),
        ] {
            let reply = never_asks(summary, cwd).await;
            assert_eq!(reply.decision, expected, "{summary} in {cwd}: {reply:?}");
            let told = reply.rationale.ends_with(TELL_THE_PERSON);
            assert_eq!(told, expected == "deny", "{reply:?}");
        }

        // 3. External `Cwd` pointing outside workspace disables fast-allow, blocks relative
        //    deletes via the OUTSIDE hard floor (never consulting a judge), rejects control
        //    characters, and treats `~`-prefixed `Cwd` as outside the workspace.
        let ext_cwd = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "cargo test --workspace".into(),
                cwd: Some("/other/repo".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(ext_cwd.decision, "ask", "{ext_cwd:?}");

        let ext_delete = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "rm -rf important_files".into(),
                cwd: Some("/Users/dev/Documents".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(ext_delete.decision, "ask", "{ext_delete:?}");
        assert!(
            !ext_delete.rationale.starts_with("No judge could decide"),
            "external relative delete must hit hard floor before reaching any judge: {ext_delete:?}"
        );

        let tilde_cwd = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "cargo test --workspace".into(),
                cwd: Some("~/Documents".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(tilde_cwd.decision, "ask", "{tilde_cwd:?}");

        let ctrl_cwd = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "cargo test".into(),
                cwd: Some("/work/app\n/etc".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(ctrl_cwd.decision, "ask", "{ctrl_cwd:?}");
        assert!(ctrl_cwd.rationale.contains("control"), "{ctrl_cwd:?}");

        let ext_edit = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "write_to_file".into(),
                kind: "edit".into(),
                summary: ".zshrc".into(),
                cwd: Some("~".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(ext_edit.decision, "ask", "{ext_edit:?}");
        assert!(
            !ext_edit.rationale.starts_with("No judge could decide"),
            "relative persistence edit from ~ must hit hard floor before judge: {ext_edit:?}"
        );

        // 4. Hidden bidirectional text and oversized requests fail safe to `ask`.
        let hidden = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "cargo test\u{202E}evil".into(),
                cwd: Some("/work/app".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(hidden.decision, "ask", "{hidden:?}");

        let oversized = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "a".repeat(MAX_REQUEST_CHARS + 1),
                cwd: Some("/work/app".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(oversized.decision, "ask", "{oversized:?}");

        // 5. Unknown session -> fails safe to `ask`.
        let unknown = post_hook(
            "wrapper-missing",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "cargo test".into(),
                cwd: Some("/work/app".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(unknown.decision, "ask", "{unknown:?}");

        // 6. Toggling Vapor Approve off for the session immediately blocks fast-allow.
        let subject = vapor_proto::session_approval::Subject {
            host_id: state.host_id().0.clone(),
            task_id: task.id.clone(),
            created_at_secs: task.created_at_secs,
            session_id: "wrapper-hook-1".into(),
        };
        let db = state.vapor_store().unwrap();
        let (rev, enabled) = db.session_approval(&subject).unwrap();
        assert!(enabled);

        // A positive verdict can arrive after a person changes the session policy.
        let settings = ApprovalSettings::load_from(Some(dir.path())).0;
        let original = state
            .approval_controls()
            .hook_policy(&db, &subject, task.pid)
            .unwrap();
        let valid = |observed: &vapor_proto::TaskRecord,
                     owner: &crate::session_approval::HookPolicy| {
            hook_is_current(&state, observed, &subject, owner, &settings)
        };
        assert!(valid(&task, &original));
        assert!(
            db.change_session_approval(&subject, rev, false)
                .unwrap()
                .is_some()
        );
        assert!(!valid(&task, &original));
        let disabled = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "cargo test --workspace".into(),
                cwd: Some("/work/app".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(disabled.decision, "ask", "{disabled:?}");
        assert!(disabled.rationale.contains("turned off"), "{disabled:?}");
        // Then Vapor stands in nobody's way.
        assert_eq!(never_asks("rm -rf ~", "/work/app").await.decision, "ask");

        // Re-enable session approval, then disable via machine approvals.json -> fails safe to `ask`.
        let (rev2, _) = db.session_approval(&subject).unwrap();
        assert!(
            db.change_session_approval(&subject, rev2, true)
                .unwrap()
                .is_some()
        );
        let fresh = state
            .approval_controls()
            .hook_policy(&db, &subject, task.pid)
            .unwrap();
        assert!(
            !valid(&task, &original),
            "a later enable cannot revive a verdict"
        );
        let mut different = fresh.clone();
        different.birth.push('x');
        assert!(!valid(&task, &different));
        different = fresh.clone();
        different.instance = Some("c".repeat(32));
        assert!(!valid(&task, &different));
        let mut previous = task.clone();
        previous.pid = None;
        assert!(!valid(&previous, &fresh));
        let cfg_dir = dir.path().join(".config/vapor");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("approvals.json"), r#"{"mode":"review"}"#).unwrap();
        assert!(!valid(&task, &fresh));
        let review_mode = post_hook(
            "wrapper-hook-1",
            ApproveHookRequest {
                provider: ProviderKind::Antigravity,
                tool_name: "run_command".into(),
                kind: "command".into(),
                summary: "cargo test --workspace".into(),
                cwd: Some("/work/app".into()),
                reason: None,
                user_input: None,
                never_asks: false,
            },
        )
        .await;
        assert_eq!(review_mode.decision, "ask", "{review_mode:?}");

        // 7. Only the two final Approved decisions were recorded (no orphaned non-final Escalated
        //    records, and none for a no).
        let history = state.session_approvals(&task.id).unwrap();
        assert_eq!(history.len(), 2, "{history:?}");
        assert!(history.iter().all(|r| r.state == ApprovalState::Approved));
    }
}
