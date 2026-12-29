// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Session monitors owned by `vapord`: periodic wake timers and GitHub Actions
//! workflow run watchers that persist in SQLite and deliver `Vapor:` prompts
//! through `session_inbox` across in-place login switches, cross-client harness
//! switches, wrapper upgrades, and daemon restarts.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

use axum::{
    Extension, Json, Router,
    extract::{Path as UrlPath, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::Value;
use vapor_core::monitors::{
    GithubRunObservation, MAX_ACTIVE_PER_SESSION, MAX_NOTE_CHARS, MESSAGE_SOURCE, MonitorEffect,
    SESSION_MISSING_GRACE_SECS, step_github_run, step_timer, valid_monitor_id,
    validate_create_request, validate_text,
};
use vapor_proto::MessageDeliveryMode;
use vapor_proto::monitors::{
    CompleteMonitorRequest, CreateMonitorRequest, MonitorPhase, MonitorRecord, MonitorTarget,
};
use vapor_store::locks::Mutex as StdMutex;
use vapor_store::monitors::{MonitorCommit, MonitorInsert, MonitorWakePut};

use crate::DaemonState;
use crate::child::{Keep, ProcessOutput, Stopped, collect_output};
use crate::events_v2::Guard;
use crate::inbox::validate_exact_inline_line;
use crate::tokens::Writer;

const GH_SECS: u64 = 20;
const MAX_JSON: u64 = 512 * 1024;
const MAX_POLLS: usize = 4;
const DUE_LIMIT: usize = 32;
const LIST_LIMIT: usize = 200;
const IDLE_SECS: u64 = 300;
const KEEP_SECS: u64 = vapor_store::landings::INBOX_KEEP_SECS;
const SWEEP_SECS: u64 = 3600;

fn next_monitor_id(now_secs: u64) -> String {
    let mut bytes = [0u8; 4];
    if SystemRandom::new().fill(&mut bytes).is_err() {
        let fallback = (std::process::id() as u64) ^ now_secs.rotate_left(13);
        bytes = (fallback as u32).to_be_bytes();
    }
    let suffix = u32::from_be_bytes(bytes);
    format!("mon-{now_secs:x}-{suffix:08x}")
}

/// Asynchronous result of polling one GitHub Actions workflow run.
pub type PollFuture<'a> = Pin<Box<dyn Future<Output = GithubRunObservation> + Send + 'a>>;

/// External condition reader for session monitors. Tests install a fake poller
/// that runs no `gh` commands.
pub trait MonitorPoller: Send + Sync {
    fn poll_github_run<'a>(&'a self, host: &'a str, repo: &'a str, run_id: u64) -> PollFuture<'a>;
    /// A pinned attempt cannot fall back to the latest run.
    fn poll_github_attempt<'a>(
        &'a self,
        _host: &'a str,
        _repo: &'a str,
        _run_id: u64,
        _attempt: u32,
    ) -> PollFuture<'a> {
        Box::pin(async {
            GithubRunObservation::Error(
                "This reader cannot observe a numbered GitHub attempt.".into(),
            )
        })
    }
}

/// In-memory coordination state for the session monitor supervisor.
#[derive(Default)]
pub(crate) struct MonitorNotes {
    pub(crate) wake: tokio::sync::Notify,
    pub(crate) poller: StdMutex<Option<Arc<dyn MonitorPoller>>>,
    /// First time (Unix seconds) a monitor's owning session was observed absent on this daemon.
    pub(crate) missing_since: StdMutex<HashMap<String, u64>>,
}

#[derive(Debug, Default, Clone, Copy)]
struct GhRunPoller;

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

fn brief(text: &str) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    vapor_core::monitors::sanitize_token(line, 180)
}

fn gh_failure(out: &ProcessOutput) -> String {
    match brief(&out.stderr) {
        reason if reason.is_empty() => format!("gh ended with {}", out.status),
        reason => reason,
    }
}

fn gh_command(bin: &Path, host: &str, args: &[&str]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(bin);
    let effective_host = if host.is_empty() { "github.com" } else { host };
    command
        .args(args)
        .env("GH_HOST", effective_host)
        .env_remove("GH_REPO")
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
    command
}

/// [missions.turn] Other read-only GitHub observations use the monitor's
/// executable, host, noninteractive environment, and bounded process group.
pub(crate) async fn github_observation(endpoint: &str, deadline: Instant) -> Option<String> {
    github_api("github.com", endpoint, deadline).await.ok()
}

async fn github_api(
    host: &str,
    endpoint: &str,
    deadline: Instant,
) -> Result<String, GithubRunObservation> {
    let bin = find_gh().ok_or_else(|| {
        GithubRunObservation::Error(
            "the gh command is not installed where vapord can find it".into(),
        )
    })?;
    let mut child = gh_command(&bin, host, &["api", endpoint])
        .spawn()
        .map_err(|err| {
            GithubRunObservation::Error(format!("gh could not start: {}", err.kind()))
        })?;
    let out = collect_output(&mut child, "", deadline, "gh", Keep::Truncate(MAX_JSON + 1))
        .await
        .map_err(|error| {
            GithubRunObservation::Error(match error {
                Stopped::TimedOut(_) => format!("gh did not answer within {GH_SECS} seconds"),
                Stopped::Failed(reason) => brief(&reason),
            })
        })?;
    if !out.status.success() {
        return Err(GithubRunObservation::Error(gh_failure(&out)));
    }
    if out.stdout.len() as u64 > MAX_JSON {
        return Err(GithubRunObservation::Error(
            "GitHub response exceeds the size limit.".into(),
        ));
    }
    Ok(out.stdout)
}

/// Parses the JSON returned by `gh api repos/<owner>/<repo>/actions/runs/<id>`.
pub(crate) fn parse_github_run_json(raw: &str) -> GithubRunObservation {
    parse_run(raw, None)
}

fn parse_run(raw: &str, expected: Option<(u64, u32)>) -> GithubRunObservation {
    let value: Value = match serde_json::from_str(raw.trim()) {
        Ok(v) => v,
        Err(_) => {
            return GithubRunObservation::Error("gh printed run data that is not JSON".into());
        }
    };
    if let Some((run, attempt)) = expected
        && (value["id"].as_u64() != Some(run)
            || value["run_attempt"].as_u64() != Some(u64::from(attempt)))
    {
        return GithubRunObservation::Error("GitHub returned a different run or attempt.".into());
    }
    let Some(status) = value
        .get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return GithubRunObservation::Error("gh printed a GitHub run without status".into());
    };
    let conclusion = value
        .get("conclusion")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    GithubRunObservation::Poll {
        status: status.to_owned(),
        conclusion,
    }
}

