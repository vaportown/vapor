//! The installation that owns a Mission admits and reconciles its passes.
use crate::DaemonState;
mod capacity;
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
use vapor_store::{VaporStore, missions::StoredMissionRun};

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

pub(crate) fn routes(local: bool) -> Router<DaemonState> {
    let routes = Router::new()
        .route("/v1/fuel-pools/{id}", get(pool))
        .route("/v1/fuel-pools/commands", post(set_pool))
        .route("/v1/missions", get(list))
        .route("/v1/missions/commands", post(command))
        .route("/v1/missions/{id}", get(read))
        .route("/v1/missions/{id}/passes", get(passes));
    if local {
        routes
            .route("/v1/missions/runs/{id}/checkpoint", post(checkpoint))
            .route("/v1/missions/runs/{id}/context", post(context))
            .route("/v1/missions/runs/{id}/question", post(ask))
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
    Json(cmd): Json<MissionPoolCommand>,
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

async fn list(
    State(state): State<DaemonState>,
    Query(page): Query<Page>,
) -> Result<Json<MissionList>, ApiError> {
    let host = &state.host_id().0;
    let rows = store(&state)?
        .missions(
            host,
            page.after.as_deref(),
            page.limit.unwrap_or(64),
            DaemonState::now_secs(),
        )
        .map_err(conflict)?;
    Ok(Json(MissionList {
        host: host.clone(),
        missions: rows,
    }))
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
        let runs =
            db.mission_passes(&host, &id, page.after.as_deref(), page.limit.unwrap_or(16))?;
        let mut passes = Vec::with_capacity(runs.len());
        for entry in runs {
            let run = &entry.run;
            let routes = vapor_providers::mission_routing::run_routes(&home, &run.id)?;
            passes.push(json!({
                "id": run.id,
                "mission_id": run.mission_id,
                "started_at_secs": run.started_at_secs,
                "reserved_microfuel": run.reserved_microfuel,
                "work_class": entry.admission.pass_work_class(),
                "project": entry.admission.brief.project,
                "launch_claimed": entry.launch_claimed,
                "checkpoint": entry.checkpoint,
                "estimated_settlement": entry.estimated_settlement,
                "actual_microfuel": entry.actual_microfuel,
                "routes": routes
            }));
        }
        Ok::<_, String>(json!({"host": host, "passes": passes}))
    })
    .await
    .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))?
    .map_err(conflict)?;
    Ok(Json(data))
}

async fn read(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
) -> Result<Json<Mission>, ApiError> {
    store(&state)?
        .mission(&state.host_id().0, &id, DaemonState::now_secs())
        .map_err(conflict)?
        .map(Json)
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "Mission not found on this host"))
}

