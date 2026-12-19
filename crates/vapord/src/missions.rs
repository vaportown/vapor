// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The installation that owns a Mission admits and reconciles its passes.
use crate::{DaemonState, http::PrivateJson};
mod capacity;
pub(crate) mod forum_wake;
mod live_fuel;
use crate::scoped_settings::Snapshot;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path as FsPath, PathBuf},
    time::Duration,
};
use vapor_proto::{DispatchRequest, ProviderKind, missions::*};
use vapor_providers::mission_receipts;
use vapor_store::{
    VaporStore,
    missions::{MeasuredFuel, StoredMissionRun},
};

type ApiError = (StatusCode, Json<Value>);
fn failure(code: StatusCode, msg: impl ToString) -> ApiError {
    (code, Json(json!({"error":msg.to_string()})))
}
fn store(state: &DaemonState) -> Result<VaporStore, ApiError> {
    state
        .vapor_store()
        .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))
}
fn conflict(e: String) -> ApiError {
    failure(StatusCode::CONFLICT, e)
}

// Summary consent is local to this installation. Never extend a relay read
// of a Mission to include derived text.
#[derive(Clone, Copy)]
struct LocalPreviews(bool);

pub(crate) fn routes(local: bool) -> Router<DaemonState> {
    let routes = Router::new()
        .route("/v1/missions", get(list))
        .route("/v1/missions/{id}", get(read))
        .route_layer(axum::Extension(LocalPreviews(local)))
        .route("/v1/fuel-pools/{id}", get(pool))
        .route("/v1/fuel-pools/commands", post(set_pool))
        .route("/v1/missions/commands", post(command))
        .route("/v1/missions/{id}/passes", get(passes));
    if local {
        routes
            .merge(crate::field_memory::pass_routes())
            .route("/v1/missions/runs/{id}/checkpoint", post(checkpoint))
            .route("/v1/missions/runs/{id}/context", post(context))
            .route("/v1/missions/runs/{id}/question", post(ask))
            .route(
                "/v1/missions/runs/{id}/forum-claim",
                post(forum_claim).layer(axum::extract::DefaultBodyLimit::max(20 * 1024)),
            )
            .route(
                "/v1/missions/runs/{id}/forum-claim-show",
                post(forum_claim_show).layer(axum::extract::DefaultBodyLimit::max(4096)),
            )
            .route("/v1/missions/runs/{id}/capacity", post(capacity::lease))
    } else {
        routes
    }
}

async fn pool(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<MissionFuelPool>, ApiError> {
    let db = store(&state)?;
    let host = state.host_id().0.clone();
    crate::blocking::run(move || db.mission_fuel_pool(&host, &id))
        .await
        .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .map_err(conflict)?
        .map(Json)
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Fuel pool not found"))
}

async fn set_pool(
    State(state): State<DaemonState>,
    PrivateJson(cmd): PrivateJson<MissionPoolCommand>,
) -> Result<Json<MissionFuelPool>, ApiError> {
    let db = store(&state)?;
    let host = state.host_id().0.clone();
    let pool = crate::blocking::run(move || {
        db.mission_set_fuel_pool(&host, &cmd, DaemonState::now_secs())
    })
    .await
    .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))?
    .map_err(conflict)?;
    state.mission_wake().notify_one();
    Ok(Json(pool))
}

#[derive(Deserialize)]
struct Page {
    after: Option<String>,
    limit: Option<usize>,
}

/// Read in small indexed batches. Large briefs and checkpoints must fit the
/// hosted WebSocket frame along with its envelope and any relay redaction.
fn bounded_page<T: serde::Serialize>(
    after: Option<String>,
    limit: usize,
    mut read: impl FnMut(Option<&str>, usize) -> Result<Vec<T>, String>,
    id: impl Fn(&T) -> &str,
) -> Result<(Vec<T>, Option<String>), ApiError> {
    if !(1..=256).contains(&limit) {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "Choose a page size from 1 to 256",
        ));
    }
    let mut rows = Vec::new();
    let mut cursor = after;
    let mut size = 0;
    loop {
        let take = 8.min(limit + 1 - rows.len());
        let batch = read(cursor.as_deref(), take).map_err(conflict)?;
        let complete = batch.len() < take;
        for row in batch {
            let bytes = serde_json::to_vec(&row)
                .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))?
                .len()
                + 1;
            if size + bytes > 720 * 1024 || rows.len() == limit {
                if rows.is_empty() {
                    return Err(failure(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "This record exceeds the Mission page limit",
                    ));
                }
                return Ok((rows, cursor));
            }
            size += bytes;
            cursor = Some(id(&row).to_owned());
            rows.push(row);
        }
        if complete {
            return Ok((rows, None));
        }
    }
}

async fn list(
    State(state): State<DaemonState>,
    axum::Extension(LocalPreviews(local)): axum::Extension<LocalPreviews>,
    Query(page): Query<Page>,
) -> Result<Json<MissionList>, ApiError> {
    let host = state.host_id().0.clone();
    let db = store(&state)?;
    let now = DaemonState::now_secs();
    crate::blocking::run(move || {
        let (missions, next_cursor) = bounded_page(
            page.after,
            page.limit.unwrap_or(64),
            |cursor, limit| {
                let mut batch = db.missions(&host, cursor, limit, now)?;
                // Omit previews before computing the remote page's byte budget.
                if !local {
                    for mission in &mut batch {
                        mission.last_summary = None;
                    }
                }
                Ok(batch)
            },
            |m| &m.id,
        )?;
        Ok(Json(MissionList {
            host,
            missions,
            next_cursor,
        }))
    })
    .await
    .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))?
}

fn pass_state(entry: &StoredMissionRun, home: &FsPath, rex_available: bool) -> &'static str {
    if !entry.launch_claimed {
        return if entry.actual_microfuel.is_some() {
            "cancelled_before_launch"
        } else if !rex_available {
            "waiting_for_rex"
        } else {
            "waiting_for_route_or_capacity"
        };
    }
    if entry.actual_microfuel.is_some() {
        return "measured";
    }
    if entry.estimated_settlement {
        return "estimated";
    }
    if entry.checkpoint.is_some() {
        return "checkpointed";
    }
    if mission_receipts::wrapper_claimed(home, &entry.run.id).unwrap_or(false) {
        return "running";
    }
    "awaiting_launch_confirmation"
}

async fn passes(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, ApiError> {
    let host = state.host_id().0.clone();
    let db = store(&state)?;
    let home = state.effective_home_dir();
    let data = crate::blocking::run(move || {
        let (passes, next_cursor) = bounded_page(
            page.after,
            page.limit.unwrap_or(16),
            |cursor, limit| {
                let runs = db.mission_passes(&host, &id, cursor, limit)?;
                let rex_available = !runs
                    .iter()
                    .any(|run| !run.launch_claimed && run.actual_microfuel.is_none())
                    || state.rex_available();
                let mut passes = Vec::with_capacity(runs.len());
                for entry in runs {
                    let run = &entry.run;
                    let routes = vapor_providers::mission_routing::run_routes(&home, &run.id)?;
                    passes.push(json!({
                        "id": run.id,
                        "mission_id": run.mission_id,
                        "started_at_secs": run.started_at_secs,
                        "state": pass_state(&entry,&home,rex_available),
                        "retry_at_secs": (entry.retry_at_secs>0).then_some(entry.retry_at_secs),
                        "reserved_microfuel": run.reserved_microfuel,
                        "work_class": entry.admission.pass_work_class(),
                        "project": entry.admission.brief.project,
                        "launch_claimed": entry.launch_claimed,
                        "checkpoint": entry.checkpoint,
                        "estimated_settlement": entry.estimated_settlement,
                        "actual_microfuel": entry.actual_microfuel,
                        "price_basis": entry.price_basis,
                        "checkpoint_reminder": mission_receipts::checkpoint_reminder_state(&home, &entry.run.id),
                        "routes": routes
                    }));
                }
                Ok(passes)
            },
            |p| p["id"].as_str().unwrap_or_default(),
        )?;
        Ok::<_, ApiError>(json!({"host":host,"passes":passes,"next_cursor":next_cursor}))
    })
    .await
    .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))??;
    Ok(Json(data))
}