impl MonitorPoller for GhRunPoller {
    fn poll_github_run<'a>(&'a self, host: &'a str, repo: &'a str, run_id: u64) -> PollFuture<'a> {
        poll_run(host, repo, run_id, None)
    }
    fn poll_github_attempt<'a>(
        &'a self,
        host: &'a str,
        repo: &'a str,
        run_id: u64,
        attempt: u32,
    ) -> PollFuture<'a> {
        poll_run(host, repo, run_id, Some(attempt))
    }
}

fn poll_run<'a>(host: &'a str, repo: &'a str, run_id: u64, attempt: Option<u32>) -> PollFuture<'a> {
    Box::pin(async move {
        if (!host.is_empty() && !vapor_core::forge::valid_forge_host(host))
            || !vapor_core::landing::valid_repo(repo)
            || run_id == 0
            || attempt == Some(0)
        {
            return GithubRunObservation::Error("stored GitHub run target is invalid".into());
        }
        let mut endpoint = format!("repos/{repo}/actions/runs/{run_id}");
        if let Some(attempt) = attempt {
            endpoint.push_str(&format!("/attempts/{attempt}"));
        }
        let deadline = Instant::now() + Duration::from_secs(GH_SECS);
        let raw = match github_api(host, &endpoint, deadline).await {
            Ok(raw) => raw,
            Err(error) => return error,
        };
        match attempt {
            Some(attempt) => parse_run(&raw, Some((run_id, attempt))),
            None => parse_github_run_json(&raw),
        }
    })
}

/// One wall-clock sample per tick. Include time spent waiting for a poll slot,
/// the store, and the poll itself, without following wall-clock adjustments.
#[derive(Clone, Copy)]
struct TickClock {
    epoch: u64,
    started: Instant,
}

impl TickClock {
    fn now(self) -> u64 {
        self.epoch.saturating_add(self.started.elapsed().as_secs())
    }
}

impl DaemonState {
    /// Installs a custom monitor poller for tests.
    #[doc(hidden)]
    pub fn set_monitor_poller(&self, poller: Arc<dyn MonitorPoller>) {
        *self
            .monitor_notes()
            .poller
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(poller);
    }

    pub(crate) fn monitor_poller(&self) -> Arc<dyn MonitorPoller> {
        self.monitor_notes()
            .poller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(|| Arc::new(GhRunPoller))
    }

    /// Spawns the background supervisor that evaluates due session monitors.
    pub fn spawn_monitor_supervisor(&self) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        crate::spawn_background(async move {
            let mut last_sweep = Self::now_secs();
            loop {
                let now = Self::now_secs();
                if let Err(err) = state.run_monitor_tick(now).await {
                    eprintln!("vapord: monitor tick failed: {err}");
                }
                if now.saturating_sub(last_sweep) >= SWEEP_SECS {
                    last_sweep = now;
                    let cutoff = now.saturating_sub(KEEP_SECS);
                    let prune_state = state.clone();
                    let _ = crate::blocking::run(move || {
                        if let Ok(db) = prune_state.vapor_store() {
                            let _ = db.monitor_prune(cutoff);
                        }
                    })
                    .await;
                }

                let next_due = {
                    let s = state.clone();
                    crate::blocking::run(move || {
                        s.vapor_store()
                            .ok()
                            .and_then(|db| db.monitor_next_due().ok())
                            .flatten()
                    })
                    .await
                    .ok()
                    .flatten()
                };
                let wait_secs = match next_due {
                    Some(due) => due.saturating_sub(Self::now_secs()).clamp(1, IDLE_SECS),
                    None => IDLE_SECS,
                };
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait_secs)) => {}
                    _ = state.monitor_notes().wake.notified() => {}
                }
            }
        })
    }

    /// Runs one deterministic evaluation pass for all monitors due at `now`.
    pub async fn run_monitor_tick(&self, now: u64) -> Result<usize, String> {
        let clock = TickClock {
            epoch: now,
            started: Instant::now(),
        };
        let state = self.clone();
        let due = crate::blocking::run(move || {
            let db = state.vapor_store().map_err(|e| e.to_string())?;
            db.monitor_due(now, DUE_LIMIT)
        })
        .await
        .map_err(|e| e.to_string())??;

        if due.is_empty() {
            return Ok(0);
        }

        let poller = self.monitor_poller();
        let mut set = tokio::task::JoinSet::new();
        let mut iter = due.into_iter();
        let mut count = 0usize;

        let spawn_next = |set: &mut tokio::task::JoinSet<Result<bool, String>>,
                          mon: MonitorRecord| {
            let state = self.clone();
            let poller = poller.clone();
            set.spawn(async move { state.process_due_monitor(mon, clock, poller).await });
        };

        for _ in 0..MAX_POLLS {
            if let Some(mon) = iter.next() {
                spawn_next(&mut set, mon);
            }
        }
        while let Some(joined) = set.join_next().await {
            match joined {
                Ok(Ok(true)) => count += 1,
                Ok(Ok(false)) => {}
                Ok(Err(err)) => eprintln!("vapord: failed to step monitor: {err}"),
                Err(err) => eprintln!("vapord: monitor task panicked: {err}"),
            }
            if let Some(mon) = iter.next() {
                spawn_next(&mut set, mon);
            }
        }
        Ok(count)
    }

    async fn process_due_monitor(
        &self,
        mut mon: MonitorRecord,
        clock: TickClock,
        poller: Arc<dyn MonitorPoller>,
    ) -> Result<bool, String> {
        // Check whether the owning wrapper session is live before doing any work.
        let Some((mut record_id, mut wrapper)) = self.resolve_live_session(&mon.session_id) else {
            let closed = self
                .newest_wrapper_task(&mon.session_id, |_| true)
                .is_some_and(|t| {
                    matches!(
                        t.state,
                        vapor_proto::TaskState::Exited | vapor_proto::TaskState::Failed
                    )
                });
            let now = clock.now();
            let first_missing = {
                let mut missing = self
                    .monitor_notes()
                    .missing_since
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *missing.entry(mon.id.clone()).or_insert(now)
            };
            if closed
                || now >= mon.expires_at_secs
                || now.saturating_sub(first_missing) >= SESSION_MISSING_GRACE_SECS
            {
                let (phase, detail) = if closed {
                    (MonitorPhase::SessionClosed, "owning session ended")
                } else if now >= mon.expires_at_secs {
                    (MonitorPhase::Expired, "expired while session was absent")
                } else {
                    (MonitorPhase::SessionClosed, "owning session unavailable")
                };
                self.monitor_notes()
                    .missing_since
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&mon.id);
                let state = self.clone();
                let id = mon.id.clone();
                crate::blocking::run(move || {
                    let db = state.vapor_store().map_err(|e| e.to_string())?;
                    db.monitor_finish(&id, phase, Some(detail), now).map(|_| ())
                })
                .await
                .map_err(|e| e.to_string())??;
                return Ok(true);
            }
            // Grace period right after a daemon restart while wrappers re-adopt.
            // Keep `updated_at_secs` unchanged and guarantee `next_check_at_secs > now`.
            mon.next_check_at_secs = Some(now.saturating_add(15).min(mon.expires_at_secs));
            let state = self.clone();
            let committed = crate::blocking::run(move || {
                let db = state.vapor_store().map_err(|e| e.to_string())?;
                db.monitor_commit_step(&mon, &[], now)
            })
            .await
            .map_err(|e| e.to_string())??;
            return Ok(matches!(committed, MonitorCommit::Committed { .. }));
        };

        self.monitor_notes()
            .missing_since
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&mon.id);

        let (step_now, effects) = match &mon.target {
            MonitorTarget::Timer => {
                let pending_id = mon.pending_message_id.clone();
                let state = self.clone();
                let pending_waiting = if let Some(msg_id) = pending_id {
                    crate::blocking::run(move || {
                        let db = state.vapor_store().map_err(|e| e.to_string())?;
                        db.monitor_inbox_waiting(&msg_id)
                    })
                    .await
                    .map_err(|e| e.to_string())??
                } else {
                    false
                };
                let now = clock.now();
                (now, step_timer(&mut mon, now, pending_waiting))
            }
            MonitorTarget::GithubRun {
                host, repo, run_id, ..
            }
            | MonitorTarget::GithubAttempt {
                host, repo, run_id, ..
            } => {
                let obs = match mon.target.attempt() {
                    Some(attempt) => {
                        poller
                            .poll_github_attempt(host, repo, *run_id, attempt)
                            .await
                    }
                    None => poller.poll_github_run(host, repo, *run_id).await,
                };
                let step_now = clock.now();
                // Re-resolve live task in case the session switched harnesses while polling.
                if let Some((latest_rec, latest_wrap)) = self.resolve_live_session(&mon.session_id)
                {
                    record_id = latest_rec;
                    wrapper = latest_wrap;
                }
                (step_now, step_github_run(&mut mon, step_now, obs))
            }
        };

        let mut wakes = Vec::with_capacity(effects.len());
        for MonitorEffect::QueueWake { message_id, text } in effects {
            let checked = validate_exact_inline_line(&text, MessageDeliveryMode::MainTurn)
                .map_err(|e| e.to_string())?;
            wakes.push(MonitorWakePut {
                id: message_id,
                session_record: record_id.clone(),
                wrapper_session: wrapper.clone(),
                text: checked,
                source: MESSAGE_SOURCE.to_owned(),
            });
        }

        let state = self.clone();
        let commit = crate::blocking::run(move || {
            let db = state.vapor_store().map_err(|e| e.to_string())?;
            db.monitor_commit_step(&mon, &wakes, step_now)
        })
        .await
        .map_err(|e| e.to_string())??;

        match commit {
            MonitorCommit::Stale => Ok(false),
            MonitorCommit::Committed { queued_any } => {
                if queued_any {
                    self.approval_controls().wake_inbox(&record_id, &wrapper);
                }
                Ok(true)
            }
        }
    }
}