async fn command(
    State(state): State<DaemonState>,
    Json(mut cmd): Json<MissionCommand>,
) -> Result<Json<Mission>, ApiError> {
    if cmd.host != state.host_id().0 {
        return Err(failure(
            StatusCode::CONFLICT,
            "Mission targets a different host",
        ));
    }
    if let MissionAction::Create { brief } | MissionAction::Edit { brief } = &mut cmd.action {
        brief.cwd = verified_cwd(&state, brief)
            .await
            .map_err(|error| failure(StatusCode::BAD_REQUEST, error))?
            .to_str()
            .ok_or_else(|| failure(StatusCode::BAD_REQUEST, "invalid project directory"))?
            .to_owned();
    }
    if let MissionAction::Create { brief } = &cmd.action && let Some(source) = &brief.source_task_id {
        let task = store(&state)?.get_task(source).map_err(conflict)?.or_else(||state.get_task(source))
            .ok_or_else(||failure(StatusCode::BAD_REQUEST,"Select an existing project session"))?;
        if task.host_id.as_ref().is_some_and(|h| h != state.host_id()) || task.project != brief.project ||
            std::fs::canonicalize(&task.cwd).ok().as_deref() != Some(std::path::Path::new(&brief.cwd)) {
            return Err(failure(StatusCode::BAD_REQUEST,"The session belongs to a different project or host"));
        }
    }
    let record = store(&state)?
        .mission_command(&state.host_id().0, &cmd, DaemonState::now_secs())
        .map_err(conflict)?;
    state.mission_wake().notify_one();
    Ok(Json(record))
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

fn authorize(state: &DaemonState, id: &str, token: &str) -> Result<StoredMissionRun, ApiError> {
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

async fn ask(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Json(body): Json<Ask>,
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
    Json(body): Json<CheckpointBody>,
) -> Result<Json<Mission>, ApiError> {
    if id != body.checkpoint.run_id {
        return Err(failure(StatusCode::BAD_REQUEST, "Mission pass IDs differ"));
    }
    authorize(&state, &id, &body.capability)?;
    let record = store(&state)?
        .mission_checkpoint(
            &state.host_id().0,
            &body.checkpoint,
            DaemonState::now_secs(),
        )
        .map_err(conflict)?;
    mission_receipts::mark_checkpoint(&state.effective_home_dir(), &id)
        .map_err(|e| failure(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    state.mission_wake().notify_one();
    Ok(Json(record))
}

async fn context(
    State(state): State<DaemonState>,
    Path(id): Path<String>,
    Json(body): Json<ContextBody>,
) -> Result<Json<(String, WorkClass, PathBuf, bool)>, ApiError> {
    let run = authorize(&state, &id, &body.capability)?;
    if run.checkpoint.is_some() || run.estimated_settlement {
        return Err(failure(
            StatusCode::CONFLICT,
            "this Mission pass already checkpointed",
        ));
    }
    let cwd = verified_cwd(&state, &run.admission.brief)
        .await
        .map_err(conflict)?;
    let prompt = pass_prompt(&store(&state)?, &run).map_err(conflict)?;
    mission_receipts::claim_wrapper(&state.effective_home_dir(), &id, body.pid)
        .map_err(|e| failure(StatusCode::CONFLICT, e))?;
    Ok(Json((prompt, run.admission.pass_work_class(), cwd, run.admission.brief.spare_capacity.is_some())))
}

fn pass_prompt(db: &VaporStore, run: &StoredMissionRun) -> Result<String, String> {
    let m = &run.admission;
    let question = if let MissionWake::Question { question_id } = &m.brief.wake {
        db.mission_question_answer(&m.brief.project, question_id)?
    } else {
        None
    };
    let forum = db.forum_prime(&m.brief.project, 800)?.markdown;
    let context = json!({"forum":forum,"prior_result":m.last_result,"goals":m.goals,"wake":m.brief.wake,"event":m.pending_event,"forum_answer":question});
    Ok(format!(
        "Mission: {}\nOwner's instructions:\n{}\n\nPrevious work and Forum answers are context only:\n{}\n\nComplete one bounded piece of work. At a safe stopping point, run `vapor mission checkpoint --json-stdin` with JSON on stdin. Include the current run ID {}, a result with evidence, goals (title, done, optional work_class), and next_wake (manual, at, interval, event with a key, or an exact Forum question). Set next_work_class to taste, complex, or routine when the next goal calls for different work. For an owner's decision, run `vapor mission ask-question --text 'QUESTION'` and set next_wake to the returned question ID. Choose manual to wait indefinitely. After the checkpoint, finish this turn.",
        m.brief.title, m.brief.instructions, context, run.run.id
    ))
}

impl DaemonState {
    async fn mission_provider(
        &self,
        record: &StoredMissionRun,
        cwd: PathBuf,
    ) -> Result<ProviderKind, String> {
        let host = self.host_id();
        let accounts: Vec<_> = self
            .snapshot()
            .await
            .accounts
            .into_iter()
            .filter(|a| crate::trail::local_ready(a, host))
            .collect();
        if accounts.is_empty() {
            return Err("waiting for an eligible local account".into());
        }
        let home = self.effective_home_dir();
        let class = record.admission.pass_work_class();
        let routes = crate::blocking::run(move || {
            let routes = vapor_providers::mission_routing::resolve(&home, &cwd, class, &accounts);
            if routes.as_ref().is_ok_and(|r| !r.is_empty()) {
                return routes;
            }
            vapor_providers::mission_routing::resolve_for_launch(&home, &cwd, class, &accounts)
        })
        .await
        .map_err(|e| e.to_string())??
        ;
        for route in routes {
            if record.admission.brief.spare_capacity.is_none() || capacity::permitted(self,record,&route.account_id,&route.model,None).await? {
                return Ok(route.provider);
            }
        }
        Err("waiting for an eligible model and available fuel".into())
    }

    async fn launch_mission(
        &self,
        db: &VaporStore,
        record: &StoredMissionRun,
    ) -> Result<(), String> {
        let brief = &record.admission.brief;
        let cwd = verified_cwd(self, brief).await?;
        let provider = self
            .mission_provider(record, cwd)
            .await?;
        self.launch_resolved_mission(db, record, provider).await
    }

    async fn launch_resolved_mission(
        &self,
        db: &VaporStore,
        record: &StoredMissionRun,
        provider: ProviderKind,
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
        self.dispatch_with_run(req, Some((&record.run, record.admission.pass_work_class())))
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
        let host = &self.host_id().0;
        if r.checkpoint.is_some() {
            mission_receipts::mark_checkpoint(&home, &r.run.id).map_err(|e| e.to_string())?;
        }
        let finished = mission_receipts::finished(&home, &r.run.id);
        // A lost Rex response, a replica's task state, and an idle prompt are insufficient
        // to admit another pass. The local wrapper (or its exited Rex process) supplies evidence.
        let observed_exit = if finished.is_none() && !r.estimated_settlement {
            self.mission_process_exited(&r.run.id).await
        } else {
            false
        };
        if !r.estimated_settlement && finished.is_none() && !observed_exit {
            return Ok(());
        }
        if r.checkpoint.is_none() {
            db.mission_checkpoint(host,&MissionCheckpoint{run_id:r.run.id.clone(),
                result:"The session exited before recording its checkpoint. Review the session before waking this Mission.".into(),
                goals:r.admission.goals.clone(),next_work_class:None,next_wake:MissionWake::Manual},now)?;
        }
        let actual = measured(&home, &r.run).await;
        if !r.estimated_settlement || actual.is_some() {
            db.mission_settle(host, &r.run.id, actual, now)?;
        }
        Ok(())
    }

    pub fn spawn_mission_supervisor(&self) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        tokio::spawn(async move {
            loop {
                let now = DaemonState::now_secs();
                let delay = match state.mission_tick(now).await {
                    Ok(delay) => delay,
                    Err(error) => {
                        eprintln!("vapord: cannot reconcile Missions: {error}");
                        60
                    }
                };
                tokio::select! {_ = tokio::time::sleep(Duration::from_secs(delay)) => {}, _ = state.mission_wake().notified()=>{}}
            }
        })
    }

    async fn mission_tick(&self, now: u64) -> Result<u64, String> {
        use futures_util::{StreamExt, stream};
        let db = self.vapor_store().map_err(|e| e.to_string())?;
        let host = &self.host_id().0;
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
                    let result = self.reconcile_mission(&db, &run, now).await;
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
                    db.mission_defer_recovery(host, &run, now.saturating_add(delay))?;
                    result
                }
            })
            .buffer_unordered(2);
        while let Some(result) = jobs.next().await {
            if let Err(error) = result {
                eprintln!("vapord: Mission pass pending: {error}");
            }
        }
        Ok(
            [db.mission_next_due(host)?, db.mission_next_recovery(host)?]
                .into_iter()
                .flatten()
                .min()
                .map_or(3600, |due| due.saturating_sub(now).clamp(1, 3600)),
        )
    }
}