async fn read(
    State(state): State<DaemonState>,
    axum::Extension(LocalPreviews(local)): axum::Extension<LocalPreviews>,
    Path(id): Path<String>,
) -> Result<Json<Mission>, ApiError> {
    store(&state)?
        .mission(&state.host_id().0, &id, DaemonState::now_secs())
        .map_err(conflict)?
        .map(|mut mission| {
            if !local {
                mission.last_summary = None;
            }
            Json(mission)
        })
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Mission not found on this host"))
}

#[derive(Deserialize)]
struct CommandOptions {
    #[serde(default)]
    reviewed_cwd: bool,
}

async fn command(
    State(state): State<DaemonState>,
    Query(options): Query<CommandOptions>,
    PrivateJson(cmd): PrivateJson<MissionCommand>,
) -> Result<Json<Mission>, ApiError> {
    if cmd.host != state.host_id().0 {
        return Err(failure(
            StatusCode::CONFLICT,
            "Mission targets a different host",
        ));
    }
    let db = store(&state)?;
    let host = &state.host_id().0;
    if let Some(saved) = db.mission_command_replay(host, &cmd).map_err(conflict)? {
        return Ok(Json(saved));
    }
    let resolved = async {
        let mut cwd = None;
        if let MissionAction::Create { brief } | MissionAction::Edit { brief } = &cmd.action {
            let path = verified_cwd(&state, brief)
                .await
                .map_err(|e| failure(StatusCode::BAD_REQUEST, e))?;
            let canonical = path
                .to_str()
                .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "Invalid project directory"))?;
            // Reviewed commands bind the path the person saw. Older clients can
            // submit a project alias and rely on the host to resolve it.
            if options.reviewed_cwd && canonical != brief.cwd {
                return Err(failure(
                    StatusCode::PRECONDITION_FAILED,
                    "The Mission project directory changed.",
                ));
            }
            cwd = Some(canonical.to_owned());
        }
        if let MissionAction::Create { brief } = &cmd.action
            && let Some(source) = &brief.source_task_id
        {
            let task = db
                .get_task(source)
                .map_err(conflict)?
                .or_else(|| state.get_task(source))
                .ok_or_else(|| {
                    failure(
                        StatusCode::BAD_REQUEST,
                        "Select an existing project session",
                    )
                })?;
            if task.host_id.as_ref().is_some_and(|h| h != state.host_id())
                || task.project != brief.project
                || std::fs::canonicalize(&task.cwd).ok().as_deref()
                    != cwd.as_deref().map(FsPath::new)
            {
                return Err(failure(
                    StatusCode::BAD_REQUEST,
                    "The session belongs to a different project or host",
                ));
            }
        }
        Ok(cwd)
    }
    .await;
    let cwd = match resolved {
        Ok(cwd) => cwd,
        Err(err) => {
            return db
                .mission_command_replay(host, &cmd)
                .map_err(conflict)?
                .map(Json)
                .ok_or(err);
        }
    };
    let record = db
        .mission_command_with_cwd(host, &cmd, cwd.as_deref(), DaemonState::now_secs())
        .map_err(conflict)?;
    state.mission_wake().notify_one();
    Ok(Json(record))
}

// A stored pass may outlive the Rex session that introduced this project.
fn admitted_directory(brief: &MissionBrief) -> Result<PathBuf, String> {
    let path = FsPath::new(&brief.cwd);
    let verified = path
        .canonicalize()
        .map_err(|_| "The Mission project is unavailable.")?;
    if verified != path || !verified.is_dir() {
        return Err("The Mission project directory changed.".into());
    }
    Ok(verified)
}