/// Closes active monitors belonging to a session that has exited or been lost.
pub(crate) fn session_ended(state: &DaemonState, wrapper_session: &str) {
    let Some(db) = state.vapor_store_if_open() else {
        return;
    };
    let now = DaemonState::now_secs();
    match db.monitor_close_session(wrapper_session, "owning session ended", now) {
        Ok(closed) if closed > 0 => {
            state.monitor_notes().wake.notify_one();
        }
        Ok(_) => {}
        Err(err) => {
            eprintln!(
                "vapord: failed to close monitors for ended session {wrapper_session}: {err}"
            );
        }
    }
}

/// Guarded local-only routes for cross-harness session monitors.
pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/monitors", get(list_monitors).post(create_monitor))
        .route("/v1/monitors/{id}", get(get_monitor).delete(cancel_monitor))
        .route("/v1/monitors/{id}/done", post(complete_monitor))
}

#[derive(Debug, Default, Deserialize)]
struct ListMonitorsQuery {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    all: bool,
}

fn check_person_origin(
    state: &DaemonState,
    writer: &Writer,
    peer: Option<crate::http::Peer>,
) -> Result<(), (StatusCode, String)> {
    if *writer == Writer::Person {
        crate::connections::not_from_a_session(state, peer).map_err(|_| {
            (
                StatusCode::FORBIDDEN,
                "Manage monitors with your session key.".to_owned(),
            )
        })?;
    }
    Ok(())
}

fn resolve_owner_session(
    state: &DaemonState,
    writer: &Writer,
    requested: Option<&str>,
) -> Result<(String, String), (StatusCode, String)> {
    let requested = requested.map(str::trim).filter(|s| !s.is_empty());
    match writer {
        Writer::Session { session } | Writer::Wrapper { session } => {
            let Some((record_id, wrapper)) = state.resolve_live_session(session) else {
                return Err((
                    StatusCode::FORBIDDEN,
                    "This session is not live on the daemon.".to_owned(),
                ));
            };
            if let Some(target) = requested
                && target != wrapper
                && target != record_id
            {
                return Err((
                    StatusCode::FORBIDDEN,
                    "A session can manage monitors only for itself.".to_owned(),
                ));
            }
            Ok((record_id, wrapper))
        }
        Writer::Person => {
            let Some(target) = requested else {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "Outside a Vapor session, specify --session <id> naming a live session."
                        .to_owned(),
                ));
            };
            let Some(binding) = state.resolve_live_session(target) else {
                return Err((
                    StatusCode::NOT_FOUND,
                    format!("session `{target}` is not running on this host"),
                ));
            };
            Ok(binding)
        }
    }
}