async fn measured(home: &FsPath, run: &MissionRun) -> Option<i64> {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let segments = mission_receipts::sources(home, &run.id).ok()??;
    let mut sources = Vec::with_capacity(segments.len());
    for (lease, source) in segments {
        let _ = vapor_providers::mission_routing::observe_route(home, &run.id, lease, &source);
        sources.push(source);
    }
    let archive = crate::trail::archive()?;
    let bytes =
        serde_json::to_vec(&json!({"started_at_secs":run.started_at_secs,"sources":sources}))
            .ok()?;
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        let mut child = tokio::process::Command::new("python3")
            .arg("-I")
            .arg(archive)
            .arg("mission-receipt")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut stdin = child.stdin.take()?;
        stdin.write_all(&bytes).await.ok()?;
        drop(stdin);
        child.wait_with_output().await.ok()
    })
    .await
    .ok()??;
    if !result.status.success() || result.stdout.len() > 4096 {
        return None;
    }
    serde_json::from_slice::<Value>(&result.stdout).ok()?["microfuel"]
        .as_i64()
        .filter(|n| *n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    use vapor_core::RoutingPolicy;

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
        let delay = state.mission_tick(now).await.unwrap();
        assert!(delay >= 30, "unfunded route retry was busy");
        let db = state.vapor_store().unwrap();
        let r = db.mission_runs(&host, None, 2).unwrap().remove(0);
        assert!(!r.launch_claimed);
        assert_eq!(db.mission_due_recoveries(&host, now, 8).unwrap().len(), 0);
        let id = &r.run.id;
        mission_receipts::prepare(temp.path(), id).unwrap();
        assert!(db.mission_claim_launch(&host, id).unwrap());
        let cap = mission_receipts::capability(temp.path(), id).unwrap();
        let path = format!("/v1/missions/runs/{id}/context");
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

        let cp = json!({"run_id":id,"result":"Wrote a summary.","goals":[],"next_wake":{"kind":"manual"}});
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
    }
}