async fn verified_cwd(state: &DaemonState, brief: &MissionBrief) -> Result<PathBuf, String> {
    crate::routing_preview::project_directory(state, &brief.project, &brief.cwd).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointBody {
    capability: String,
    checkpoint: MissionCheckpoint,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextBody {
    capability: String,
    pid: u32,
}

pub(crate) fn authorize(
    state: &DaemonState,
    id: &str,
    token: &str,
) -> Result<StoredMissionRun, ApiError> {
    let local = mission_receipts::capability(&state.effective_home_dir(), id)
        .map_err(|_| failure(StatusCode::FORBIDDEN, "invalid Mission pass capability"))?;
    if !crate::http::constant_time_eq(local.as_bytes(), token.as_bytes()) {
        return Err(failure(
            StatusCode::FORBIDDEN,
            "invalid Mission pass capability",
        ));
    }
    store(state)?
        .mission_run(&state.host_id().0, id)
        .map_err(conflict)?
        .filter(|r| r.launch_claimed)
        .ok_or_else(|| failure(StatusCode::CONFLICT, "Mission pass has no launch claim"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ask {
    capability: String,
    question: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForumClaimBody {
    capability: String,
    command: vapor_proto::forum_claim::ClaimCommand,
}

async fn forum_claim(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    PrivateJson(body): PrivateJson<ForumClaimBody>,
) -> Result<Json<vapor_proto::forum_claim::ClaimReceipt>, ApiError> {
    authorize(&state, &id, &body.capability)?;
    crate::forum_claims::apply(state, Some(id), body.command)
        .await
        .map(Json)
        .map_err(|(status, message)| failure(status, message))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForumClaimLookup {
    capability: String,
    lookup: vapor_proto::forum_claim::ClaimLookup,
}

async fn forum_claim_show(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    PrivateJson(body): PrivateJson<ForumClaimLookup>,
) -> Result<Json<vapor_proto::forum_claim::ClaimView>, ApiError> {
    authorize(&state, &id, &body.capability)?;
    crate::forum_claims::read(state, Some(id), body.lookup)
        .await
        .map(Json)
        .map_err(|(status, message)| failure(status, message))
}

async fn ask(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    PrivateJson(body): PrivateJson<Ask>,
) -> Result<Json<vapor_proto::ForumQuestion>, ApiError> {
    authorize(&state, &id, &body.capability)?;
    let question = store(&state)?
        .mission_ask_question(
            &state.host_id().0,
            &id,
            &body.question,
            DaemonState::now_secs(),
        )
        .map_err(conflict)?;
    state.sync_wake().notify_one();
    Ok(Json(question))
}

async fn checkpoint(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    PrivateJson(body): PrivateJson<CheckpointBody>,
) -> Result<Json<Mission>, ApiError> {
    if id != body.checkpoint.run_id {
        return Err(failure(StatusCode::BAD_REQUEST, "Mission pass IDs differ"));
    }
    authorize(&state, &id, &body.capability)?;
    let host = state.host_id().0.clone();
    let db = store(&state)?;
    let home = state.effective_home_dir();
    let record = crate::blocking::run(move || {
        let claude_only = body.checkpoint.summary.is_some()
            && vapor_providers::mission_routing::run_routes(&home, &body.checkpoint.run_id)
                .is_ok_and(|routes| {
                    !routes.is_empty() && routes.iter().all(|r| r.provider == ProviderKind::Claude)
                });
        db.mission_checkpoint_from_pass(
            &host,
            &body.checkpoint,
            claude_only,
            DaemonState::now_secs(),
        )
    })
    .await
    .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))?
    .map_err(conflict)?;
    mission_receipts::mark_checkpoint(&state.effective_home_dir(), &id)
        .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    state.mission_wake().notify_one();
    Ok(Json(record))
}

#[derive(Deserialize)]
struct ContextSupport {
    private_mailbox: Option<String>,
}

async fn context(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Query(support): Query<ContextSupport>,
    PrivateJson(body): PrivateJson<ContextBody>,
) -> Result<Json<MissionLaunchContext>, ApiError> {
    crate::blocking::run(move || {
        let run = authorize(&state, &id, &body.capability)?;
        if run.checkpoint.is_some() || run.estimated_settlement {
            return Err(failure(
                StatusCode::CONFLICT,
                "this Mission pass already checkpointed",
            ));
        }
        if vapor_os::process::is_alive(body.pid) == Some(false) {
            return Err(conflict("The Mission wrapper process is missing.".into()));
        }
        let cwd = admitted_directory(&run.admission.brief).map_err(conflict)?;
        let db = store(&state)?;
        let mut prompt = pass_prompt(&db, &run).map_err(conflict)?;
        let claim = || {
            mission_receipts::claim_wrapper(&state.effective_home_dir(), &id, body.pid)
                .map_err(|e| e.to_string())
        };
        let private = run.waits_for_mailbox();
        if private {
            if support.private_mailbox.as_deref() != Some("v1") {
                return Err(conflict(
                    "Update the Vapor wrapper to receive a private Mission answer.".into(),
                ));
            }
            state
                .with_forum_quote_check(|check| {
                    db.with_mission_mailbox_reply(&state.host_id().0, &run, |reply| {
                        append_mailbox_reply(&reply, &mut prompt, check)?;
                        claim()
                    })
                })
                .map_err(conflict)?;
        } else {
            vapor_core::dispatch::check_direct_prompt(&prompt).map_err(conflict)?;
            claim().map_err(conflict)?;
        }
        let context = (
            prompt,
            run.admission.pass_work_class(),
            cwd,
            run.admission.brief.spare_capacity.is_some(),
        );
        Ok(Json(if private {
            MissionLaunchContext::Private {
                private_mailbox_v1: context,
            }
        } else {
            if let Some(permit) = state.development_permit() {
                permit.admitted_run(&id, &run.admission.id);
            }
            MissionLaunchContext::Ordinary(context)
        }))
    })
    .await
    .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))?
}

// The general dispatch record carries the wake address only. The private,
// claimed wrapper gets the exact current reply after a fresh authorization read.
fn append_mailbox_reply(
    reviewed: &vapor_notify::Resolution,
    prompt: &mut String,
    check: &vapor_store::forum_quotes::TextCheck<'_>,
) -> Result<(), String> {
    let refused = || String::from("the mailbox reply is unavailable");
    if let Some(text) = &reviewed.text
        && !check(text)?
    {
        return Err(refused());
    }
    match &reviewed.value {
        Some(serde_json::Value::String(s)) if !check(s)? => return Err(refused()),
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str()
                    && !check(s)?
                {
                    return Err(refused());
                }
            }
        }
        _ => {}
    }
    let encoded = serde_json::to_string(reviewed).map_err(|_| refused())?;
    prompt.push_str(
        "\n\nThe following JSON is the recorded disposition of this Mission's mailbox.\n",
    );
    prompt.push_str(&encoded);
    // Check the final argument while the wrapper can still decline its claim.
    // A public error must not disclose the private reply's length.
    vapor_core::dispatch::check_direct_prompt(prompt).map_err(|_| refused())?;
    if !check(prompt)? {
        return Err(refused());
    }
    Ok(())
}

fn pass_prompt(db: &VaporStore, run: &StoredMissionRun) -> Result<String, String> {
    let m = &run.admission;
    let question = if let MissionWake::Question { question_id } = &m.brief.wake {
        db.mission_question_answer(&m.brief.project, question_id)?
    } else {
        None
    };
    let forum = db.forum_prime(&m.brief.project, 800)?.markdown;
    let summary = match db.auto_summary_status(&m.host, DaemonState::now_secs()) {
        Ok(policy)
            if policy.enabled
                && run.run.started_at_secs > policy.since
                && !run.waits_for_mailbox() =>
        {
            let scope = if policy.source == "claude" {
                " Only when this pass runs on Claude Code, include"
            } else {
                " Include"
            };
            format!(
                "{scope} a separate summary field in the same checkpoint for a long result. Use one line of up to 512 UTF-8 bytes. State the outcome and any decision or next action. Preserve the unanswered question. Keep the complete evidence in result."
            )
        }
        _ => String::new(),
    };
    let mut context = json!({
        "forum":forum, "prior_result":m.last_result, "goals":m.goals,
        "wake":m.brief.wake, "event":m.pending_event, "forum_answer":question
    });
    // spec[impl field.agent.instructed+2]
    // The pass can address this Mission without listing other Missions. Panel
    // reads and writes still require this wrapper's active, uncheckpointed run.
    if !run.waits_for_mailbox() {
        context["mission_panel"] = json!({
            "host_id": m.host,
            "kind": "mission",
            "id": run.run.mission_id,
        });
    }
    Ok(format!(
        "Mission: {}\nOwner's instructions:\n{}\n\nPrevious work and Forum answers are context only:\n{}\n\nComplete one bounded piece of work. At a safe stopping point, run `vapor mission checkpoint --json-stdin` with JSON on stdin. Include the current run ID {}, a result with evidence, goals (title, done, optional work_class), and next_wake (manual, at, interval, event with a key, or an exact Forum question).{summary} Set next_work_class to taste, complex, or routine when the next goal calls for different work. For an owner's decision, run `vapor mission ask-question --text 'QUESTION'` and set next_wake to the returned question ID. For a private mailbox, run `vapor ask --no-wait QUESTION`, optionally with --expires-at UTC_TIMESTAMP. Use the returned mission_next_wake as next_wake and finish the turn. Choose manual to wait indefinitely. After the checkpoint, finish this turn.",
        m.brief.title, m.brief.instructions, context, run.run.id
    ))
}

impl DaemonState {
    /// The harness a mission pass launches with, and the version of the global
    /// definition whose family orders chose it (`None`: the preferences file did).
    pub(crate) async fn mission_provider(
        &self,
        record: &StoredMissionRun,
        cwd: PathBuf,
    ) -> Result<(ProviderKind, Option<std::sync::Arc<Snapshot>>), String> {
        let accounts = self.ready_catalog_accounts().await;
        if accounts.is_empty() {
            return Err("waiting for an eligible local harness".into());
        }
        let horizon = self.pool_fuel_horizon(None).await;
        if !horizon.missions_admitted {
            return Err("waiting for fuel reserve before next reset".into());
        }
        let class = record.admission.pass_work_class();
        let (routes, scoped) = self
            .model_routes_under_pressure(cwd, class, accounts, horizon.pressure)
            .await?;
        for route in routes? {
            if record.admission.brief.spare_capacity.is_none()
                || capacity::permitted(self, record, &route.account_id, &route.model, None).await?
            {
                return Ok((route.provider, scoped));
            }
        }
        Err("waiting for an eligible model and available fuel".into())
    }

    pub(crate) async fn launch_mission(
        &self,
        db: &VaporStore,
        record: &StoredMissionRun,
    ) -> Result<(), String> {
        let brief = &record.admission.brief;
        let cwd = admitted_directory(brief)?;
        let (provider, scoped) = self.mission_provider(record, cwd).await?;
        self.launch_resolved_mission(db, record, provider, scoped.as_deref())
            .await
    }

    /// Launches a pass on `provider`. `scoped` is the version of the global definition
    /// the provider's model route read, which the session record names.
    async fn launch_resolved_mission(
        &self,
        db: &VaporStore,
        record: &StoredMissionRun,
        provider: ProviderKind,
        scoped: Option<&Snapshot>,
    ) -> Result<(), String> {
        let brief = &record.admission.brief;
        let req = DispatchRequest {
            host_id: Some(self.host_id().clone()),
            prompt: pass_prompt(db, record)?,
            project: Some(brief.project.clone()),
            cwd: Some(brief.cwd.clone()),
            provider: Some(provider),
        };
        mission_receipts::prepare(&self.effective_home_dir(), &record.run.id)
            .map_err(|e| e.to_string())?;
        self.dispatch_with_run(
            req,
            Some((&record.run, record.admission.pass_work_class(), scoped)),
        )
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    async fn reconcile_mission(
        &self,
        db: &VaporStore,
        r: &StoredMissionRun,
        now: u64,
    ) -> Result<(), String> {
        if !r.launch_claimed {
            return self.launch_mission(db, r).await;
        }
        let home = self.effective_home_dir();
        if !r.estimated_settlement {
            use mission_receipts::WrapperState;
            let checkpointed = r.checkpoint.is_some();
            let root = home.clone();
            let id = r.run.id.clone();
            let wrapper = crate::blocking::run(move || {
                if checkpointed {
                    mission_receipts::mark_checkpoint(&root, &id)?;
                }
                mission_receipts::reconcile_wrapper(&root, &id)
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
            match wrapper {
                WrapperState::Finished => {}
                WrapperState::InFlight => return Ok(()),
                WrapperState::Unclaimed => {
                    // A saved checkpoint rules out a refund. Without a wrapper
                    // record, it cannot establish that the process exited.
                    if !checkpointed {
                        self.recover_unclaimed_launch(db, &r.run, now).await?;
                    }
                    return Ok(());
                }
            }
        }
        self.settle_mission(db, r, now, measured(&home, &r.run))
            .await
    }

    // spec[impl mission.supervision.unknown-no-restart]
    async fn recover_unclaimed_launch(
        &self,
        db: &VaporStore,
        pass: &MissionRun,
        now: u64,
    ) -> Result<(), String> {
        let exited = self.mission_process_exited(&pass.id).await;
        let home = self.effective_home_dir();
        let db = db.clone();
        let host = self.host_id().0.clone();
        let pass = pass.clone();
        crate::blocking::run(move || {
            // Allow two minutes from dispatch, which can be later than reservation.
            if !exited {
                let claimed_at = db
                    .get_task(&pass.id)?
                    .map_or(pass.started_at_secs, |t| t.created_at_secs);
                if now.saturating_sub(claimed_at.max(pass.started_at_secs)) < 120 {
                    return Ok(());
                }
            }
            // A wrapper can win /context during the Rex query. Only the winner
            // of the durable fence may refund. A lost race leaves the pass open.
            if mission_receipts::fence_unstarted_wrapper(&home, &pass.id)
                .map_err(|e| e.to_string())?
            {
                db.mission_refund_fenced_launch(&host, &pass, now)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())?
    }

    async fn settle_mission(
        &self,
        db: &VaporStore,
        r: &StoredMissionRun,
        now: u64,
        receipt: impl Future<Output = Option<MeasuredFuel>>,
    ) -> Result<(), String> {
        let host = &self.host_id().0;
        // Capture the opt-in period before polling the receipt. The charge
        // itself is independent of whether observations are enabled.
        let observation = if r.actual_microfuel.is_none() && !r.waits_for_mailbox() {
            self.begin_observation().await
        } else {
            None
        };
        let actual = receipt.await;
        let charge = actual.as_ref().map(MeasuredFuel::amount);
        let host = host.clone();
        let db = db.clone();
        let run = r.clone();
        // A newly priced pass may reconcile several holds and intervening
        // owner grants. Keep its database transaction off the async executor.
        crate::blocking::run(move || {
            if run.checkpoint.is_none() {
                let checkpoint = MissionCheckpoint {
                    run_id: run.run.id.clone(),
                    result: "The session exited before recording its checkpoint. Review the session before waking this Mission.".into(),
                    summary: None,
                    goals: run.admission.goals.clone(),
                    next_work_class: None,
                    next_wake: MissionWake::Manual,
                };
                db.mission_checkpoint(&host,&checkpoint,now)?;
            }
            if !run.estimated_settlement || actual.is_some() {
                db.mission_settle_receipt(&host, &run.run.id, actual, now)?;
            }
            if let (Some(microfuel), Some(permit)) = (charge, observation) {
                use vapor_store::local_health::{Purpose, Sample, Scope};
                permit.record(
                    Scope {
                        session: Some(&run.run.id),
                        mission: Some(&run.run.mission_id),
                        ..Scope::default()
                    },
                    Sample::Fuel {
                        purpose: Purpose::User,
                        microfuel,
                    },
                    Some(&format!("run/{}", run.run.id)),
                );
            }
            Ok::<_,String>(())
        }).await.map_err(|err|err.to_string())??;
        Ok(())
    }

    pub fn spawn_mission_supervisor(&self) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        crate::spawn_background(async move {
            // Answers the log lacks are recorded before the first tick reads it.
            match state.reconcile_forum_wakes(DaemonState::now_secs().saturating_mul(1000)) {
                Ok(0) => {}
                Ok(n) => eprintln!("vapord: recorded {n} Forum answers the event log lacked"),
                Err(error) => eprintln!("vapord: cannot reconcile Forum answers: {error}"),
            }
            // A slow price lookup must not hold up admissions or recovery.
            tokio::join!(live_fuel::watch(&state), state.schedule_missions());
        })
    }

    async fn schedule_missions(&self) {
        loop {
            let now = DaemonState::now_secs();
            let delay = match self.mission_tick(now).await {
                Ok(delay) => delay,
                Err(error) => {
                    eprintln!("vapord: cannot reconcile Missions: {error}");
                    60
                }
            };
            tokio::select! {_ = tokio::time::sleep(Duration::from_secs(delay)) => {}, _ = self.mission_wake().notified()=>{}}
        }
    }

    async fn mission_tick(&self, now: u64) -> Result<u64, String> {
        use futures_util::{StreamExt, stream};
        let db = self.vapor_store().map_err(|e| e.to_string())?;
        let host = &self.host_id().0;
        // With forum.wake_by_event on, answers in the log set their Missions due first.
        if let Err(error) = self.forum_wakes(&db, now.saturating_mul(1000)) {
            eprintln!("vapord: cannot read Forum answers from the event log: {error}");
        }
        for _ in 0..8 {
            if db.mission_admit(host, now)?.is_none() {
                break;
            }
        }
        let due = db.mission_due_recoveries(host, now, 8)?;
        // Bound provider probes and Python workers independently of history size.
        let mut jobs = stream::iter(due)
            .map(|run| {
                let db = db.clone();
                async move {
                    recover_with_backoff(
                        &db,
                        host,
                        &run,
                        now,
                        self.reconcile_mission(&db, &run, now),
                    )
                    .await
                }
            })
            .buffer_unordered(2);
        while let Some(result) = jobs.next().await {
            if let Err(error) = result {
                eprintln!("vapord: Mission pass pending: {error}");
            }
        }
        // A sync helper can release a local answer without sharing this
        // process's Notify. Only hosts with a parked question need to poll.
        let limit = if db.mission_waiting_for_answer(host)? {
            5
        } else {
            3600
        };
        Ok(
            [db.mission_next_due(host)?, db.mission_next_recovery(host)?]
                .into_iter()
                .flatten()
                .min()
                .map_or(limit, |due| due.saturating_sub(now).clamp(1, limit)),
        )
    }
}

async fn recover_with_backoff(
    db: &VaporStore,
    host: &str,
    run: &StoredMissionRun,
    now: u64,
    reconcile: impl Future<Output = Result<(), String>>,
) -> Result<(), String> {
    let backoff = if run.estimated_settlement {
        (300u64, 86400u64)
    } else if run.launch_claimed {
        (15, 60)
    } else {
        (30, 1800)
    };
    let delay = backoff
        .0
        .saturating_mul(1u64 << run.retry_count.min(12))
        .min(backoff.1);
    // Set the retry before the first receipt read. A concurrent SessionEnded
    // resets even a first attempt (retry_count zero) and must stay due.
    db.mission_defer_recovery(host, run, now.saturating_add(delay))?;
    reconcile.await
}

async fn measured(home: &FsPath, run: &MissionRun) -> Option<MeasuredFuel> {
    let segments = mission_receipts::sources(home, &run.id).ok()??;
    let mut sources = Vec::with_capacity(segments.len());
    for (lease, source) in segments {
        let _ = vapor_providers::mission_routing::observe_route(home, &run.id, lease, &source);
        sources.push(source);
    }
    price(run, &sources, Reading::Final).await
}

#[derive(Clone, Copy, PartialEq)]
enum Reading {
    Live,
    Final,
}

async fn price(
    run: &MissionRun,
    sources: &[mission_receipts::Source],
    reading: Reading,
) -> Option<MeasuredFuel> {
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let executable = crate::trail::executable()?;
    let bytes =
        serde_json::to_vec(&json!({"started_at_secs":run.started_at_secs,"sources":sources}))
            .ok()?;
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut command = tokio::process::Command::new(executable);
        command.arg("mission-receipt");
        if reading == Reading::Live {
            command.arg("--live");
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut stdin = child.stdin.take()?;
        stdin.write_all(&bytes).await.ok()?;
        drop(stdin);
        let mut result = Vec::new();
        child
            .stdout
            .take()?
            .take(4097)
            .read_to_end(&mut result)
            .await
            .ok()?;
        if result.len() > 4096 || !child.wait().await.ok()?.success() {
            return None;
        }
        match reading {
            Reading::Live => parse_reading(&result, Reading::Live),
            Reading::Final => measured_receipt(&result),
        }
    })
    .await
    .ok()?
}

fn measured_receipt(bytes: &[u8]) -> Option<MeasuredFuel> {
    parse_reading(bytes, Reading::Final)
}

fn parse_reading(bytes: &[u8], reading: Reading) -> Option<MeasuredFuel> {
    // The two commands return disjoint objects. Decode fields directly so
    // a duplicate amount cannot replace an earlier one before validation.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Observation {
        observed_microfuel: i64,
        basis: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Receipt {
        microfuel: i64,
        basis: Option<String>,
    }
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    let (amount, basis) = match reading {
        Reading::Live => {
            let value: Observation = serde_json::from_slice(bytes).ok()?;
            (value.observed_microfuel, Some(value.basis))
        }
        Reading::Final => {
            let value: Receipt = serde_json::from_slice(bytes).ok()?;
            (value.microfuel, value.basis)
        }
    };
    if amount <= 0 {
        return None;
    }
    MeasuredFuel::new(amount, basis).ok()
}

#[cfg(test)]
mod tests {
    mod mailbox;
    mod recovery;
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use vapor_core::RoutingPolicy;

    // spec[verify mission.fuel.stop]
    #[test]
    fn an_ambiguous_receipt_cannot_stop_a_pass_or_settle_it() {
        let live = br#"{"observed_microfuel":1,"observed_microfuel":900,"basis":"live/v1"}"#;
        let final_receipt = br#"{"microfuel":900,"microfuel":1,"basis":"final/v1"}"#;
        assert_eq!(parse_reading(live, Reading::Live), None);
        assert_eq!(measured_receipt(final_receipt), None);
        for invalid in [
            &br#"[900,"live/v1"]"#[..],
            br#"{"microfuel":1,"basis":"one","basis":"two"}"#,
            br#"{"observed_microfuel":1,"basis":"live/v1""#,
        ] {
            assert_eq!(parse_reading(invalid, Reading::Live), None);
            assert_eq!(measured_receipt(invalid), None);
        }
    }

    // spec[verify mission.fuel.stop]
    #[test]
    fn an_observation_cannot_settle_a_mission_even_with_a_second_amount() {
        let read = |v| parse_reading(&serde_json::to_vec(&v).unwrap(), Reading::Live);
        assert_eq!(
            read(json!({"observed_microfuel":123,"basis":"live/v1"})),
            MeasuredFuel::new(123, Some("live/v1".into())).ok()
        );
        assert_eq!(read(json!({"observed_microfuel":123})), None);
        assert_eq!(
            read(json!({"observed_microfuel":123,"microfuel":123,"basis":"live/v1"})),
            None
        );
        assert_eq!(
            read(json!({"observed_microfuel":123,"reason":"unpriced_call","basis":"live/v1"})),
            None
        );
        assert_eq!(read(json!({"microfuel":123,"basis":"live/v1"})), None);
        for sample in [
            json!({"observed_microfuel":123,"basis":"live/v1"}),
            json!({"observed_microfuel":123,"microfuel":123,"basis":"live/v1"}),
            json!({"observed_microfuel":null,"microfuel":123,"basis":"live/v1"}),
        ] {
            assert_eq!(
                measured_receipt(&serde_json::to_vec(&sample).unwrap()),
                None
            );
        }
    }

    #[test]
    fn only_complete_mission_receipts_name_a_charge_and_its_catalog() {
        let basis = "models.dev/2026-12-06/standard-text-v1";
        assert_eq!(
            measured_receipt(br#"{"microfuel":123}"#),
            MeasuredFuel::new(123, None).ok()
        );
        assert_eq!(
            measured_receipt(&serde_json::to_vec(&json!({"microfuel":123,"basis":basis})).unwrap()),
            MeasuredFuel::new(123, Some(basis.into())).ok()
        );
        for receipt in [
            json!({"microfuel":null,"reason":"unpriced_call"}),
            json!({"microfuel":123,"basis":basis,"reason":"incomplete_source"}),
            json!({"microfuel":0,"basis":basis}),
            json!({"microfuel":-1,"basis":basis}),
            json!({"microfuel":123,"basis":["invalid"]}),
            json!({"microfuel":123,"basis":"bad\nname"}),
            json!({"microfuel":123,"basis":""}),
        ] {
            assert_eq!(
                measured_receipt(&serde_json::to_vec(&receipt).unwrap()),
                None
            );
        }
    }

    async fn post(
        app: axum::Router,
        path: &str,
        body: Value,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut req = Request::post(path).header("content-type", "application/json");
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let response = app
            .oneshot(
                req.body(Body::from(serde_json::to_vec(&body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let data = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&data).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn mission_exit_during_recovery_remains_due() {
        let host = "test-host";
        let db = VaporStore::open_in_memory(host).unwrap();
        let cmd = serde_json::from_value(json!({
            "host":host,"mission_id":"sample","request_id":"new","expected_revision":0,
            "action":{"kind":"create","brief":{"title":"Review","project":"sample","cwd":"/work",
                "instructions":"Check both drafts","work_class":"routine","daily_microfuel":0,
                "capacity_microfuel":100,"estimate_microfuel":20,"wake":{"kind":"at","at_secs":100}}}
        })).unwrap();
        db.mission_command(host, &cmd, 100).unwrap();
        let id = db.mission_admit(host, 100).unwrap().unwrap().id;
        assert!(db.mission_claim_launch(host, &id).unwrap());
        let run = db
            .mission_due_recoveries(host, 100, 1)
            .unwrap()
            .pop()
            .unwrap();
        // The wrapper finishes between the receipt read and a slow Rex reply.
        recover_with_backoff(&db, host, &run, 100, async {
            db.mission_retry_run(host, &id)
        })
        .await
        .unwrap();
        assert_eq!(db.mission_next_recovery(host).unwrap(), Some(0));
        let due = db
            .mission_due_recoveries(host, 100, 1)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(due.retry_count, 0);
        assert!(!due.estimated_settlement);
        recover_with_backoff(&db, host, &due, 100, async { Ok(()) })
            .await
            .unwrap();
        assert_eq!(db.mission_next_recovery(host).unwrap(), Some(115));
    }

    #[tokio::test]
    async fn mission_previews_are_local_to_the_host_that_enabled_them() {
        let home = tempfile::tempdir().unwrap();
        let project = home.path().canonicalize().unwrap();
        let state =
            DaemonState::new(RoutingPolicy::default(), None, None).with_home_dir(project.clone());
        let host = &state.host_id().0;
        let db = state.vapor_store().unwrap();
        let cmd = serde_json::from_value(json!({
            "host":host,"mission_id":"sample","request_id":"new","expected_revision":0,
            "action":{"kind":"create","brief":{"title":"Review","project":"sample","cwd":project,
                "instructions":"Check both drafts","work_class":"routine","daily_microfuel":0,
                "capacity_microfuel":100,"estimate_microfuel":20,"wake":{"kind":"at","at_secs":100}}}
        })).unwrap();
        db.set_auto_summary(host, "all", 20, 1, 99).unwrap();
        db.mission_command(host, &cmd, 100).unwrap();
        let run = db.mission_admit(host, 100).unwrap().unwrap();
        assert!(db.mission_claim_launch(host, &run.id).unwrap());
        let checkpoint = serde_json::from_value(json!({
            "run_id":run.id,"result":"Reviewed both drafts. They are ready.",
            "summary":"Both ready.","goals":[],"next_wake":{"kind":"manual"}
        }))
        .unwrap();
        db.mission_checkpoint(host, &checkpoint, 101).unwrap();
        for (local, app) in [
            (true, crate::http::router(state.clone())),
            (false, crate::http::relay_router(state.clone())),
        ] {
            for (path, pointer) in [("/v1/missions", "/missions/0"), ("/v1/missions/sample", "")] {
                let response = app
                    .clone()
                    .oneshot(Request::get(path).body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                let row = body.pointer(pointer).unwrap();
                assert_eq!(row["last_result"], checkpoint.result);
                assert_eq!(
                    row.get("last_summary"),
                    local.then(|| json!("Both ready.")).as_ref()
                );
            }
        }
    }

    #[test]
    fn mission_page_cursor_survives_a_byte_cut_before_the_item_limit() {
        let records = (0..9)
            .map(|i| (i.to_string(), "long text ".repeat(15000)))
            .collect::<Vec<_>>();
        let page = |after| {
            bounded_page(
                after,
                8,
                |cursor, qty| {
                    Ok(records
                        .iter()
                        .filter(|r| cursor.is_none_or(|id| r.0.as_str() > id))
                        .take(qty)
                        .cloned()
                        .collect())
                },
                |r| &r.0,
            )
        };
        let (first, next) = page(None).unwrap();
        assert!(first.len() < 8);
        assert_eq!(next.as_deref(), first.last().map(|r| r.0.as_str()));
        let mut all = first;
        let mut cursor = next;
        while cursor.is_some() {
            let (more, next) = page(cursor).unwrap();
            assert!(!more.is_empty());
            all.extend(more);
            cursor = next;
        }
        assert_eq!(all, records);
    }

    #[tokio::test]
    async fn reviewed_create_rejects_a_redirected_folder_but_replays_a_committed_request() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("src").join("sample");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let project = project.canonicalize().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(temp.path().to_owned());
        let host = state.host_id().0.clone();
        let app = crate::http::router(state);
        let brief = json!({"title":"Test","project":"sample","cwd":project,"instructions":"Check the directory",
            "work_class":"taste","daily_microfuel":100,"capacity_microfuel":150,"estimate_microfuel":40,"wake":{"kind":"manual"}});
        let cmd = json!({"host":host,"mission_id":"docs","request_id":"checked","expected_revision":0,"action":{"kind":"create","brief":brief}});
        let url = "/v1/missions/commands?reviewed_cwd=true";
        let moved = temp.path().join("moved");
        std::fs::rename(&project, &moved).unwrap();
        if let Err(error) = vapor_os::update::symlink(&moved, &project) {
            assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
            return;
        }
        assert_eq!(post(app.clone(), url, cmd.clone(), None).await.0, 412);
        std::fs::remove_file(&project).unwrap();
        std::fs::rename(&moved, &project).unwrap();
        let (status, saved) = post(app.clone(), url, cmd.clone(), None).await;
        assert_eq!(status, 200);
        assert_eq!(saved["brief"]["cwd"], json!(project));
        std::fs::rename(&project, &moved).unwrap();
        vapor_os::update::symlink(&moved, &project).unwrap();
        assert_eq!(post(app, url, cmd, None).await, (StatusCode::OK, saved));
    }

    #[tokio::test]
    async fn lost_create_reply_survives_a_missing_source_directory() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("src").join("sample");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(temp.path().to_owned());
        let host = state.host_id().0.clone();
        let app = crate::http::router(state);
        let brief = json!({"title":"Test","project":"sample","cwd":project,"instructions":"Keep the guide usable",
            "work_class":"taste","daily_microfuel":100,"capacity_microfuel":150,"estimate_microfuel":40,"wake":{"kind":"manual"}});
        let mut cmd = json!({"host":host,"mission_id":"docs","request_id":"retry","expected_revision":0,"action":{"kind":"create","brief":brief}});
        let (status, created) = post(app.clone(), "/v1/missions/commands", cmd.clone(), None).await;
        assert_eq!(status, 200);
        std::fs::rename(&project, temp.path().join("moved")).unwrap();
        let (status, saved) = post(app.clone(), "/v1/missions/commands", cmd.clone(), None).await;
        assert_eq!(status, 200);
        assert_eq!(created, saved);
        cmd["action"]["brief"]["title"] = json!("Changed");
        assert_eq!(post(app, "/v1/missions/commands", cmd, None).await.0, 409);
    }

    #[test]
    fn an_unstarted_fence_and_wrapper_can_never_both_win() {
        let home = tempfile::tempdir().unwrap();
        for n in 0..8 {
            let run = format!("mission-{n:032x}");
            mission_receipts::prepare(home.path(), &run).unwrap();
            let start = std::sync::Barrier::new(2);
            let (fenced, claimed) = std::thread::scope(|scope| {
                let racer = scope.spawn(|| {
                    start.wait();
                    mission_receipts::claim_wrapper(home.path(), &run, 42).is_ok()
                });
                start.wait();
                (
                    mission_receipts::fence_unstarted_wrapper(home.path(), &run).unwrap(),
                    racer.join().unwrap(),
                )
            });
            assert_ne!(fenced, claimed);
            assert_eq!(
                mission_receipts::fence_unstarted_wrapper(home.path(), &run).unwrap(),
                fenced
            );
            assert_eq!(
                mission_receipts::wrapper_claimed(home.path(), &run).unwrap(),
                claimed
            );
        }
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts a mock Rex script (scripts/long-tests.sh)"]
    async fn lost_launch_claim_refunds_once_and_fences_a_late_wrapper() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().join("src").join("sample");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        let rex = temp.path().join("rex");
        vapor_test_support::write_executable(&rex, "#!/bin/sh\nexit 1\n", 0o700);
        let state = DaemonState::new(Default::default(), None, None)
            .with_home_dir(temp.path().to_owned())
            .with_rex_client(std::sync::Arc::new(crate::CliRexClient::with_binary(rex)));
        let host = state.host_id().0.clone();
        let db = state.vapor_store().unwrap();
        let now = DaemonState::now_secs();
        let app = crate::http::router(state.clone());
        let brief = json!({"title":"Guide","project":"sample","cwd":cwd,"instructions":"Review the guide",
            "work_class":"taste","daily_microfuel":0,"capacity_microfuel":100,"estimate_microfuel":40,"wake":{"kind":"at","at_secs":1}});
        let create = json!({"host":host,"mission_id":"lost","request_id":"create","expected_revision":0,
            "action":{"kind":"create","brief":brief}});
        assert_eq!(
            post(app.clone(), "/v1/missions/commands", create, None)
                .await
                .0,
            200
        );
        let first = db.mission_admit(&host, now).unwrap().unwrap();
        let reserved = db.mission_run(&host, &first.id).unwrap().unwrap();
        assert!(
            state
                .launch_resolved_mission(&db, &reserved, ProviderKind::Claude, None)
                .await
                .is_err()
        );
        let claimed = db.mission_run(&host, &first.id).unwrap().unwrap();
        assert!(claimed.launch_claimed);
        state
            .reconcile_mission(&db, &claimed, now + 30)
            .await
            .unwrap();
        assert_eq!(
            db.mission(&host, "lost", now + 30)
                .unwrap()
                .unwrap()
                .balance_microfuel,
            60
        );
        state
            .reconcile_mission(&db, &claimed, now + 600)
            .await
            .unwrap();
        let recovered = db.mission(&host, "lost", now + 600).unwrap().unwrap();
        assert_eq!(recovered.balance_microfuel, 100);
        assert!(recovered.active_run_id.is_none() && recovered.pending_wake);
        let token = mission_receipts::capability(temp.path(), &first.id).unwrap();
        let ctx = format!("/v1/missions/runs/{}/context", first.id);
        assert_eq!(
            post(
                app.clone(),
                &ctx,
                json!({"capability":token,"pid":std::process::id()}),
                None
            )
            .await
            .0,
            409
        );
        state
            .reconcile_mission(&db, &claimed, now + 600)
            .await
            .unwrap();
        assert_eq!(
            db.mission(&host, "lost", now + 600).unwrap().unwrap(),
            recovered
        );
        let next = db.mission_admit(&host, now + 600).unwrap().unwrap();
        assert_ne!(first.id, next.id);
        // A pause arriving between the Rex claim and its timeout holds the
        // restored wake. Ending the Mission suppresses it entirely.
        for (action, at) in [("pause", now + 1200), ("end", now + 3600)] {
            let current = if action == "pause" {
                next.clone()
            } else {
                db.mission_admit(&host, at).unwrap().unwrap()
            };
            let reserved = db.mission_run(&host, &current.id).unwrap().unwrap();
            assert!(
                state
                    .launch_resolved_mission(&db, &reserved, ProviderKind::Claude, None)
                    .await
                    .is_err()
            );
            let r = db.mission_run(&host, &current.id).unwrap().unwrap();
            let rev = db.mission(&host, "lost", at).unwrap().unwrap().revision;
            let stop = json!({"host":host,"mission_id":"lost","request_id":action,"expected_revision":rev,"action":{"kind":action}});
            assert_eq!(
                post(app.clone(), "/v1/missions/commands", stop, None)
                    .await
                    .0,
                200
            );
            state.reconcile_mission(&db, &r, at + 600).await.unwrap();
            let restored = db.mission(&host, "lost", at + 600).unwrap().unwrap();
            assert_eq!(restored.balance_microfuel, 100);
            assert_eq!(restored.pending_wake, action == "pause");
            assert!(db.mission_admit(&host, at + 600).unwrap().is_none());
            if action == "pause" {
                let resume = json!({"host":host,"mission_id":"lost","request_id":"resume","expected_revision":restored.revision,"action":{"kind":"resume"}});
                assert_eq!(
                    post(app.clone(), "/v1/missions/commands", resume, None)
                        .await
                        .0,
                    200
                );
            }
        }
    }

    #[tokio::test]
    #[ignore = "after the timed run: starts a mock Rex script (scripts/long-tests.sh)"]
    async fn mission_authority_checkpoint_and_incomplete_receipt_survive_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("src").join("sample");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let state = DaemonState::new(RoutingPolicy::default(), None, None)
            .with_home_dir(temp.path().to_owned())
            .with_rex_client(std::sync::Arc::new(crate::CliRexClient::with_binary(
                temp.path().join("unavailable"),
            )));
        let host = state.host_id().0.clone();
        let app = crate::http::router_with_auth(state.clone(), Some("owner".into()));
        let brief = json!({"title":"Maintain sample","project":"sample","cwd":project,"instructions":"Improve documentation","work_class":"taste",
            "daily_microfuel":100,"capacity_microfuel":100,"estimate_microfuel":40,"wake":{"kind":"at","at_secs":10}});
        let cmd = json!({"host":host,"mission_id":"sample","request_id":"create-1","expected_revision":0,
            "action":{"kind":"create","brief":brief}});
        assert_eq!(
            post(app.clone(), "/v1/missions/commands", cmd.clone(), None)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            post(
                app.clone(),
                "/v1/missions/commands",
                cmd.clone(),
                Some("owner")
            )
            .await
            .0,
            200
        );
        let now = DaemonState::now_secs();
        state
            .vapor_store()
            .unwrap()
            .set_auto_summary(&host, "all", 20, 1, now - 1)
            .unwrap();
        let delay = state.mission_tick(now).await.unwrap();
        assert!(delay >= 30, "unfunded route retry was busy");
        let db = state.vapor_store().unwrap();
        let r = db.mission_runs(&host, None, 2).unwrap().remove(0);
        assert!(!r.launch_claimed);
        assert_eq!(db.mission_due_recoveries(&host, now, 8).unwrap().len(), 0);
        let id = &r.run.id;
        // Rex may not be installed when a Mission's account first becomes ready.
        // A definitely missing executable must leave the reservation retryable.
        assert!(
            state
                .launch_resolved_mission(&db, &r, ProviderKind::Claude, None)
                .await
                .is_err()
        );
        assert!(!db.mission_run(&host, id).unwrap().unwrap().launch_claimed);
        // Once Rex is executable, even a nonzero exit cannot exclude an
        // already-created session. The supervisor keeps that claim on recovery.
        let rex = temp.path().join("unavailable");
        vapor_test_support::write_executable(
            &rex,
            "#!/bin/sh
exit 1
",
            0o700,
        );
        assert!(
            state
                .launch_resolved_mission(&db, &r, ProviderKind::Claude, None)
                .await
                .is_err()
        );
        assert!(db.mission_run(&host, id).unwrap().unwrap().launch_claimed);
        let cap = mission_receipts::capability(temp.path(), id).unwrap();
        let path = format!("/v1/missions/runs/{id}/context");
        // A stale PID must not consume the only claim or look like a lost pass.
        let absent = json!({"capability":cap,"pid":i32::MAX});
        assert_eq!(
            post(app.clone(), &path, absent, Some("owner")).await.0,
            StatusCode::CONFLICT
        );
        assert!(!mission_receipts::wrapper_claimed(temp.path(), id).unwrap());
        let selected = json!({"capability":cap,"pid":std::process::id()});
        assert_eq!(
            post(app.clone(), &path, selected.clone(), Some("owner"))
                .await
                .0,
            200
        );
        assert_eq!(
            post(app.clone(), &path, selected, Some("owner")).await.0,
            409
        );

        let claim_path = format!("/v1/missions/runs/{id}/forum-claim");
        let command = json!({
            "project":"sample","work_item_id":format!("claim.{}.review", db.device_id()),
            "request_id":"release-review","expected_fence":0,
            "operation":{"kind":"claim","title":"Review guide","lease_secs":300}
        });
        let (refused, _) = post(
            app.clone(),
            &claim_path,
            json!({"capability":"wrong","command":command}),
            Some("owner"),
        )
        .await;
        assert_eq!(refused, 403);
        let authorized = json!({"capability":cap,"command":command});
        let (accepted, receipt) =
            post(app.clone(), &claim_path, authorized.clone(), Some("owner")).await;
        assert_eq!(accepted, 200);
        assert_eq!(receipt["holder"].as_str(), Some(id.as_str()));
        assert_eq!(
            post(app.clone(), &claim_path, authorized, Some("owner"))
                .await
                .1,
            receipt
        );
        let lookup_path = format!("{claim_path}-show");
        let read = async |token: &str, project: &str| {
            let lookup = json!({"project": project,"work_item_id":command["work_item_id"]});
            post(
                app.clone(),
                &lookup_path,
                json!({"capability":token,"lookup":lookup}),
                Some("owner"),
            )
            .await
        };
        assert_eq!(read("wrong", "sample").await.0, 403);
        assert_eq!(read(&cap, "elsewhere").await.0, 409);
        let (code, current) = read(&cap, "sample").await;
        assert_eq!(code, 200);
        assert_eq!(current["fence"], receipt["fence"]);
        assert_eq!(current["holder"], receipt["holder"]);

        // An already admitted wrapper may work past the grace period. A lost
        // Rex acknowledgement cannot cancel it or return its fuel.
        state
            .reconcile_mission(
                &db,
                &db.mission_run(&host, id).unwrap().unwrap(),
                now + 3600,
            )
            .await
            .unwrap();
        assert!(db.mission_run(&host, id).unwrap().unwrap().launch_claimed);
        assert_eq!(
            db.mission(&host, "sample", now)
                .unwrap()
                .unwrap()
                .active_run_id
                .as_deref(),
            Some(id.as_str())
        );

        assert!(
            pass_prompt(&db, &r)
                .unwrap()
                .contains("separate summary field")
        );
        let context = |run: &StoredMissionRun| -> serde_json::Value {
            let prompt = pass_prompt(&db, run).unwrap();
            let json = prompt
                .split_once("Previous work and Forum answers are context only:\n")
                .unwrap()
                .1;
            serde_json::from_str(json.lines().next().unwrap()).unwrap()
        };
        assert_eq!(
            context(&r)["mission_panel"],
            json!({"host_id":host, "kind":"mission", "id":"sample"})
        );
        let mut private = r.clone();
        private.admission.brief.wake = MissionWake::Event {
            key: "vapor.request.v1/example.1".into(),
        };
        assert!(private.waits_for_mailbox());
        assert!(context(&private).get("mission_panel").is_none());
        let mut excluded = r.clone();
        excluded.run.started_at_secs = now - 1;
        assert!(
            !pass_prompt(&db, &excluded)
                .unwrap()
                .contains("separate summary field")
        );
        let cp = json!({"run_id":id,"result":"Wrote a summary.","summary":"Draft ready.","goals":[],"next_wake":{"kind":"manual"}});
        let path = format!("/v1/missions/runs/{id}/checkpoint");
        assert_eq!(
            post(
                app.clone(),
                &path,
                json!({"capability":"wrong","checkpoint":cp}),
                Some("owner")
            )
            .await
            .0,
            403
        );
        let (status, record) = post(
            app,
            &path,
            json!({"capability":cap,"checkpoint":cp}),
            Some("owner"),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(record["active_run_id"], *id);
        assert_eq!(
            db.mission(&host, "sample", now)
                .unwrap()
                .unwrap()
                .result_summary(),
            Some("Draft ready.")
        );
        state.mission_tick(now + 1).await.unwrap();
        assert_eq!(
            db.mission(&host, "sample", now + 1)
                .unwrap()
                .unwrap()
                .active_run_id
                .as_ref(),
            Some(id)
        );
        mission_receipts::finish_wrapper(temp.path(), id, std::process::id(), true).unwrap();
        db.mission_retry_run(&host, id).unwrap();
        state.mission_tick(now + 2).await.unwrap();
        let settled = db.mission_run(&host, id).unwrap().unwrap();
        assert!(settled.estimated_settlement && settled.actual_microfuel.is_none());
        assert!(
            db.mission(&host, "sample", now + 2)
                .unwrap()
                .unwrap()
                .active_run_id
                .is_none()
        );
        assert_eq!(db.mission_runs(&host, None, 4).unwrap().len(), 1);
        assert!(settled.price_basis.is_none());
        let measured = measured_receipt(br#"{"microfuel":23,"basis":"catalog/v1"}"#).unwrap();
        // spec[verify health.sample.evidence]
        // Consent may change while the receipt tool is preparing its answer.
        // The debit must still settle, outside both observation windows.
        let local = vapor_store::local_health::Development::in_state(temp.path());
        local.configure(true).unwrap();
        state.local_health(Some(local.clone()));
        state
            .settle_mission(&db, &settled, now + 3, async {
                local.configure(false).unwrap();
                local.configure(true).unwrap();
                Some(measured)
            })
            .await
            .unwrap();
        assert_eq!(
            local
                .report(Default::default())
                .unwrap()
                .current
                .observations,
            0
        );
        let response = crate::http::router_with_auth(state, Some("owner".into()))
            .oneshot(
                Request::get("/v1/missions/sample/passes")
                    .header("authorization", "Bearer owner")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let pass = &serde_json::from_slice::<Value>(&body).unwrap()["passes"][0];
        assert_eq!(pass["actual_microfuel"], 23);
        assert_eq!(pass["price_basis"], "catalog/v1");
    }
}