fn ensure_can_access(writer: &Writer, record: &MonitorRecord) -> Result<(), (StatusCode, String)> {
    if let Writer::Session { session } | Writer::Wrapper { session } = writer
        && record.session_id != *session
    {
        return Err((
            StatusCode::FORBIDDEN,
            "A session can access only its own monitors.".to_owned(),
        ));
    }
    Ok(())
}

async fn create_monitor(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    headers: HeaderMap,
    peer: crate::prompt_history::Origin,
    Json(req): Json<CreateMonitorRequest>,
) -> Result<impl axum::response::IntoResponse, (StatusCode, String)> {
    let validated = validate_create_request(&req).map_err(|err| (StatusCode::BAD_REQUEST, err))?;
    let raw_peer = peer.map(|p| p.0.0);
    let requested_session = req.session_id.clone();

    let (status, disposition, record) = crate::blocking::run(move || {
        let peer = raw_peer.map(|p| p.named_by(&headers));
        check_person_origin(&state, &writer, peer)?;
        let (owner, wrapper) = resolve_owner_session(&state, &writer, requested_session.as_deref())?;
        let now = DaemonState::now_secs();
        let next_check = match validated.target {
            MonitorTarget::Timer => now.saturating_add(validated.interval_secs),
            MonitorTarget::GithubRun { .. } | MonitorTarget::GithubAttempt{..} => now,
        };
        let record = MonitorRecord {
            id: next_monitor_id(now),
            session_id: wrapper,
            target: validated.target,
            phase: MonitorPhase::Active,
            label: validated.label,
            prompt: validated.prompt,
            key: validated.key,
            interval_secs: validated.interval_secs,
            checks_fired: 0,
            max_checks: validated.max_checks,
            created_at_secs: now,
            updated_at_secs: now,
            next_check_at_secs: Some(next_check),
            expires_at_secs: now.saturating_add(validated.ttl_secs),
            last_checked_at_secs: None,
            last_status: None,
            last_conclusion: None,
            last_error: None,
            consecutive_errors: 0,
            pending_message_id: None,
            detail: None,
        };
        let db = state
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let _delivery = state.admit_delivery(&owner, Some(&record.session_id)).ok_or_else(|| {
            (StatusCode::CONFLICT, "The session changed or is closing. Choose a running session.".to_owned())
        })?;
        let inserted = db
            .monitor_insert(&record, MAX_ACTIVE_PER_SESSION)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?;
        match inserted {
            MonitorInsert::Created(created) => {
                state.monitor_notes().wake.notify_one();
                Ok((StatusCode::CREATED, "created", created))
            }
            MonitorInsert::Existing(existing) => Ok((StatusCode::OK, "replayed", existing)),
            // Preserve the response body and success status for key-based lookups.
            MonitorInsert::Conflict(active) => Ok((StatusCode::OK, "conflict", active)),
            MonitorInsert::LimitReached => Err((
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "this session already has {MAX_ACTIVE_PER_SESSION} active monitors; finish or remove one first"
                ),
            )),
        }
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

    Ok((
        status,
        [("x-vapor-monitor-registration", disposition)],
        Json(record),
    ))
}

async fn list_monitors(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    headers: HeaderMap,
    peer: crate::prompt_history::Origin,
    Query(query): Query<ListMonitorsQuery>,
) -> Result<Json<Vec<MonitorRecord>>, (StatusCode, String)> {
    let raw_peer = peer.map(|p| p.0.0);
    let records = crate::blocking::run(move || {
        let peer = raw_peer.map(|p| p.named_by(&headers));
        let writer = guard
            .authenticated_writer(&headers, peer)
            .map_err(|(status, msg)| (status, msg.to_owned()))?;
        check_person_origin(&state, &writer, peer)?;
        let filter_session = match &writer {
            Writer::Session { session } | Writer::Wrapper { session } => {
                let requested = query
                    .session_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(target) = requested {
                    let live = state.resolve_live_session(session);
                    let matches_self = target == session
                        || live
                            .as_ref()
                            .is_some_and(|(rec, wrap)| target == rec || target == wrap);
                    if !matches_self {
                        return Err((
                            StatusCode::FORBIDDEN,
                            "A session can list only its own monitors.".to_owned(),
                        ));
                    }
                }
                Some(session.clone())
            }
            Writer::Person => query
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| {
                    state
                        .resolve_live_session(raw)
                        .map(|(_, wrapper)| wrapper)
                        .or_else(|| {
                            state
                                .get_task(raw)
                                .and_then(|task| task.session_id.map(|id| id.0))
                        })
                        .unwrap_or_else(|| raw.to_owned())
                }),
        };
        let db = state
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.monitor_list(filter_session.as_deref(), query.all, LIST_LIMIT)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(records))
}

async fn get_monitor(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    headers: HeaderMap,
    peer: crate::prompt_history::Origin,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<MonitorRecord>, (StatusCode, String)> {
    if !valid_monitor_id(&id) {
        return Err((StatusCode::BAD_REQUEST, "invalid monitor id".to_owned()));
    }
    let raw_peer = peer.map(|p| p.0.0);
    let record = crate::blocking::run(move || {
        let peer = raw_peer.map(|p| p.named_by(&headers));
        let writer = guard
            .authenticated_writer(&headers, peer)
            .map_err(|(status, msg)| (status, msg.to_owned()))?;
        check_person_origin(&state, &writer, peer)?;
        let db = state
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let Some(record) = db
            .monitor_get(&id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
        else {
            return Err((StatusCode::NOT_FOUND, format!("monitor `{id}` not found")));
        };
        ensure_can_access(&writer, &record)?;
        Ok(record)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(record))
}

async fn complete_monitor(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    headers: HeaderMap,
    peer: crate::prompt_history::Origin,
    UrlPath(id): UrlPath<String>,
    Json(req): Json<CompleteMonitorRequest>,
) -> Result<Json<MonitorRecord>, (StatusCode, String)> {
    if !valid_monitor_id(&id) {
        return Err((StatusCode::BAD_REQUEST, "invalid monitor id".to_owned()));
    }
    let note = match req.note.as_deref() {
        Some(raw) => {
            let cleaned = validate_text(raw, "note", MAX_NOTE_CHARS)
                .map_err(|err| (StatusCode::BAD_REQUEST, err))?;
            (!cleaned.is_empty()).then_some(cleaned)
        }
        None => None,
    };
    let raw_peer = peer.map(|p| p.0.0);
    let updated = crate::blocking::run(move || {
        let peer = raw_peer.map(|p| p.named_by(&headers));
        check_person_origin(&state, &writer, peer)?;
        let db = state
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let Some(existing) = db
            .monitor_get(&id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
        else {
            return Err((StatusCode::NOT_FOUND, format!("monitor `{id}` not found")));
        };
        ensure_can_access(&writer, &existing)?;
        let detail = note.as_deref().or(Some("marked done"));
        let finished = db
            .monitor_finish(
                &id,
                MonitorPhase::Completed,
                detail,
                DaemonState::now_secs(),
            )
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or_else(|| (StatusCode::NOT_FOUND, format!("monitor `{id}` not found")))?;
        state
            .monitor_notes()
            .missing_since
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        state.monitor_notes().wake.notify_one();
        Ok(finished)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(updated))
}

async fn cancel_monitor(
    State(state): State<DaemonState>,
    Extension(writer): Extension<Writer>,
    headers: HeaderMap,
    peer: crate::prompt_history::Origin,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<MonitorRecord>, (StatusCode, String)> {
    if !valid_monitor_id(&id) {
        return Err((StatusCode::BAD_REQUEST, "invalid monitor id".to_owned()));
    }
    let raw_peer = peer.map(|p| p.0.0);
    let updated = crate::blocking::run(move || {
        let peer = raw_peer.map(|p| p.named_by(&headers));
        check_person_origin(&state, &writer, peer)?;
        let db = state
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let Some(existing) = db
            .monitor_get(&id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
        else {
            return Err((StatusCode::NOT_FOUND, format!("monitor `{id}` not found")));
        };
        ensure_can_access(&writer, &existing)?;
        let finished = db
            .monitor_finish(
                &id,
                MonitorPhase::Cancelled,
                Some("cancelled"),
                DaemonState::now_secs(),
            )
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or_else(|| (StatusCode::NOT_FOUND, format!("monitor `{id}` not found")))?;
        state
            .monitor_notes()
            .missing_since
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        state.monitor_notes().wake.notify_one();
        Ok(finished)
    })
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(updated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use std::collections::VecDeque;
    use tower::ServiceExt;
    use vapor_proto::{
        AccountId, AccountReadiness, AccountRecord, AdoptSessionRequest, InboxMessage, InboxSettle,
        PoolEvent, ProviderKind, SessionDeliveryState, SessionId,
    };

    struct FakePoller {
        responses: StdMutex<VecDeque<GithubRunObservation>>,
    }

    impl FakePoller {
        fn new(items: impl IntoIterator<Item = GithubRunObservation>) -> Arc<Self> {
            Arc::new(Self {
                responses: StdMutex::new(items.into_iter().collect()),
            })
        }
    }

    impl MonitorPoller for FakePoller {
        fn poll_github_run<'a>(
            &'a self,
            _host: &'a str,
            _repo: &'a str,
            _run_id: u64,
        ) -> PollFuture<'a> {
            let next = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| GithubRunObservation::Error("no fake response".into()));
            Box::pin(async move { next })
        }
    }

    async fn setup_session(
        state: &DaemonState,
        wrapper: &str,
        account: &str,
        provider: ProviderKind,
    ) -> String {
        state
            .upsert_account(AccountRecord {
                facets: Default::default(),
                id: AccountId(account.into()),
                label: account.into(),
                provider,
                host_id: None,
                pinned_host: None,
                config_dir: None,
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: Default::default(),
            })
            .await
            .unwrap();
        state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId(wrapper.into()),
                account_id: AccountId(account.into()),
                provider,
                cwd: "/work/project".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap();
        state.tokens().issue(wrapper, "start").unwrap().unwrap().1
    }

    async fn call(router: &Router, req: Request<Body>) -> (StatusCode, String) {
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = to_bytes(resp.into_body(), 65_536).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn post_json(path: &str, body: &str, token: &str) -> Request<Body> {
        Request::post(path)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(body.to_owned()))
            .unwrap()
    }

    fn get_auth(path: &str, token: &str) -> Request<Body> {
        Request::get(path)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    }

    fn delete_auth(path: &str, token: &str) -> Request<Body> {
        Request::delete(path)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn timer_monitor_survives_cross_harness_switch_coalesces_and_respects_done() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person-token".into());
        let session_token =
            setup_session(&state, "vapor-swap-1", "codex:first", ProviderKind::Codex).await;
        let router = crate::http::router(state.clone());

        let create_body = serde_json::json!({
            "target": {"kind": "timer"},
            "interval_secs": 300,
            "max_checks": 5,
            "label": "Release review",
            "prompt": "Check release status.",
            "key": "rel-1"
        })
        .to_string();
        let (status, body) = call(
            &router,
            post_json("/v1/monitors", &create_body, &session_token),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let created: MonitorRecord = serde_json::from_str(&body).unwrap();
        assert_eq!(created.session_id, "vapor-swap-1");

        // Idempotent retry with the same key returns the existing monitor.
        let (status, dup_body) = call(
            &router,
            post_json("/v1/monitors", &create_body, &session_token),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{dup_body}");
        let dup: MonitorRecord = serde_json::from_str(&dup_body).unwrap();
        assert_eq!(dup.id, created.id);
        let changed = create_body.replace("Check release status.", "Check something else.");
        let response = router
            .clone()
            .oneshot(post_json("/v1/monitors", &changed, &session_token))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()["x-vapor-monitor-registration"],
            "conflict"
        );
        let retained: MonitorRecord =
            serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
        assert_eq!(retained, created);

        // Simulate a cross-provider harness switch on the same wrapper session (Codex -> Antigravity).
        let _ = setup_session(
            &state,
            "vapor-swap-1",
            "agy:second",
            ProviderKind::Antigravity,
        )
        .await;

        let due = created.next_check_at_secs.unwrap();
        assert_eq!(state.run_monitor_tick(due).await.unwrap(), 1);

        // Another tick at the next interval before the session claims check 1 does NOT queue a duplicate or burn check 2.
        assert_eq!(state.run_monitor_tick(due + 300).await.unwrap(), 1);
        let mon_mid = state
            .vapor_store()
            .unwrap()
            .monitor_get(&created.id)
            .unwrap()
            .unwrap();
        assert_eq!(mon_mid.checks_fired, 1);

        // The replacement Antigravity harness polls the same wrapper inbox and receives check 1/5.
        let claimed: InboxMessage = state
            .claim_session_message("vapor-swap-1", SessionDeliveryState::IdlePrompt, true)
            .unwrap()
            .expect("replacement harness receives monitor wake");
        assert_eq!(claimed.id, format!("monitor/{}/1", created.id));
        assert!(claimed.text.contains("Release review"));
        assert!(claimed.text.contains("check 1/5"));
        assert!(
            claimed
                .text
                .contains(&format!("vapor monitor done {}", created.id))
        );

        // Settle check 1, then verify check 2 fires after settling.
        let encoded = claimed.id.replace('/', "%2F");
        let (status, _) = call(
            &router,
            post_json(
                &format!("/v1/sessions/vapor-swap-1/inbox/{encoded}"),
                &serde_json::to_string(&InboxSettle {
                    outcome: InboxSettle::SENT.into(),
                })
                .unwrap(),
                "person-token",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let next_due = state
            .vapor_store()
            .unwrap()
            .monitor_get(&created.id)
            .unwrap()
            .unwrap()
            .next_check_at_secs
            .unwrap();
        assert_eq!(state.run_monitor_tick(next_due).await.unwrap(), 1);
        let second = state
            .claim_session_message("vapor-swap-1", SessionDeliveryState::IdlePrompt, true)
            .unwrap()
            .expect("second wake after first settled");
        assert!(second.text.contains("check 2/5"));

        // New harness marks monitor done once approved.
        let (status, done_body) = call(
            &router,
            post_json(
                &format!("/v1/monitors/{}/done", created.id),
                r#"{"note":"Approved for external testing"}"#,
                &session_token,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{done_body}");
        let finished: MonitorRecord = serde_json::from_str(&done_body).unwrap();
        assert_eq!(finished.phase, MonitorPhase::Completed);
        assert_eq!(
            finished.detail.as_deref(),
            Some("Approved for external testing")
        );
        assert_eq!(state.run_monitor_tick(next_due + 1000).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn a_pinned_monitor_does_not_poll_the_latest_run() {
        struct Pinned;
        impl MonitorPoller for Pinned {
            fn poll_github_run<'a>(&'a self, _: &'a str, _: &'a str, _: u64) -> PollFuture<'a> {
                panic!("attempt lost")
            }
            fn poll_github_attempt<'a>(
                &'a self,
                host: &'a str,
                repo: &'a str,
                id: u64,
                attempt: u32,
            ) -> PollFuture<'a> {
                assert_eq!((host, repo, id, attempt), ("", "example/project", 42, 2));
                Box::pin(async {
                    GithubRunObservation::Poll {
                        status: "completed".into(),
                        conclusion: Some("failure".into()),
                    }
                })
            }
        }
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person-token".into());
        let token = setup_session(&state, "vapor-a", "claude:a", ProviderKind::Claude).await;
        state.set_monitor_poller(Arc::new(Pinned));
        let router = crate::http::router(state.clone());
        let create=serde_json::json!({
            "target":{"kind":"github_attempt","repo":"Example/Project","run_id":42,"attempt":2,"url":""},
            "interval_secs":60,
        }).to_string();
        let (status, body) = call(&router, post_json("/v1/monitors", &create, &token)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let mon: MonitorRecord = serde_json::from_str(&body).unwrap();
        assert!(
            matches!(&mon.target, MonitorTarget::GithubAttempt{url,..} if url.ends_with("/runs/42/attempts/2"))
        );
        let at = mon.next_check_at_secs.unwrap();
        assert_eq!(state.run_monitor_tick(at).await.unwrap(), 1);
        let message = state
            .claim_session_message("vapor-a", SessionDeliveryState::IdlePrompt, true)
            .unwrap()
            .unwrap();
        assert!(
            message
                .text
                .contains("#42 attempt 2 in example/project completed (failure)")
        );
        assert_eq!(state.run_monitor_tick(at + 60).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn github_run_monitor_wakes_new_harness_only_on_completion_and_enforces_isolation() {
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person-token".into());
        let tok_a = setup_session(&state, "vapor-a", "claude:a", ProviderKind::Claude).await;
        let tok_b = setup_session(&state, "vapor-b", "codex:b", ProviderKind::Codex).await;
        state.set_monitor_poller(FakePoller::new([
            GithubRunObservation::Poll {
                status: "in_progress".into(),
                conclusion: None,
            },
            GithubRunObservation::Poll {
                status: "completed".into(),
                conclusion: Some("success".into()),
            },
        ]));
        let router = crate::http::router(state.clone());

        let create = serde_json::json!({
            "target": {
                "kind": "github_run",
                "host": "",
                "repo": "vaportown/vapor-mac",
                "run_id": 52010677056u64,
                "url": "https://github.com/vaportown/vapor-mac/actions/runs/52010677056"
            },
            "interval_secs": 60,
            "label": "Release upload",
            "prompt": "Submit build to beta."
        })
        .to_string();
        let (status, body) = call(&router, post_json("/v1/monitors", &create, &tok_a)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let mon: MonitorRecord = serde_json::from_str(&body).unwrap();

        // Unauthenticated GET is rejected, and session B sees only its own (empty) list.
        assert_eq!(
            call(
                &router,
                Request::get("/v1/monitors").body(Body::empty()).unwrap()
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        let (status, list_b) = call(&router, get_auth("/v1/monitors", &tok_b)).await;
        assert_eq!(status, StatusCode::OK, "{list_b}");
        assert_eq!(
            serde_json::from_str::<Vec<MonitorRecord>>(&list_b).unwrap(),
            vec![]
        );

        // Session B cannot read, complete, or cancel session A's monitor.
        assert_eq!(
            call(
                &router,
                get_auth(&format!("/v1/monitors/{}", mon.id), &tok_b)
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(
                &router,
                delete_auth(&format!("/v1/monitors/{}", mon.id), &tok_b)
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            call(&router, get_auth("/v1/monitors?session_id=vapor-a", &tok_b))
                .await
                .0,
            StatusCode::FORBIDDEN
        );

        // First poll: in_progress -> zero inbox messages.
        let t0 = mon.next_check_at_secs.unwrap();
        assert_eq!(state.run_monitor_tick(t0).await.unwrap(), 1);
        assert!(
            state
                .claim_session_message("vapor-a", SessionDeliveryState::IdlePrompt, true)
                .unwrap()
                .is_none()
        );

        // Session A switches from Claude to Codex while the GitHub run is in flight.
        let _ = setup_session(&state, "vapor-a", "codex:c", ProviderKind::Codex).await;

        // Second poll: completed (success) -> wakes session A on Codex.
        assert_eq!(state.run_monitor_tick(t0 + 60).await.unwrap(), 1);
        let msg = state
            .claim_session_message("vapor-a", SessionDeliveryState::IdlePrompt, true)
            .unwrap()
            .expect("completed GitHub run wakes replacement harness");
        assert!(
            msg.text
                .contains("vaportown/vapor-mac#52010677056 completed (success)")
        );
        assert!(msg.text.contains("Submit build to beta."));

        // Monitor is now completed.
        let done = state
            .vapor_store()
            .unwrap()
            .monitor_get(&mon.id)
            .unwrap()
            .unwrap();
        assert_eq!(done.phase, MonitorPhase::Completed);
        assert_eq!(done.last_conclusion.as_deref(), Some("success"));
    }

    #[tokio::test]
    async fn missing_session_gets_full_restart_grace_and_eventually_closes_without_looping() {
        let dir = crate::TempDir::new("vapord-monitors-grace");
        let state_path = dir.join("pool.json");
        let state = DaemonState::load_or_new(
            vapor_core::RoutingPolicy::default(),
            Some(state_path.clone()),
            None,
        )
        .unwrap();
        state.set_local_token("person-token".into());
        let tok = setup_session(&state, "vapor-grace", "claude:a", ProviderKind::Claude).await;
        let router = crate::http::router(state.clone());

        // Create a monitor with a 10-minute interval (> 120s grace window).
        let create = serde_json::json!({
            "target": {"kind": "timer"},
            "interval_secs": 600,
            "max_checks": 2,
            "label": "Long wait",
            "prompt": "Check after restart."
        })
        .to_string();
        let (status, body) = call(&router, post_json("/v1/monitors", &create, &tok)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let mon: MonitorRecord = serde_json::from_str(&body).unwrap();
        let due = mon.next_check_at_secs.unwrap();
        assert!(
            state
                .vapor_store()
                .unwrap()
                .remove_task("session-vapor-grace", due)
                .unwrap()
        );
        drop(router);
        drop(state);

        // Restart daemon with the owning session absent from the persisted task store
        // (e.g., before re-adoption or after a task sweep). Even though `due - created == 600 > 120`,
        // the monitor gets a full `SESSION_MISSING_GRACE_SECS` grace window starting from `due`.
        let restarted =
            DaemonState::load_or_new(vapor_core::RoutingPolicy::default(), Some(state_path), None)
                .unwrap();
        assert_eq!(restarted.run_monitor_tick(due).await.unwrap(), 1);
        let mid = restarted
            .vapor_store()
            .unwrap()
            .monitor_get(&mon.id)
            .unwrap()
            .unwrap();
        assert_eq!(mid.phase, MonitorPhase::Active);
        assert_eq!(mid.next_check_at_secs, Some(due + 15));

        // Still within grace 60s later: stays Active, never resets updated_at_secs.
        assert_eq!(restarted.run_monitor_tick(due + 60).await.unwrap(), 1);
        let mid2 = restarted
            .vapor_store()
            .unwrap()
            .monitor_get(&mon.id)
            .unwrap()
            .unwrap();
        assert_eq!(mid2.phase, MonitorPhase::Active);
        assert_eq!(mid2.updated_at_secs, mon.updated_at_secs);

        // Once grace elapses without re-adoption, closes cleanly as SessionClosed (never loops).
        assert_eq!(
            restarted
                .run_monitor_tick(due + SESSION_MISSING_GRACE_SECS)
                .await
                .unwrap(),
            1
        );
        let closed = restarted
            .vapor_store()
            .unwrap()
            .monitor_get(&mon.id)
            .unwrap()
            .unwrap();
        assert_eq!(closed.phase, MonitorPhase::SessionClosed);
        assert_eq!(closed.next_check_at_secs, None);
        assert_eq!(
            restarted
                .run_monitor_tick(due + SESSION_MISSING_GRACE_SECS + 15)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn monitor_closes_when_owning_session_exits_and_persists_across_daemon_restart() {
        let dir = crate::TempDir::new("vapord-monitors-restart");
        let state_path = dir.join("pool.json");
        let state = DaemonState::load_or_new(
            vapor_core::RoutingPolicy::default(),
            Some(state_path.clone()),
            None,
        )
        .unwrap();
        state.set_local_token("person-token".into());
        let tok = setup_session(&state, "vapor-persist", "claude:a", ProviderKind::Claude).await;
        let router = crate::http::router(state.clone());

        let create = serde_json::json!({
            "target": {"kind": "timer"},
            "interval_secs": 120,
            "label": "Release watch",
            "prompt": "Check release status."
        })
        .to_string();
        let (status, body) = call(&router, post_json("/v1/monitors", &create, &tok)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let mon: MonitorRecord = serde_json::from_str(&body).unwrap();
        drop(router);
        drop(state);

        // Simulate daemon restart on the same SQLite database.
        let restarted =
            DaemonState::load_or_new(vapor_core::RoutingPolicy::default(), Some(state_path), None)
                .unwrap();
        let loaded = restarted
            .vapor_store()
            .unwrap()
            .monitor_get(&mon.id)
            .unwrap()
            .expect("monitor survives daemon restart");
        assert_eq!(loaded.phase, MonitorPhase::Active);

        // Re-adopt on a different client after restart, then exit the session.
        let _ = setup_session(
            &restarted,
            "vapor-persist",
            "agy:b",
            ProviderKind::Antigravity,
        )
        .await;
        restarted.emit_event(PoolEvent::SessionEnded {
            session_id: SessionId("vapor-persist".into()),
            account_id: AccountId("agy:b".into()),
            provider: ProviderKind::Antigravity,
            cwd: "/work/project".into(),
            exit_code: 0,
            transcript_path: None,
            duration_secs: 5,
        });

        let closed = restarted
            .vapor_store()
            .unwrap()
            .monitor_get(&mon.id)
            .unwrap()
            .unwrap();
        assert_eq!(closed.phase, MonitorPhase::SessionClosed);
        assert_eq!(closed.next_check_at_secs, None);

        let due = loaded.next_check_at_secs.unwrap();
        assert_eq!(restarted.run_monitor_tick(due).await.unwrap(), 0);
    }

    #[test]
    fn a_github_attempt_must_identify_the_requested_run_and_attempt() {
        let raw = r#"{"id":77,"run_attempt":2,"status":"completed","conclusion":"failure"}"#;
        assert!(matches!(
            parse_run(raw, Some((77, 2))),
            GithubRunObservation::Poll { .. }
        ));
        for requested in [(78, 2), (77, 3)] {
            assert!(matches!(
                parse_run(raw, Some(requested)),
                GithubRunObservation::Error(_)
            ));
        }
        assert!(matches!(
            parse_run(
                r#"{"id":77,"status":"completed","conclusion":"success"}"#,
                Some((77, 2))
            ),
            GithubRunObservation::Error(_)
        ));
    }

    #[test]
    fn parses_github_run_json_payloads_and_rejects_malformed_output() {
        assert_eq!(
            parse_github_run_json(r#"{"status":"completed","conclusion":"success"}"#),
            GithubRunObservation::Poll {
                status: "completed".into(),
                conclusion: Some("success".into()),
            }
        );
        assert_eq!(
            parse_github_run_json(r#"{"status":"in_progress","conclusion":null}"#),
            GithubRunObservation::Poll {
                status: "in_progress".into(),
                conclusion: None,
            }
        );
        assert!(matches!(
            parse_github_run_json("not json"),
            GithubRunObservation::Error(_)
        ));
        assert!(matches!(
            parse_github_run_json(r#"{"conclusion":"success"}"#),
            GithubRunObservation::Error(_)
        ));
    }

    #[tokio::test]
    async fn completing_monitor_during_inflight_poll_leaves_zero_stale_wakes() {
        struct GatePoller {
            entered: Arc<tokio::sync::Notify>,
            release: Arc<tokio::sync::Notify>,
        }
        impl MonitorPoller for GatePoller {
            fn poll_github_run<'a>(
                &'a self,
                _host: &'a str,
                _repo: &'a str,
                _run_id: u64,
            ) -> PollFuture<'a> {
                let entered = Arc::clone(&self.entered);
                let release = Arc::clone(&self.release);
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    GithubRunObservation::Poll {
                        status: "completed".into(),
                        conclusion: Some("success".into()),
                    }
                })
            }
        }

        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("person-token".into());
        let tok = setup_session(&state, "vapor-race", "claude:a", ProviderKind::Claude).await;
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        state.set_monitor_poller(Arc::new(GatePoller {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        }));
        let router = crate::http::router(state.clone());

        let create = serde_json::json!({
            "target": {
                "kind": "github_run",
                "host": "",
                "repo": "vaportown/vapor",
                "run_id": 42u64,
                "url": "https://github.com/vaportown/vapor/actions/runs/42"
            },
            "interval_secs": 60,
            "label": "Race check",
            "prompt": "Should not wake after done."
        })
        .to_string();
        let (status, body) = call(&router, post_json("/v1/monitors", &create, &tok)).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let mon: MonitorRecord = serde_json::from_str(&body).unwrap();
        let due = mon.next_check_at_secs.unwrap();

        let entered_fut = entered.notified();
        let tick_state = state.clone();
        let tick_handle = tokio::spawn(async move { tick_state.run_monitor_tick(due).await });
        entered_fut.await;

        let (status, done_body) = call(
            &router,
            post_json(
                &format!("/v1/monitors/{}/done", mon.id),
                r#"{"note":"Finished manually"}"#,
                &tok,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{done_body}");

        release.notify_one();
        tick_handle.await.unwrap().unwrap();

        let stored = state
            .vapor_store()
            .unwrap()
            .monitor_get(&mon.id)
            .unwrap()
            .unwrap();
        assert_eq!(stored.phase, MonitorPhase::Completed);
        assert_eq!(stored.detail.as_deref(), Some("Finished manually"));
        assert!(
            state
                .claim_session_message("vapor-race", SessionDeliveryState::IdlePrompt, true)
                .unwrap()
                .is_none(),
            "stale poll completion must not enqueue a wake after monitor was completed"
        );
    }

    // [missions.turn]
    #[tokio::test(start_paused = true)]
    async fn queued_timer_counts_elapsed_time_in_earlier_polls() {
        // Time advances only in the fake poll. Four polls fill the batch.
        struct Poll;
        impl MonitorPoller for Poll {
            fn poll_github_run<'a>(&'a self, _: &'a str, _: &'a str, _: u64) -> PollFuture<'a> {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(19)).await;
                    GithubRunObservation::Poll {
                        status: "running".into(),
                        conclusion: None,
                    }
                })
            }
        }
        let state = DaemonState::new(Default::default(), None, None);
        state.set_local_token("test-only".into());
        let _ = setup_session(&state, "vapor-fixture", "codex:sample", ProviderKind::Codex).await;
        state.set_monitor_poller(Arc::new(Poll));
        let store = state.vapor_store().unwrap();
        for i in 0..6 {
            let timer = i == 4;
            let target = if timer {
                MonitorTarget::Timer
            } else {
                vapor_core::monitors::parse_github_run_target(&format!("example/test#{}", i + 1))
                    .unwrap()
            };
            let rec = MonitorRecord {
                id: format!("mon-{i}"),
                session_id: "vapor-fixture".into(),
                target,
                phase: MonitorPhase::Active,
                label: "Watch".into(),
                prompt: "Watch status".into(),
                key: None,
                interval_secs: 30,
                checks_fired: 0,
                max_checks: 1,
                created_at_secs: 70,
                updated_at_secs: 70,
                next_check_at_secs: Some(if i < 4 { 70 } else { 100 }),
                expires_at_secs: if timer { 110 } else { 200 },
                last_checked_at_secs: None,
                last_status: None,
                last_conclusion: None,
                last_error: None,
                consecutive_errors: 0,
                pending_message_id: None,
                detail: None,
            };
            store.monitor_insert(&rec, 16).unwrap();
        }
        let start = tokio::time::Instant::now();
        let processed = state.run_monitor_tick(100).await.unwrap();
        let m = store.monitor_get("mon-4").unwrap().unwrap();
        let late = 100 + start.elapsed().as_secs();
        let first = store.monitor_get("mon-0").unwrap().unwrap();
        assert_eq!(processed, 6);
        assert_eq!(first.last_checked_at_secs, Some(119));
        assert_eq!(late, 138);
        let queued = store.monitor_get("mon-5").unwrap().unwrap();
        assert_eq!(queued.last_checked_at_secs, Some(138));
        assert_eq!(queued.next_check_at_secs, Some(168));
        assert_eq!(m.updated_at_secs, 119);
        assert_eq!(m.phase, MonitorPhase::Expired);
        assert_eq!(m.checks_fired, 0);
        assert_eq!(
            m.pending_message_id.as_deref(),
            Some("monitor/mon-4/expired")
        );
        assert!(
            store
                .monitor_inbox_waiting("monitor/mon-4/expired")
                .unwrap()
        );
    }
}
