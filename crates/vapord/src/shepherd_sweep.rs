// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Read-only session sweep (`POST /v1/shepherd/sweep`).
//!
//! Aggregates daemon tasks, live Rex pane layout, process liveness, Git
//! worktree status, landings, tracked pull requests, unacknowledged revivals,
//! mission logs, and open notifications, then delegates classification to
//! `vapor_core::shepherd_sweep::evaluate_session_sweep`.

mod github;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use vapor_core::forge::parse_change_request_url;
use vapor_core::shepherd_sweep::{
    LandingFact, MissionSessionRole, PrFact, RevivalFact, SessionEndKind, SessionFact, SweepInput,
    UpgradeFact, WorkFact, WorktreeFact, evaluate_session_sweep,
};
use vapor_os::command_output::capture;
use vapor_os::paths::dot_git;
use vapor_proto::home::Role;
use vapor_proto::missions::{Status, mission_of};
use vapor_proto::shepherd_sweep::{
    SWEEP_ROUTE, SessionSweepReport, SessionSweepRequest, SweepRexStatus, SweepUnknown,
    WorktreeEvidence,
};
use vapor_proto::{
    ForgeKind, LOST_FACET, NATIVE_SESSION_FACET, RESUME_FACET, TaskRecord, TaskState,
};

use crate::events_v2::Guard;
use crate::home::actions::{self, Ended};
use crate::http::PrivateJson;
use crate::rex_link;
use crate::state::DaemonState;
use crate::tokens::Writer;

const MAX_RECORDS: usize = 200;
const MAX_PR_RECORDS: usize = 2_000;
const MAX_WORKTREES: usize = 64;
const GIT_CMD_TIMEOUT: Duration = Duration::from_secs(3);
const GIT_TOTAL_BUDGET: Duration = Duration::from_secs(15);
const GIT_MAX_OUTPUT: usize = 512 * 1024;
const MAX_CHERRY_COMMITS: usize = 50;

/// Mount behind `events_v2::guarded_read` on the local listener only.
pub(crate) fn routes() -> Router<DaemonState> {
    Router::new().route(
        SWEEP_ROUTE,
        post(handle_sweep).layer(DefaultBodyLimit::max(16 * 1024)),
    )
}

async fn handle_sweep(
    State(state): State<DaemonState>,
    Extension(guard): Extension<Arc<Guard>>,
    peer: Option<Extension<ConnectInfo<crate::http::Peer>>>,
    headers: HeaderMap,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    PrivateJson(mut request): PrivateJson<SessionSweepRequest>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let caller = match guard.authenticated_writer(&headers, peer) {
        Ok(writer) => writer,
        Err((status, _)) => return status.into_response(),
    };
    if request.github && (request.folder.is_some() || !request.include_missions) {
        return axum::http::StatusCode::BAD_REQUEST.into_response();
    }
    if let Writer::Session { session } | Writer::Wrapper { session } = caller {
        // Always pin session and wrapper callers to excluding only themselves so Shepherd
        // never flags itself and no session can hide findings about another session.
        request.exclude_session = Some(session);
    }
    let daemon = state.clone();
    match crate::blocking::run(move || collect_and_evaluate(&daemon, &request)).await {
        Ok(mut report) => {
            if query.as_deref() != Some(vapor_proto::shepherd_sweep::HANDOFF_QUERY) {
                for_older_clients(&mut report);
            }
            Json(report).into_response()
        }
        Err(err) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("session sweep failed: {err}") })),
        )
            .into_response(),
    }
}

/// Older CLIs still need the urgent finding and recovery steps. Keep the
/// same ID and severity, and use the waiting codes they already understand.
fn for_older_clients(report: &mut SessionSweepReport) {
    use vapor_proto::shepherd_sweep::{SweepKind, SweepReason};
    for item in &mut report.findings {
        if item.kind != SweepKind::StalledHandoff {
            continue;
        }
        item.kind = SweepKind::StalledWaiting;
        for reason in &mut item.reasons {
            if *reason == SweepReason::HandoffUnconfirmed {
                *reason = SweepReason::WaitingTooLong {
                    age_secs: item.age_secs,
                };
            }
        }
    }
}

#[derive(Default)]
struct WorkFacts {
    work: Vec<WorkFact>,
    upgrades: Vec<UpgradeFact>,
    prs: BTreeSet<(String, u64)>,
}

// Only GitHub.com can share the short key with an authored PR. Tracked
// rows store the default host as an empty string. Legacy rows can refer
// to another forge with the same repository name and number.
fn scoped_repo(forge: ForgeKind, host: &str, repo: String) -> String {
    if !forge.is_github() {
        return format!("{}/{repo}", forge.as_str());
    }
    match host.strip_suffix(":443").unwrap_or(host) {
        "" | "github.com" => repo,
        host => format!("{host}/{repo}"),
    }
}

fn repo_from_url(forge: ForgeKind, url: &str, repo: String) -> String {
    let parsed = parse_change_request_url(url, Some(forge));
    let host = parsed.as_ref().map_or("unknown", |p| p.host.as_str());
    scoped_repo(forge, host, repo)
}

fn unknown_ownership() -> SweepUnknown {
    SweepUnknown {
        scope: "github".into(),
        reason: "Vapor could not check local pull request ownership.".into(),
    }
}

// [work.request] A request can outlive its session. Project identity spans
// linked worktrees, so filter on the request even if the session disappeared.
// Strip all prose and runner details before classification.
fn work_facts(
    records: &[(vapor_proto::work::Record, vapor_store::work::WorkConditions)],
    tasks: &[TaskRecord],
    request: &SessionSweepRequest,
    now: u64,
) -> Result<WorkFacts, String> {
    use vapor_proto::work::{Subject, UpgradePhase};

    let mut facts = WorkFacts::default();
    if records.is_empty() {
        return Ok(facts);
    }
    let project = request
        .folder
        .as_deref()
        .map(|folder| vapor_field::project(folder).ok_or("Choose a project folder."))
        .transpose()?;
    let caller = request.exclude_session.as_deref();
    let mut excluded = BTreeSet::new();
    if let Some(id) = caller {
        excluded.insert(id);
    }
    let mut own_mission = None;
    for t in tasks {
        let alias = t.session_id.as_ref().map(|s| s.0.as_str());
        let mission = mission_of(t);
        let own = caller.is_some_and(|c| c == t.id || Some(c) == alias);
        if own {
            own_mission = mission.map(|(id, _)| id);
        }
        if own || (!request.include_missions && mission.is_some()) {
            excluded.insert(t.id.as_str());
            excluded.extend(alias);
        }
    }
    let skip = |subject: &Subject| match subject {
        Subject::Session(id) => excluded.contains(id.as_str()),
        Subject::Mission(id) => !request.include_missions || Some(id.as_str()) == own_mission,
    };
    for (r, conditions) in records {
        if r.open()
            && let Some(url) = r.target.as_ref().and_then(|target| target.url.as_deref())
            && let Ok(target) = parse_change_request_url(url, None)
        {
            facts.prs.insert((
                scoped_repo(target.forge, &target.host, target.repo),
                target.number,
            ));
        }
        if !r.open()
            || project.as_ref().is_some_and(|p| p != &r.project)
            || skip(&r.owner)
            || skip(&r.origin)
        {
            continue;
        }
        if let Some(u) = r.upgrade.as_deref() {
            if skip(&u.owner)
                || u.proposer
                    .strip_prefix("session/")
                    .is_some_and(|id| excluded.contains(id))
            {
                continue;
            }
            facts.upgrades.push(match u.phase {
                UpgradePhase::Authorized => UpgradeFact::Authorized {
                    work: r.id,
                    expires: u.expires,
                },
                UpgradePhase::Claimed => UpgradeFact::Claimed {
                    work: r.id,
                    claimed: u.changed,
                },
                _ => continue,
            });
            continue;
        }
        facts.work.push(WorkFact {
            id: r.id,
            owner: r.owner.clone(),
            updated: r.updated,
            blocked: !vapor_core::work::blockers_at(r, now).is_empty()
                || !conditions.changed.is_empty()
                || conditions.landing_error.is_some()
                || conditions.evidence.as_ref().is_some_and(Result::is_err),
        });
    }
    Ok(facts)
}

pub(crate) fn collect_and_evaluate(
    state: &DaemonState,
    request: &SessionSweepRequest,
) -> SessionSweepReport {
    collect_with(state, request, github::read)
}

fn collect_with(
    state: &DaemonState,
    request: &SessionSweepRequest,
    read_github: impl FnOnce() -> Option<Vec<vapor_core::shepherd_sweep::AuthoredPr>>,
) -> SessionSweepReport {
    let network = state.network().reading();
    let now = DaemonState::now_secs();
    let host_id = state.host_id().clone();
    let mut unknowns: Vec<SweepUnknown> = Vec::new();
    let mut truncated = false;

    let folder_filter = request
        .folder
        .as_deref()
        .map(PathBuf::from)
        .map(|p| p.canonicalize().unwrap_or(p));

    // Snapshot Rex pane layout if connected.
    // The link retains its last layout for reconnection, even while Rex is down.
    let layout = rex_link::layout(state)
        .filter(|_| rex_link::status(state) == vapor_proto::home::Rex::Connected);
    let (rex_status, live_blocks): (SweepRexStatus, BTreeSet<&str>) = match &layout {
        Some(layout) => {
            let blocks = layout
                .panes
                .iter()
                .map(|p| p.block.as_str())
                .collect::<BTreeSet<_>>();
            (
                SweepRexStatus::Connected {
                    panes: blocks.len(),
                },
                blocks,
            )
        }
        None => (SweepRexStatus::Disconnected, BTreeSet::new()),
    };

    // Snapshot all tasks belonging to this host, sorted with live sessions first and newest
    // first so bounded Git inspection always prioritizes active and recent checkouts.
    let Some(records) = state.with_tasks(|tasks| {
        tasks
            .records()
            .filter(|t| t.host_id.as_ref().is_none_or(|h| h == &host_id))
            .cloned()
            .collect::<Vec<TaskRecord>>()
    }) else {
        // Without the session list there is no evidence that work is unowned.
        unknowns.push(SweepUnknown {
            scope: "sessions".into(),
            reason: "Vapor couldn’t read the session list.".into(),
        });
        if request.github {
            unknowns.push(unknown_ownership());
        }
        return SessionSweepReport {
            checked_at_secs: now,
            since_secs: request.since_secs,
            stale_after_secs: request.stale_after_secs,
            rex_status,
            network,
            network_waits: Vec::new(),
            github: None,
            summary: Default::default(),
            findings: Vec::new(),
            unknowns,
        };
    };
    let mut raw_tasks: Vec<_> = records.iter().collect();
    raw_tasks.sort_unstable_by(|a, b| {
        let live = |s: TaskState| {
            matches!(
                s,
                TaskState::Launching | TaskState::Working | TaskState::Waiting | TaskState::Idle
            )
        };
        live(b.state)
            .cmp(&live(a.state))
            .then_with(|| b.updated_at_secs.cmp(&a.updated_at_secs))
            .then_with(|| a.id.cmp(&b.id))
    });

    let switching = crate::settings::is_on(state, vapor_proto::settings::Setting::SwitchLogins);
    let mut limit_history = None;
    let mut work = WorkFacts::default();
    // Snapshot SQLite facts (open notifications, landings, PRs, revivals, missions).
    let (
        open_notifs,
        mut landings,
        mut prs,
        mut revivals,
        mission_statuses,
        shepherd_ids,
        worker_reports,
        worker_reports_known,
    ) = match state.vapor_store() {
        Ok(db) => {
            match db
                .work_overview()
                .and_then(|rows| work_facts(&rows, &records, request, now))
            {
                Ok(rows) => work = rows,
                Err(_) => unknowns.push(SweepUnknown {
                    scope: "work".into(),
                    reason: "Vapor could not check open work and upgrades for this project.".into(),
                }),
            }
            let notifs = match db.sessions_with_open_notifications() {
                Ok(list) => Some(list.into_iter().collect::<BTreeSet<_>>()),
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "notifications".into(),
                        reason: format!("Could not read open notifications: {e}"),
                    });
                    None
                }
            };
            let mut delayed = BTreeMap::<String, Vec<(String, String)>>::new();
            if request.stale_after_secs > 0
                && let Some(through) = now.checked_sub(request.stale_after_secs)
            {
                match db.waiting_merge_receipts(&host_id.0, through, MAX_RECORDS) {
                    Ok(rows) => {
                        truncated |= rows.len() >= MAX_RECORDS;
                        for (watch, session, wrapper) in rows {
                            delayed.entry(watch).or_default().push((session, wrapper));
                        }
                    }
                    Err(_) => unknowns.push(SweepUnknown {
                        scope: "landing delivery".into(),
                        reason: "Vapor could not check pending merge notices.".into(),
                    }),
                }
            }
            let landings = match db.landings_for_sweep(&host_id.0, MAX_PR_RECORDS + 1) {
                Ok(mut rows) => {
                    if rows.len() > MAX_PR_RECORDS {
                        truncated = true;
                        if rows[MAX_PR_RECORDS].next_poll.is_some() {
                            unknowns.push(SweepUnknown {
                                scope: "landings".into(),
                                reason: "More active watches than the sweep can check.".into(),
                            });
                        }
                        rows.truncate(MAX_PR_RECORDS);
                    }
                    rows.into_iter()
                        .map(|row| {
                            let (detail, required_ready) = if matches!(
                                row.phase.as_str(),
                                "failed" | "checking" | "merging"
                            ) {
                                serde_json::from_str::<vapor_core::landing::LandingState>(
                                    &row.state_json,
                                )
                                .map(|state| {
                                    (
                                        crate::landing::base_detail(&state.detail).to_owned(),
                                        state.required_ready,
                                    )
                                })
                                .unwrap_or_default()
                            } else {
                                (String::new(), false)
                            };
                            let sessions = row
                                .sessions
                                .into_iter()
                                .filter(|s| !s.muted)
                                .flat_map(|s| std::iter::once(s.session).chain(s.wrapper_session))
                                .collect();
                            LandingFact {
                                delayed_receipts: delayed.remove(&row.id).unwrap_or_default(),
                                required_ready,
                                id: row.id,
                                repo: repo_from_url(ForgeKind::GitHub, &row.url, row.repo),
                                pr: row.pr,
                                phase: row.phase,
                                detail,
                                merge_requested: row.merge,
                                head_sha: row.head_sha,
                                sessions,
                                updated_at_secs: row.updated,
                                next_poll_secs: row.next_poll,
                                cancel_requested: row.cancel_requested.is_some(),
                            }
                        })
                        .collect::<Vec<_>>()
                }
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "landings".into(),
                        reason: format!("Could not read landings: {e}"),
                    });
                    Vec::new()
                }
            };
            let prs = match db.tracked_prs_list(&host_id.0, MAX_PR_RECORDS + 1) {
                Ok(mut rows) => {
                    if rows.len() > MAX_PR_RECORDS {
                        truncated = true;
                        if rows[MAX_PR_RECORDS].state == "open" {
                            unknowns.push(SweepUnknown {
                                scope: "prs".into(),
                                reason: "More open pull requests than the sweep can check.".into(),
                            });
                        }
                        rows.truncate(MAX_PR_RECORDS);
                    }
                    rows.into_iter()
                        .map(|r| PrFact {
                            id: r.id,
                            repo: scoped_repo(r.forge, &r.forge_host, r.repo),
                            pr: r.pr,
                            state: r.state,
                            is_draft: r.is_draft,
                            conflicting: r.conflicting,
                            checks_failed: r.checks_failed,
                            head_sha: r.head_sha,
                            origin_session: r.origin_session,
                            last_action: r.last_action,
                            updated_at_secs: r.updated_at_secs,
                        })
                        .collect::<Vec<_>>()
                }
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "prs".into(),
                        reason: format!("Could not read tracked pull requests: {e}"),
                    });
                    Vec::new()
                }
            };
            let revivals = match db.pr_revivals_for_sweep(&host_id.0, MAX_PR_RECORDS + 1) {
                Ok(mut rows) => {
                    if rows.len() > MAX_PR_RECORDS {
                        truncated = true;
                        rows.truncate(MAX_PR_RECORDS);
                        unknowns.push(SweepUnknown {
                            scope: "pr_revivals".into(),
                            reason: "More pending reminders than the sweep can check.".into(),
                        });
                    }
                    rows.into_iter()
                        .map(|(r, created_at_secs)| RevivalFact {
                            event_key: r.event_key,
                            head_sha: r.head_sha,
                            repo: repo_from_url(r.forge, &r.url, r.repo),
                            pr: r.pr,
                            action: r.action,
                            origin_session: r.origin_session,
                            created_at_secs,
                        })
                        .collect::<Vec<_>>()
                }
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "pr_revivals".into(),
                        reason: format!("Could not read pull request revivals: {e}"),
                    });
                    Vec::new()
                }
            };
            let mission_statuses: BTreeMap<String, String> = match db.mission_records() {
                Ok(rows) => rows
                    .into_iter()
                    .map(|m| {
                        let status = match m.status {
                            Status::Active => "active",
                            Status::Paused => "paused",
                            Status::Archived => "archived",
                        };
                        (m.id, status.to_owned())
                    })
                    .collect(),
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "missions".into(),
                        reason: format!("Could not read missions: {e}"),
                    });
                    BTreeMap::new()
                }
            };
            let shepherd_ids: BTreeSet<String> = match db.shepherd_missions() {
                Ok(rows) => rows.into_iter().map(|m| m.id).collect(),
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "shepherd_missions".into(),
                        reason: format!("Could not read Shepherd missions: {e}"),
                    });
                    BTreeSet::new()
                }
            };
            let (worker_reports, worker_reports_known) = match db.mission_workers_with_report() {
                Ok(rows) => (rows, true),
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "mission_log".into(),
                        reason: format!("Could not read mission worker reports: {e}"),
                    });
                    (BTreeSet::new(), false)
                }
            };
            limit_history = Some(db);
            (
                notifs,
                landings,
                prs,
                revivals,
                mission_statuses,
                shepherd_ids,
                worker_reports,
                worker_reports_known,
            )
        }
        Err(e) => {
            unknowns.push(SweepUnknown {
                scope: "vapor.db".into(),
                reason: format!("Could not open Vapor store: {e}"),
            });
            (
                None,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                BTreeMap::new(),
                BTreeSet::new(),
                BTreeSet::new(),
                false,
            )
        }
    };

    let mut git = Inspections::default();
    let git_deadline = Instant::now() + GIT_TOTAL_BUDGET;
    if request.include_missions {
        let state_dir = state.effective_home_dir().join(".local/state/vapor");
        let mut kept = crate::missions::kept(&state_dir);
        kept.sort_unstable_by(|a, b| a.at.cmp(&b.at));
        for copy in kept {
            let at = copy.at.canonicalize().unwrap_or(copy.at);
            if folder_filter
                .as_ref()
                .is_some_and(|filter| !at.starts_with(filter))
            {
                continue;
            }
            let status = mission_statuses.get(&copy.mission).cloned();
            git.inspect(&at, Some((copy.mission, copy.worker, status)), git_deadline);
        }
    }

    // Inspect eligible folders first. Excluded live sessions can share a checkout
    // with an included one, but must never start a separate Git inspection.
    let mut task_scope = Vec::with_capacity(raw_tasks.len());
    for task in &raw_tasks {
        let cwd_path = Path::new(&task.cwd);
        let folder_missing = !task.cwd.trim().is_empty() && !cwd_path.exists();
        let canon_cwd = (!folder_missing && !task.cwd.trim().is_empty()).then(|| {
            cwd_path
                .canonicalize()
                .unwrap_or_else(|_| cwd_path.to_path_buf())
        });
        let in_scope = (request.include_missions || mission_of(task).is_none())
            && folder_filter.as_ref().is_none_or(|filter| {
                let candidate = canon_cwd.as_deref().unwrap_or(cwd_path);
                candidate.starts_with(filter)
            });
        let is_live = matches!(
            task.state,
            TaskState::Launching | TaskState::Working | TaskState::Waiting | TaskState::Idle
        );
        let age = now.saturating_sub(task.updated_at_secs);
        let should_inspect_git = in_scope
            && !folder_missing
            && !task.cwd.trim().is_empty()
            && (is_live || request.since_secs == 0 || age <= request.since_secs);
        if should_inspect_git {
            git.inspect(canon_cwd.as_deref().unwrap_or(cwd_path), None, git_deadline);
        }
        task_scope.push((in_scope, folder_missing, canon_cwd, is_live));
    }

    let mut sessions = Vec::with_capacity(raw_tasks.len());
    for (task, (in_scope, folder_missing, canon_cwd, is_live)) in
        raw_tasks.into_iter().zip(task_scope)
    {
        let canonical_worktree = canon_cwd.as_deref().and_then(|cwd| {
            if let Some(root) = git.folders.get(cwd) {
                return root.clone();
            }
            if !in_scope && is_live {
                // Respect a nested repository inside an inspected parent.
                let dot = dot_git(cwd).ok()??;
                let root = dot.parent()?.to_str()?;
                if git.has_root(root) {
                    return Some(root.to_owned());
                }
            }
            None
        });

        let (pid_alive, pid_reused) = if is_live {
            match task.pid {
                Some(pid) => {
                    let alive = vapor_os::process::is_alive(pid);
                    let reused = alive == Some(true)
                        && vapor_os::process::age_secs(pid).is_some_and(|p_age| {
                            crate::state::started_after_task(p_age, task.updated_at_secs, now)
                        });
                    (alive, reused)
                }
                None => (None, false),
            }
        } else {
            (Some(false), false)
        };

        let pane_in_rex = match (&layout, &task.rex_block) {
            (Some(_), Some(block)) => Some(live_blocks.contains(block.as_str())),
            _ => None,
        };

        let ended_reason = actions::ended(task).map(|e| match e {
            Ended::Closed if task.headline == crate::tasks::CLOSED_FROM_VAPOR => {
                SessionEndKind::ClosedFromVapor
            }
            Ended::Closed => SessionEndKind::ClosedInRex,
            Ended::GroupClosed => SessionEndKind::GroupClosedInRex,
            Ended::Lost => SessionEndKind::Lost,
            Ended::Exited => SessionEndKind::Exited,
        });

        let lost_without_recovery = task
            .facets
            .get(LOST_FACET)
            .is_some_and(|lost| lost["rex_recovery"] != true);
        let recovery_exhausted = task
            .facets
            .get("vapor.recoveries")
            .and_then(|v| v.as_array())
            .is_some_and(|times| {
                let at = task
                    .facets
                    .get(LOST_FACET)
                    .and_then(|l| l["at"].as_u64())
                    .unwrap_or(task.updated_at_secs);
                times
                    .iter()
                    .filter_map(|v| v.as_u64())
                    .filter(|t| at.saturating_sub(*t) < 600)
                    .count()
                    >= 3
            });

        let native_conversation = task
            .facets
            .get(NATIVE_SESSION_FACET)
            .and_then(|v| v["id"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let resumed_from = task
            .facets
            .get(RESUME_FACET)
            .and_then(|v| v["from"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut earlier_conversations: Vec<String> = task
            .facets
            .get(crate::tasks::EARLIER)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v["id"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if let Some(resumed_conv) = task
            .facets
            .get(RESUME_FACET)
            .and_then(|v| v["id"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            earlier_conversations.push(resumed_conv.to_owned());
        }

        let (mission_id, mission_role) = match mission_of(task) {
            Some((id, Role::Chat)) => (Some(id.to_owned()), Some(MissionSessionRole::Chat)),
            Some((id, Role::Worker)) => (Some(id.to_owned()), Some(MissionSessionRole::Worker)),
            None => (None, None),
        };
        let mission_status = mission_id
            .as_deref()
            .and_then(|id| mission_statuses.get(id).cloned());
        let is_shepherd_session = mission_id
            .as_deref()
            .is_some_and(|id| shepherd_ids.contains(id));
        let mission_worker_reported = worker_reports.contains(&task.id)
            || task
                .session_id
                .as_ref()
                .is_some_and(|s| worker_reports.contains(&s.0));
        let has_open_notification = open_notifs.as_ref().map(|notifs| {
            notifs.contains(&task.id)
                || task
                    .session_id
                    .as_ref()
                    .is_some_and(|s| notifs.contains(&s.0))
        });
        let waiting = task
            .attention
            .as_ref()
            .filter(|_| task.state == TaskState::Waiting);
        let mut handoff_unconfirmed = waiting.is_some_and(|a| match a.kind {
            vapor_proto::AttentionKind::Error => {
                a.message.starts_with(vapor_proto::HANDOFF_TIMEOUT)
                    || a.message == vapor_proto::HANDOFF_WAITING
            }
            vapor_proto::AttentionKind::Limit => {
                // A running wrapper can still send the Codex-only notice after an update.
                const PREVIOUS: &str = "Codex didn't confirm the handoff draft. The session stayed on its original login.";
                a.message.contains(vapor_proto::HANDOFF_NOT_SHOWN) || a.message.contains(PREVIOUS)
            }
            _ => false,
        });
        // Older wrappers also used this error for ordinary messages. Require
        // an unanswered move on this exact wrapper, login and client.
        let legacy = waiting.filter(|a| {
            a.kind == vapor_proto::AttentionKind::Error
                && a.message == vapor_proto::DELIVERY_TIMEOUT
        });
        let idle = switching && task.state == TaskState::Idle && task.attention.is_none();
        let unresolved_limit_at_secs = if in_scope
            && (idle || legacy.is_some())
            && let (Some(db), Some(session), Some(account)) =
                (&limit_history, &task.session_id, &task.account_id)
        {
            let last = if legacy.is_some() {
                db.unanswered_switch(session, account, task.provider)
            } else {
                db.unresolved_session_limit(session, account, task.provider)
            };
            match last {
                Ok(at) => {
                    let at = at.filter(|&seen| seen >= task.created_at_secs);
                    if let Some(error) = legacy {
                        handoff_unconfirmed = at.is_some_and(|moved| moved <= error.since_secs);
                        None
                    } else {
                        at
                    }
                }
                Err(_) => {
                    limit_history = None;
                    unknowns.push(SweepUnknown {
                        scope: "session_limits".into(),
                        reason: "Vapor couldn't read the sessions' usage limit history.".into(),
                    });
                    None
                }
            }
        } else {
            None
        };

        sessions.push(SessionFact {
            id: task.id.clone(),
            wrapper_session_id: task.session_id.as_ref().map(|s| s.0.clone()),
            provider: task.provider,
            title: task.title.clone(),
            folder: task.cwd.clone(),
            canonical_worktree,
            folder_missing,
            state: task.state,
            waiting_for_network: task.provider == vapor_proto::ProviderKind::Codex
                && task.attention.is_none()
                && task.headline == vapor_proto::LiveActivity::WaitingForNetwork.label(),
            ended_reason,
            exit_code: crate::tasks::exit_code(task),
            cut_off: crate::tasks::cut_off(task),
            lost_without_recovery,
            recovery_exhausted,
            rex_block: task.rex_block.clone(),
            pane_in_rex,
            pid: task.pid,
            pid_alive,
            pid_reused,
            updated_at_secs: task.updated_at_secs,
            state_since_secs: crate::tasks::state_since(task),
            unresolved_limit_at_secs,
            handoff_unconfirmed,
            native_conversation,
            resumed_from,
            earlier_conversations,
            resumable: actions::conversation(task).is_some(),
            has_open_notification,
            mission_id,
            mission_role,
            mission_status,
            mission_worker_reported,
            is_shepherd_session,
            in_scope,
        });
    }

    // Scope review records too. Without a folder filter keep records whose
    // session disappeared, unless we know they came from an excluded mission.
    if folder_filter.is_some() || !request.include_missions {
        let mut scope = BTreeMap::new();
        for (index, s) in sessions.iter().enumerate() {
            scope.insert(s.id.as_str(), index);
            if let Some(wrapper) = s.wrapper_session_id.as_deref() {
                scope.insert(wrapper, index);
            }
        }
        let keep = |id: Option<&str>| {
            id.and_then(|id| scope.get(id))
                .map_or(folder_filter.is_none(), |&index| sessions[index].in_scope)
        };
        prs.retain(|pr| keep(pr.origin_session.as_deref()));
        revivals.retain(|rv| keep(rv.origin_session.as_deref()));
        landings.retain(|l| {
            (l.sessions.is_empty() && folder_filter.is_none())
                || l.sessions.iter().any(|s| keep(Some(s)))
        });
    }

    let github = if !request.github {
        None
    } else if unknowns.iter().any(|reading| {
        matches!(
            reading.scope.as_str(),
            "work" | "vapor.db" | "prs" | "pr_revivals" | "landings" | "missions"
        )
    }) {
        unknowns.push(unknown_ownership());
        None
    } else {
        let reading = read_github();
        if reading.is_none() {
            unknowns.push(SweepUnknown {
                scope: "github".into(),
                reason: "Vapor could not read every open PR. Check GitHub CLI access and the limit of 2,000 open PRs.".into(),
            });
        }
        reading
    };
    unknowns.extend(git.unknowns);
    let input = SweepInput {
        now_secs: now,
        since_secs: request.since_secs,
        stale_after_secs: request.stale_after_secs,
        exclude_session: request.exclude_session.clone(),
        include_missions: request.include_missions,
        rex_status,
        network,
        sessions,
        worktrees: git.roots,
        prs,
        revivals,
        github,
        work_prs: work.prs,
        landings,
        work: work.work,
        upgrades: work.upgrades,
        unknowns,
        worktrees_unreadable: git.unreadable,
        worktrees_skipped: git.skipped,
        truncated: truncated || git.truncated,
        worker_reports_known,
    };
    evaluate_session_sweep(&input)
}

#[derive(Default)]
struct Inspections {
    folders: HashMap<PathBuf, Option<String>>,
    // At most MAX_WORKTREES entries. The classifier builds the ordered index.
    roots: Vec<WorktreeFact>,
    unknowns: Vec<SweepUnknown>,
    unreadable: usize,
    skipped: usize,
    truncated: bool,
}

impl Inspections {
    fn has_root(&self, root: &str) -> bool {
        self.roots.iter().any(|wt| wt.evidence.root == root)
    }

    fn inspect(
        &mut self,
        folder: &Path,
        mission: Option<(String, String, Option<String>)>,
        deadline: Instant,
    ) {
        if self.folders.contains_key(folder) {
            return;
        }
        let found = self.check(folder, mission, deadline);
        let root = match found {
            Ok(root) => root,
            Err(reason) => {
                self.unreadable += 1;
                self.unknowns.push(SweepUnknown {
                    scope: folder.to_string_lossy().into_owned(),
                    reason,
                });
                None
            }
        };
        self.folders.insert(folder.to_path_buf(), root);
    }

    fn check(
        &mut self,
        folder: &Path,
        mission: Option<(String, String, Option<String>)>,
        deadline: Instant,
    ) -> Result<Option<String>, String> {
        let dot = dot_git(folder).map_err(|e| format!("Could not check Git folder: {e}"))?;
        if dot.is_none() && mission.is_none() {
            return Ok(None);
        }
        let has_own_git = dot.as_deref().and_then(Path::parent) == Some(folder);
        let root = if mission.is_some() {
            folder
        } else {
            dot.as_deref().and_then(Path::parent).unwrap_or(folder)
        };
        let name = root.to_str().ok_or("Git folder is not UTF-8.")?;
        if self.has_root(name) {
            return Ok(Some(name.into()));
        }
        // [shepherd.disk] Reaching the time or count limit is no evidence
        // of a Git failure. Report the boundary once and count each skip.
        if self.truncated
            || self.roots.len() + self.unreadable >= MAX_WORKTREES
            || Instant::now() >= deadline
        {
            if !self.truncated {
                self.unknowns.push(SweepUnknown {
                    scope: folder.to_string_lossy().into_owned(),
                    reason: "Skipped Git inspection after reaching the sweep budget.".into(),
                });
                self.truncated = true;
            }
            self.skipped += 1;
            return Ok(None);
        }
        let mut wt = if mission.is_some() && !has_own_git {
            // A missing worker .git must never attribute a parent repository to the mission.
            WorktreeFact {
                evidence: WorktreeEvidence {
                    root: folder.to_string_lossy().into_owned(),
                    error: Some("Missing .git metadata in mission worktree.".into()),
                    ..WorktreeEvidence::default()
                },
                ..WorktreeFact::default()
            }
        } else {
            inspect_worktree(root, mission.is_some(), deadline)?
        };
        if let Some((id, worker, status)) = mission {
            wt.vapor_mission_id = Some(id);
            wt.vapor_worker_name = Some(worker);
            wt.mission_status = status;
        }
        if root.join(".gitmodules").exists() {
            self.unknowns.push(SweepUnknown {
                scope: name.into(),
                reason: "Check changes inside each submodule separately.".into(),
            });
        }
        self.roots.push(wt);
        Ok(Some(name.into()))
    }
}

pub(crate) fn run_git(folder: &Path, args: &[&str], deadline: Instant) -> Result<String, String> {
    git_command(folder, args, deadline, false)
}

pub(crate) fn git_command(
    folder: &Path,
    args: &[&str],
    deadline: Instant,
    strict: bool,
) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args([
        "--no-optional-locks",
        "--no-replace-objects",
        "--no-pager",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
    ])
    .current_dir(folder)
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("GIT_NO_LAZY_FETCH", "1")
    .env("GIT_ALLOW_PROTOCOL", "")
    .env_remove("GIT_DIR")
    .env_remove("GIT_WORK_TREE")
    .env_remove("GIT_INDEX_FILE")
    .env_remove("GIT_COMMON_DIR");
    cmd.args(args);
    let start = Instant::now();
    if start >= deadline {
        return Err("Git inspection timed out.".into());
    }
    let end = deadline.min(start + GIT_CMD_TIMEOUT);
    let out = capture(&mut cmd, GIT_MAX_OUTPUT, || Instant::now() >= end)
        .map_err(|e| format!("Git inspection failed: {e}"))?;
    if !out.status.success() || (strict && !out.stderr.is_empty()) {
        // Git errors can quote private paths, remote URLs, and config values.
        return Err(format!("Git inspection failed with {}.", out.status));
    }
    String::from_utf8(out.stdout).map_err(|_| "Git output is not UTF-8.".into())
}

pub(crate) fn filter_overrides(
    root: &Path,
    deadline: Instant,
    strict: bool,
) -> Result<(Vec<String>, bool), String> {
    // Read names only. Status can otherwise start a configured filter when
    // checking modified files. Never recurse into independently configured submodules.
    let config = git_command(
        root,
        &["config", "--null", "--name-only", "--list"],
        deadline,
        strict,
    )?;
    let mut overrides = Vec::new();
    let mut has_remote = false;
    for key in config.split_terminator('\0') {
        has_remote |= key.starts_with("remote.") && key.ends_with(".url");
        if key.starts_with("filter.") && (key.ends_with(".clean") || key.ends_with(".process")) {
            if key.contains('=') {
                return Err("Cannot disable a Git filter with this name.".into());
            }
            overrides.push(format!("{key}="));
            if let Some((filter, _)) = key.rsplit_once('.') {
                overrides.push(format!("{filter}.required=false"));
            }
        }
    }
    Ok((overrides, has_remote))
}

fn inspect_worktree(
    root: &Path,
    check_ignored: bool,
    deadline: Instant,
) -> Result<WorktreeFact, String> {
    let top = run_git(root, &["rev-parse", "--show-toplevel"], deadline)?;
    if top.strip_suffix('\n') != root.to_str() {
        return Err("Git reported a different worktree.".into());
    }
    let (overrides, has_remote) = filter_overrides(root, deadline, false)?;
    let mut args = Vec::new();
    for key in &overrides {
        args.extend(["-c", key.as_str()]);
    }
    args.extend([
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
        "--ahead-behind",
        "--untracked-files=normal",
        "--ignore-submodules=dirty",
    ]);
    if check_ignored {
        args.push("--ignored=matching");
    }
    let raw_status = run_git(root, &args, deadline)?;

    let mut evidence = WorktreeEvidence {
        root: root.to_string_lossy().into_owned(),
        ..WorktreeEvidence::default()
    };
    let mut head_sha: Option<String> = None;

    // Parse porcelain=v2 -z records (rename entries `2 ` have an extra NUL-terminated path).
    let mut parts = raw_status.split('\0');
    while let Some(entry) = parts.next() {
        if entry.is_empty() {
            continue;
        }
        if let Some(oid) = entry.strip_prefix("# branch.oid ") {
            if oid == "(initial)" {
                evidence.unborn_head = true;
            } else if !oid.is_empty() {
                head_sha = Some(oid.to_owned());
            }
        } else if let Some(head) = entry.strip_prefix("# branch.head ") {
            if head == "(detached)" {
                evidence.detached = true;
            } else if !head.is_empty() {
                evidence.branch = Some(head.to_owned());
            }
        } else if let Some(upstream) = entry.strip_prefix("# branch.upstream ") {
            if !upstream.is_empty() {
                evidence.has_upstream = true;
            }
        } else if let Some(ab) = entry.strip_prefix("# branch.ab ") {
            if let Some(ahead) = ab
                .split_whitespace()
                .next()
                .and_then(|s| s.strip_prefix('+'))
                .and_then(|n| n.parse::<usize>().ok())
            {
                evidence.ahead_of_upstream = ahead;
            }
        } else if entry.starts_with("1 ") || entry.starts_with("u ") {
            evidence.dirty_tracked += 1;
        } else if entry.starts_with("2 ") {
            evidence.dirty_tracked += 1;
            // Skip original source path of a rename/copy entry.
            let _ = parts.next();
        } else if let Some(path) = entry.strip_prefix("? ") {
            if !is_finder_junk(root, path) {
                evidence.untracked += 1;
            }
        } else if let Some(path) = entry.strip_prefix("! ")
            && check_ignored
            && evidence.kept_ignored.is_none()
            && !crate::missions::in_cache(root, Path::new(path))
        {
            evidence.kept_ignored = Some(path.to_owned());
        }
    }

    if !evidence.unborn_head {
        evidence.has_remote = has_remote;
        if let Some(base) = detect_base_ref(root, deadline)? {
            let on_default = evidence
                .branch
                .as_deref()
                .is_some_and(|b| is_same_default_branch(b, &base));
            evidence.base_ref = Some(short_ref_name(&base).to_owned());
            if on_default {
                // Local default branch without an upstream ref can still have unpushed commits
                // ahead of the remote default branch.
                if !evidence.has_upstream && base.starts_with("refs/remotes/") {
                    let range = format!("{base}..HEAD");
                    let count_str = run_git(root, &["rev-list", "--count", &range], deadline)?;
                    if let Ok(ahead) = count_str.trim().parse::<usize>()
                        && ahead > 0
                    {
                        evidence.has_upstream = true;
                        evidence.ahead_of_upstream = ahead;
                    }
                }
            } else {
                let range = format!("{base}..HEAD");
                let count_str = run_git(root, &["rev-list", "--count", &range], deadline)?;
                if let Ok(ahead) = count_str.trim().parse::<usize>() {
                    evidence.ahead_of_base = ahead;
                    if ahead > 0 && ahead <= MAX_CHERRY_COMMITS {
                        let cherry = run_git(root, &["cherry", &base, "HEAD"], deadline)?;
                        // A merge commit omitted by git cherry can contain its own changes.
                        evidence.merged_by_patch_id = cherry.lines().count() == ahead
                            && cherry.lines().all(|line| line.starts_with("- "));
                    }
                }
            }
        }
    }

    Ok(WorktreeFact {
        evidence,
        head_sha,
        vapor_mission_id: None,
        vapor_worker_name: None,
        mission_status: None,
        in_scope: true,
    })
}

fn is_finder_junk(root: &Path, path: &str) -> bool {
    Path::new(path)
        .file_name()
        .is_some_and(|name| name == ".DS_Store")
        && root
            .join(path)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
}

pub(crate) fn detect_base_ref(root: &Path, deadline: Instant) -> Result<Option<String>, String> {
    const BASES: [&str; 4] = [
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
        "refs/heads/main",
        "refs/heads/master",
    ];
    let mut args = vec![
        "for-each-ref",
        "--format=%(refname) %(symref)",
        "refs/remotes/origin/HEAD",
    ];
    args.extend(BASES);
    let refs = run_git(root, &args, deadline)?;
    for line in refs.lines() {
        if let Some(name) = line.strip_prefix("refs/remotes/origin/HEAD refs/remotes/origin/") {
            return Ok(Some(format!("refs/remotes/origin/{name}")));
        }
    }
    Ok(BASES
        .into_iter()
        .find(|base| {
            refs.lines()
                .any(|line| line.split_once(' ').is_some_and(|(name, _)| name == *base))
        })
        .map(str::to_owned))
}

fn short_ref_name(full: &str) -> &str {
    full.strip_prefix("refs/remotes/")
        .or_else(|| full.strip_prefix("refs/heads/"))
        .unwrap_or(full)
}

fn is_same_default_branch(branch: &str, base_ref: &str) -> bool {
    let base_branch = base_ref
        .strip_prefix("refs/remotes/origin/")
        .or_else(|| base_ref.strip_prefix("refs/heads/"))
        .unwrap_or(base_ref);
    branch == base_branch
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use vapor_proto::shepherd_sweep::{SweepKind, SweepReason, SweepSeverity};
    use vapor_proto::{
        ProviderKind, SessionId, TaskOrigin, TaskRecord, TaskState, TrackedPrAction, TrackedPrKind,
        TrackedPrRecord,
    };

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed in {}", dir.display());
    }

    fn init_repo(dir: &Path) {
        git(dir, &["init", "-b", "main"]);
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        git(dir, &["add", "README.md"]);
        git(dir, &["commit", "-m", "init"]);
    }

    fn test_daemon(dir: &Path) -> DaemonState {
        let pool = dir.join(".config/vapor/pool.json");
        std::fs::create_dir_all(pool.parent().unwrap()).unwrap();
        let state = DaemonState::load_or_new(Default::default(), Some(pool), None)
            .unwrap()
            .with_home_dir(dir.to_path_buf());
        let _ = state.vapor_store().unwrap();
        state
    }

    fn task(state: &DaemonState, id: &str, cwd: &Path, state_val: TaskState) -> TaskRecord {
        let now = DaemonState::now_secs();
        TaskRecord {
            id: id.into(),
            prompt: "private user prompt that must never appear in sweep output".into(),
            title: format!("Title {id}"),
            provider: ProviderKind::Codex,
            cwd: cwd.to_string_lossy().into_owned(),
            project: "proj".into(),
            rex_session: "group-1".into(),
            rex_window: Some("win-1".into()),
            rex_block: Some(format!("block-{id}")),
            account_id: None,
            session_id: Some(SessionId(format!("vapor-{id}"))),
            pid: Some(999_999),
            state: state_val,
            headline: String::new(),
            created_at_secs: now.saturating_sub(600),
            updated_at_secs: now.saturating_sub(120),
            host_id: Some(state.host_id().clone()),
            tier: None,
            model: None,
            attention: None,
            origin: TaskOrigin::Dispatch,
            facets: Default::default(),
        }
    }

    // [work.request]
    #[test]
    fn sweep_lists_unresolved_followups_without_quoting_or_closing_them() {
        use vapor_core::work::{Actor, update};
        use vapor_proto::work::{Answer, Edit, Followup};
        let dir = crate::TempDir::new("sweep-work");
        let state = test_daemon(&dir);
        let db = state.vapor_store().unwrap();
        let folder = dir.to_str().unwrap();
        let project = vapor_field::project(folder).unwrap();
        let answer = Answer {
            source: None,
            items: vec![
                Followup {
                    action: "Inspect the private draft.".into(),
                    wait: None,
                },
                Followup {
                    action: "Rename the private project.".into(),
                    wait: Some("private grant".into()),
                },
            ],
        };
        db.work_followups("writer", &project, &answer, 1).unwrap();
        let rows = db.work_list(None).unwrap();
        let mut request = SessionSweepRequest {
            folder: Some(folder.into()),
            ..Default::default()
        };
        let report = collect_and_evaluate(&state, &request);
        assert_eq!(report.findings.len(), 2);
        assert!(
            report
                .findings
                .iter()
                .any(|i| i.kind == SweepKind::BlockedWork)
        );
        assert!(
            report
                .findings
                .iter()
                .any(|i| i.kind == SweepKind::UnfinishedWork)
        );
        let json = serde_json::to_string(&report.findings).unwrap();
        for hidden in ["private", "writer", "followup-"] {
            assert!(!json.contains(hidden));
        }
        assert_eq!(db.work_list(None).unwrap(), rows);
        request.exclude_session = Some("writer".into());
        assert!(collect_and_evaluate(&state, &request).findings.is_empty());
        request.exclude_session = None;
        request.folder = Some(dir.join(".config").to_string_lossy().into_owned());
        assert!(collect_and_evaluate(&state, &request).findings.is_empty());
        let row = rows.iter().find(|r| r.wait.is_none()).unwrap();
        let actor = Actor::Session("writer");
        let finish = Edit::Finish {
            result: "Verified the draft.".into(),
        };
        db.work_change(
            row.id,
            row.revision,
            &actor.name(),
            &finish,
            2,
            None,
            None,
            |r| update(r, actor, &finish, &[]),
        )
        .unwrap();
        let report = collect_and_evaluate(&state, &SessionSweepRequest::default());
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].kind, SweepKind::BlockedWork);
    }

    // [work.request] A receipt for the reviewed commit removes a blocker.
    // Neither that receipt nor a merge for a different head closes the work.
    #[test]
    fn a_merge_only_unblocks_the_matching_reviewed_work() {
        use vapor_core::work::{Actor, update};
        use vapor_proto::work::{Edit, Goal, Record, Subject};
        use vapor_store::landings::{LandingSave, NewLanding};

        let dir = crate::TempDir::new("sweep-merge");
        let state = test_daemon(&dir);
        let db = state.vapor_store().unwrap();
        let folder = dir.to_str().unwrap();
        let owner = Subject::Session("writer".into());
        let head = "a".repeat(40);
        let url = "https://example.test/org/app/pull/1";
        let row = db
            .work_start_until(
                &owner,
                &vapor_field::project(folder).unwrap(),
                "draft",
                "Draft",
                "Review",
                1,
                folder,
                Some(Goal::Merged),
            )
            .unwrap();
        let edit = |row: Record, actor: Actor, change: Edit| {
            db.work_change(
                row.id,
                row.revision,
                &actor.name(),
                &change,
                row.updated + 1,
                None,
                None,
                |r| update(r, actor, &change, &[]),
            )
            .unwrap()
        };
        let row = edit(
            row,
            Actor::Session("writer"),
            Edit::Target {
                head: head.clone(),
                reviewer: "peer".into(),
                url: Some(url.into()),
            },
        );
        let row = edit(
            row,
            Actor::Session("peer"),
            Edit::Review {
                head: head.clone(),
                pass: true,
                finding: "Tested.".into(),
            },
        );
        db.landing_register(
            &NewLanding {
                id: "draft",
                host: &state.host_id().0,
                repo: "org/app",
                pr: 1,
                url,
                merge: false,
                merge_method: "squash",
                upgrade_merge: false,
                preserve_merge: true,
                phase: "checking",
                state_json: "{}",
                session: None,
            },
            10,
        )
        .unwrap();
        for (observed, kind) in [
            ("b".repeat(40), SweepKind::BlockedWork),
            (head.clone(), SweepKind::UnfinishedWork),
        ] {
            let receipt = serde_json::json!({
                "repo":"org/app", "pr":1, "url":url, "phase":"merged",
                "head_sha":head, "merged_head":observed, "merge_commit":"c".repeat(40)
            });
            assert!(
                db.landing_save(
                    &LandingSave {
                        id: "draft",
                        phase: "merged",
                        head_sha: Some(&head),
                        merge_sha: None,
                        state_json: &receipt.to_string(),
                        next_poll: None,
                    },
                    11
                )
                .unwrap()
            );
            let report = collect_and_evaluate(&state, &SessionSweepRequest::default());
            assert_eq!(report.findings.len(), 1);
            assert_eq!(report.findings[0].kind, kind);
            assert_eq!(db.work_get(row.id).unwrap(), row);
        }
    }

    // [work.request] Survey the store without the runner, even after
    // the owner exits. An ordinary progress edit cannot reset a claim's age.
    #[test]
    fn upgrade_findings_are_scoped_read_only_and_omit_runner_details() {
        use vapor_core::work::{Actor, update_at};
        use vapor_proto::work::{Edit, Subject, UpgradeEdit as Change, UpgradePlan};
        let dir = crate::TempDir::new("sweep-upgrade");
        let state = test_daemon(&dir);
        let db = state.vapor_store().unwrap();
        let folder = dir.to_str().unwrap();
        let project = vapor_field::project(folder).unwrap();
        let mut row = db
            .work_start(
                &Subject::Session("writer".into()),
                &project,
                "build",
                "private title",
                "private next",
                1,
                folder,
            )
            .unwrap();
        let plan = UpgradePlan {
            runner: "private-runner".into(),
            from: "a".repeat(64),
            to: "b".repeat(64),
            image: "c".repeat(64),
            plan: "d".repeat(64),
        };
        let owner = Actor::Session("writer");
        let job = "1234567890abcdef1234567890abcdef";
        let upgrade = |change| Edit::Upgrade { change };
        let apply = |row: &vapor_proto::work::Record, who: Actor, edit: Edit| {
            let now = row.updated + 1;
            db.work_change(
                row.id,
                row.revision,
                &who.name(),
                &edit,
                now,
                None,
                None,
                |r| update_at(r, who, &edit, &[], now, job),
            )
            .unwrap()
        };
        row = apply(&row, owner, upgrade(Change::Propose { plan }));
        row = apply(
            &row,
            Actor::Person,
            upgrade(Change::Authorize {
                public_key: "e".repeat(64),
            }),
        );
        let mut request = SessionSweepRequest {
            folder: Some(folder.into()),
            ..Default::default()
        };
        assert_eq!(
            collect_and_evaluate(&state, &request).findings[0].kind,
            SweepKind::ExpiredUpgrade
        );
        row = apply(
            &row,
            owner,
            upgrade(Change::Claim {
                signature: "f".repeat(128),
            }),
        );
        let claimed_at = row.updated;
        row = apply(
            &row,
            owner,
            Edit::Progress {
                next: "private status".into(),
            },
        );
        let report = collect_and_evaluate(&state, &request);
        assert_eq!(report.findings.len(), 1);
        let item = &report.findings[0];
        assert_eq!(item.kind, SweepKind::StalledUpgrade);
        assert_eq!(item.age_secs, report.checked_at_secs - claimed_at);
        let json = serde_json::to_string(item).unwrap();
        for hidden in ["writer", "private", job, &"e".repeat(64), &"b".repeat(64)] {
            assert!(!json.contains(hidden));
        }
        assert_eq!(db.work_get(row.id).unwrap(), row);
        let mut linked = row.clone();
        linked.owner = Subject::Mission("release".into());
        let caller = task(&state, "writer", &dir, TaskState::Idle);
        request.exclude_session = Some("vapor-writer".into());
        assert!(
            work_facts(
                &[(row.clone(), Default::default())],
                &[caller],
                &request,
                row.updated
            )
            .unwrap()
            .upgrades
            .is_empty()
        );
        request.exclude_session = None;
        request.include_missions = false;
        assert!(
            work_facts(&[(linked, Default::default())], &[], &request, row.updated)
                .unwrap()
                .upgrades
                .is_empty()
        );
        request.folder = Some(dir.join(".config").to_str().unwrap().into());
        assert!(collect_and_evaluate(&state, &request).findings.is_empty());
        apply(
            &row,
            Actor::Person,
            upgrade(Change::Inconclusive {
                reason: "Missing report".into(),
            }),
        );
        assert!(
            collect_and_evaluate(&state, &SessionSweepRequest::default())
                .findings
                .is_empty()
        );
    }

    // [shepherd.disk] [limit.other-client] The old wrapper used the same error
    // for a lost handoff and a queued message. Only the former changed clients.
    #[test]
    fn sweep_finds_a_handoff_that_timed_out_after_a_switch() {
        use vapor_proto::{
            AccountId, AttentionKind, HandoffReceipt, LimitProgress, PoolEvent, SessionActivity,
            SwapEpoch, TaskAttention,
        };

        let dir = crate::TempDir::new("sweep-handoff");
        let state = test_daemon(&dir);
        let mut waiting = task(&state, "moved", &dir, TaskState::Waiting);
        let session = waiting.session_id.clone().unwrap();
        let from = AccountId("claude:first".into());
        let to = AccountId("codex:second".into());
        let now = DaemonState::now_secs();
        let switched = now - 605;
        let seen = switched - 3;
        waiting.created_at_secs = seen - 100;
        waiting.updated_at_secs = now - 5;
        waiting.pid = None;
        waiting.account_id = Some(to.clone());
        waiting.attention = Some(TaskAttention {
            kind: AttentionKind::Error,
            message: "Vapor couldn't confirm delivery after ten minutes. Check the last turn and the draft before continuing.".into(),
            since_secs: now - 5,
        });
        state.hold_tasks().upsert(waiting.clone());
        let request = SessionSweepRequest::default();
        let sweep = || collect_and_evaluate(&state, &request);
        assert!(sweep().findings.is_empty());
        let db = state.vapor_store().unwrap();
        let mut progress = LimitProgress {
            seen_at_secs: seen,
            from_account: Some(from.clone()),
            provider: Some(ProviderKind::Claude),
            ..Default::default()
        };
        db.observe_session_limit(
            &PoolEvent::LimitHit {
                session_id: session.clone(),
                account_id: from.clone(),
                provider: ProviderKind::Claude,
                reason: "weekly limit".into(),
                resolved_by_reset: false,
            },
            Some(&progress),
            seen,
        )
        .unwrap();
        db.observe_session_limit(
            &PoolEvent::HandoffCommitted(HandoffReceipt {
                session_id: session.clone(),
                swap_epoch: SwapEpoch(1),
                from_account: from,
                to_account: to,
                to_provider: ProviderKind::Codex,
                committed_at_secs: switched,
                reason: None,
            }),
            Some(&progress),
            switched,
        )
        .unwrap();
        db.expire_session_limits(now).unwrap();
        let before = db.session_limits(None, seen, now).unwrap();
        let report = sweep();
        let [item] = report.findings.as_slice() else {
            panic!("{report:?}");
        };
        assert_eq!(item.kind.as_str(), "stalled_handoff");
        assert_eq!(item.severity, SweepSeverity::High);
        assert_eq!(item.session_id.as_deref(), Some("moved"));
        assert!(item.next_step.contains("draft"));
        assert_eq!(db.session_limits(None, seen, now).unwrap(), before);
        // A queued message can time out on that very same login before a reply.
        for message in [
            vapor_proto::MESSAGE_TIMEOUT,
            "Text that Vapor typed waits in the editor. Press Enter to send it.",
        ] {
            let mut queued = waiting.clone();
            queued.attention.as_mut().unwrap().message = message.into();
            state.hold_tasks().upsert(queued);
            assert!(sweep().findings.is_empty());
        }
        state.hold_tasks().upsert(waiting.clone());
        progress.first_answer_at_secs = Some(now);
        db.observe_session_limit(
            &PoolEvent::SessionStatus {
                session_id: session,
                activity: SessionActivity::Idle,
                attention: None,
                detail: None,
            },
            Some(&progress),
            now,
        )
        .unwrap();
        assert!(
            sweep().findings.is_empty(),
            "a late answer settles the move"
        );

        // A new wrapper can tell a handoff from other messages directly.
        // OpenCode has no subscription lease or HandoffCommitted event.
        waiting.account_id = Some(AccountId("opencode".into()));
        waiting.provider = ProviderKind::Claude;
        waiting.session_id = Some(SessionId("paid".into()));
        waiting.attention.as_mut().unwrap().message =
            "Handoff timed out. OpenCode hasn't sent the request.".into();
        state.hold_tasks().upsert(waiting.clone());
        let report = sweep();
        assert_eq!(report.findings[0].kind.as_str(), "stalled_handoff");
        assert_eq!(report.findings[0].severity, SweepSeverity::High);
        waiting.account_id = Some(AccountId("antigravity:first".into()));
        waiting.provider = ProviderKind::Antigravity;
        waiting.attention.as_mut().unwrap().message = vapor_proto::HANDOFF_WAITING.into();
        state.hold_tasks().upsert(waiting.clone());
        assert_eq!(sweep().findings[0].kind.as_str(), "stalled_handoff");
        waiting.attention.as_mut().unwrap().message =
            "Handoff timed out. Vapor didn't press Enter. Check the draft. If missing, ask for a recap of /private/data.json".into();
        waiting.session_id = Some(SessionId("vapor-new".into()));
        state.hold_tasks().upsert(waiting.clone());
        let report = sweep();
        assert_eq!(report.findings[0].kind.as_str(), "stalled_handoff");
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains("/private/data.json")
        );
        // The original stays at its limit when no private draft can be verified.
        for notice in [
            vapor_proto::HANDOFF_NOT_SHOWN,
            "Codex didn't confirm the handoff draft. The session stayed on its original login.",
        ] {
            let attention = waiting.attention.as_mut().unwrap();
            attention.kind = AttentionKind::Limit;
            attention.message = format!("Weekly limit. {notice}");
            state.hold_tasks().upsert(waiting.clone());
            assert_eq!(sweep().findings[0].kind.as_str(), "stalled_handoff");
        }
        waiting.state = TaskState::Idle;
        waiting.attention = None;
        state.hold_tasks().upsert(waiting);
        assert!(sweep().findings.is_empty());
    }

    // [shepherd.disk] [limit.switch] A cancelled switch can leave the original
    // client idle with no worktree changes or open pull requests.
    #[test]
    fn sweep_reports_an_idle_session_after_a_cancelled_switch_until_it_answers() {
        use vapor_proto::{
            AccountId, LimitProgress, PoolEvent, SessionActivity, SwitchMissed, SwitchMissedWhy,
        };

        let dir = crate::TempDir::new("sweep-limit");
        let state = test_daemon(&dir);
        let mut idle = task(&state, "idle", &dir, TaskState::Idle);
        let account = AccountId("codex:private-login".into());
        let session = idle.session_id.clone().unwrap();
        idle.account_id = Some(account.clone());
        idle.pid = None;
        let seen = idle.updated_at_secs - 30;
        state.hold_tasks().upsert(idle);
        let mut progress = LimitProgress {
            seen_at_secs: seen,
            from_account: Some(account.clone()),
            provider: Some(ProviderKind::Codex),
            ..Default::default()
        };
        let db = state.vapor_store().unwrap();
        let status = PoolEvent::SessionStatus {
            session_id: session.clone(),
            activity: SessionActivity::Idle,
            attention: None,
            detail: None,
        };
        let now = DaemonState::now_secs();
        db.observe_session_limit(
            &PoolEvent::LimitHit {
                session_id: session.clone(),
                account_id: account.clone(),
                provider: ProviderKind::Codex,
                reason: "Codex usage limit reached".into(),
                resolved_by_reset: false,
            },
            Some(&progress),
            seen,
        )
        .unwrap();
        db.observe_session_limit(
            &PoolEvent::SwitchMissed(SwitchMissed {
                session_id: session.clone(),
                account_id: account,
                provider: ProviderKind::Codex,
                to_account: None,
                why: SwitchMissedWhy::Record,
                at_secs: seen + 30,
            }),
            None,
            seen + 30,
        )
        .unwrap();
        db.observe_session_limit(&status, Some(&progress), seen + 30)
            .unwrap();

        let request = SessionSweepRequest {
            stale_after_secs: 60,
            ..Default::default()
        };
        let before = db.session_limits(None, seen, now).unwrap();
        let report = collect_and_evaluate(&state, &request);
        let [item] = report.findings.as_slice() else {
            panic!("{report:?}");
        };
        assert_eq!(item.kind.as_str(), "stalled_limit");
        assert_eq!(item.session_id.as_deref(), Some("idle"));
        assert_eq!(item.severity, SweepSeverity::High);
        assert!(
            !serde_json::to_string(&report)
                .unwrap()
                .contains("private-login")
        );
        assert_eq!(db.session_limits(None, seen, now).unwrap(), before);
        let excluded = SessionSweepRequest {
            exclude_session: Some(session.0),
            ..request.clone()
        };
        assert!(collect_and_evaluate(&state, &excluded).findings.is_empty());

        let settings = dir.join(vapor_proto::settings::Saved::FILE);
        std::fs::write(&settings, r#"{"switch-logins":false}"#).unwrap();
        assert!(collect_and_evaluate(&state, &request).findings.is_empty());
        std::fs::write(&settings, "{}").unwrap();
        assert_eq!(collect_and_evaluate(&state, &request).findings.len(), 1);
        progress.first_answer_at_secs = Some(now);
        db.observe_session_limit(&status, Some(&progress), now)
            .unwrap();
        assert!(collect_and_evaluate(&state, &request).findings.is_empty());
    }

    // [shepherd.disk]
    #[test]
    fn sweep_reports_an_unreadable_limit_history_once() {
        let dir = crate::TempDir::new("sweep-limit-unknown");
        let state = test_daemon(&dir);
        for id in ["first", "second"] {
            let mut idle = task(&state, id, &dir, TaskState::Idle);
            idle.account_id = Some(vapor_proto::AccountId("codex:test".into()));
            idle.pid = None;
            state.hold_tasks().upsert(idle);
        }
        vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap())
            .unwrap()
            .execute(
                "ALTER TABLE session_limit_history RENAME TO unavailable",
                [],
            )
            .unwrap();
        let request = SessionSweepRequest {
            stale_after_secs: 60,
            ..Default::default()
        };
        let report = collect_and_evaluate(&state, &request);
        assert_eq!(
            report
                .unknowns
                .iter()
                .filter(|u| u.scope == "session_limits")
                .count(),
            1
        );
        assert!(report.findings.is_empty());
    }

    // [shepherd.disk] A late message needs a different remedy from an open PR.
    #[test]
    fn a_merge_notice_waiting_overnight_is_reported_only_to_its_idle_recipient() {
        use vapor_store::landings::{InboxPut, LandingSave, NewLanding};
        let dir = crate::TempDir::new("sweep-merge");
        let state = test_daemon(&dir);
        let now = DaemonState::now_secs();
        let before = now - 12 * 3600;
        let mut watcher = task(&state, "watcher", &dir, TaskState::Idle);
        watcher.pid = None;
        watcher.updated_at_secs = before;
        state.hold_tasks().upsert(watcher);
        let db = state.vapor_store().unwrap();
        db.landing_register(
            &NewLanding {
                id: "done",
                host: &state.host_id().0,
                repo: "example/repo",
                pr: 7,
                url: "https://github.com/example/repo/pull/7",
                merge: false,
                merge_method: "squash",
                upgrade_merge: false,
                preserve_merge: false,
                phase: "checking",
                state_json: "{}",
                session: Some(("watcher", Some("vapor-watcher"))),
            },
            before,
        )
        .unwrap();
        db.landing_save(
            &LandingSave {
                id: "done",
                phase: "merged",
                head_sha: None,
                merge_sha: None,
                state_json: "{}",
                next_poll: None,
            },
            before + 1,
        )
        .unwrap();
        let sweep = || collect_and_evaluate(&state, &SessionSweepRequest::default());
        assert!(sweep().findings.is_empty());
        db.inbox_put(
            &InboxPut {
                id: "landing/done/merged/to/watcher",
                session: "watcher",
                wrapper_session: "vapor-watcher",
                source: "landing",
                text: "Private notice.",
            },
            before + 2,
        )
        .unwrap();
        let report = sweep();
        let [finding] = report.findings.as_slice() else {
            panic!("{report:?}")
        };
        assert_eq!(finding.session_id.as_deref(), Some("watcher"));
        assert!(finding.next_step.contains("merged") && !finding.next_step.contains("Private"));
        let mut watcher = state.get_task("watcher").unwrap();
        let original = watcher.clone();
        watcher.session_id = Some(vapor_proto::SessionId("replacement".into()));
        state.hold_tasks().upsert(watcher);
        assert!(sweep().findings.is_empty());
        state.hold_tasks().upsert(original);
        assert!(
            db.waiting_merge_receipts(&state.host_id().0, before + 1, 10)
                .unwrap()
                .is_empty()
        );
        let (id, _) = db.inbox_claim("vapor-watcher", now).unwrap().unwrap();
        assert_eq!(sweep().findings.len(), 1);
        assert!(db.inbox_settle("vapor-watcher", &id, "sent", now).unwrap());
        assert!(sweep().findings.is_empty());
    }

    // [shepherd.disk]
    #[test]
    fn sweep_reports_the_retry_to_its_idle_conversation_only() {
        use vapor_core::landing::{LandingState, RERUN_PASSED};
        use vapor_store::landings::NewLanding;

        let dir = crate::TempDir::new("sweep-retry");
        let state = test_daemon(&dir);
        let mut watcher = task(&state, "watcher", &dir, TaskState::Idle);
        watcher.pid = None;
        watcher.updated_at_secs = DaemonState::now_secs() - 3600;
        state.hold_tasks().upsert(watcher);
        let db = state.vapor_store().unwrap();
        let now = DaemonState::now_secs();
        let mut landing = LandingState::new(
            "example/repo",
            7,
            "https://github.com/example/repo/pull/7",
            true,
            now,
        );
        landing.phase = vapor_proto::LandingPhase::Failed;
        landing.detail = format!("{RERUN_PASSED}; no live session to message");
        let (before, _) = db
            .landing_register(
                &NewLanding {
                    id: "retry",
                    host: &state.host_id().0,
                    repo: &landing.repo,
                    pr: landing.pr,
                    url: &landing.url,
                    merge: true,
                    merge_method: "squash",
                    upgrade_merge: false,
                    preserve_merge: false,
                    phase: landing.phase.as_str(),
                    state_json: &serde_json::to_string(&landing).unwrap(),
                    session: Some(("watcher", Some("vapor-watcher"))),
                },
                now,
            )
            .unwrap();
        let sweep = || collect_and_evaluate(&state, &SessionSweepRequest::default());
        let report = sweep();
        let [finding] = report.findings.as_slice() else {
            panic!("{report:?}")
        };
        assert_eq!(finding.kind, SweepKind::StalledLanding);
        assert_eq!(finding.session_id.as_deref(), Some("watcher"));
        assert!(finding.next_step.contains("passed"));
        assert_eq!(db.landing("retry").unwrap().unwrap(), before);

        db.inbox_reset("vapor-watcher", Some("watcher"), now)
            .unwrap();
        let report = sweep();
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].kind, SweepKind::StalledLanding);
        assert!(report.findings[0].session_id.is_none());
    }

    // [shepherd.disk]
    #[test]
    fn sweep_detects_closed_rex_pane_with_dirty_unmerged_branch_and_missing_folder() {
        let dir = crate::TempDir::new("sweep-git");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        // Create a feature branch with an unmerged commit and uncommitted edits.
        git(&repo, &["checkout", "-b", "feat/lost-work"]);
        std::fs::write(repo.join("work.txt"), "unfinished\n").unwrap();
        git(&repo, &["add", "work.txt"]);
        git(&repo, &["commit", "-m", "wip"]);
        std::fs::write(repo.join("work.txt"), "dirty edit\n").unwrap();
        std::fs::write(repo.join("scratch.txt"), "untracked\n").unwrap();

        let state = test_daemon(&dir);
        let mut closed = task(&state, "t-closed", &repo, TaskState::Exited);
        closed.headline = crate::tasks::CLOSED_IN_REX.into();
        closed.facets.insert(
            NATIVE_SESSION_FACET.into(),
            serde_json::json!({"id": "conv-1", "account_id": "codex:a"}),
        );

        let missing_dir = dir.join("deleted-worktree");
        let mut missing = task(&state, "t-missing", &missing_dir, TaskState::Failed);
        missing.headline = "Cut off".into();
        missing.facets.insert(
            LOST_FACET.into(),
            serde_json::json!({"at": 1, "working": true}),
        );

        {
            let mut tasks = state.hold_tasks();
            tasks.upsert(closed);
            tasks.upsert(missing);
        }

        let report = collect_and_evaluate(&state, &SessionSweepRequest::default());
        assert_eq!(report.findings.len(), 2, "{report:?}");
        // Private prompts must never leak into the sweep output.
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("private user prompt"));

        let closed_f = report
            .findings
            .iter()
            .find(|f| f.session_id.as_deref() == Some("t-closed"))
            .unwrap();
        assert_eq!(closed_f.kind, SweepKind::ClosedInRexWithWork);
        assert_eq!(closed_f.severity, SweepSeverity::High);
        assert!(closed_f.resumable);
        assert!(closed_f.reasons.contains(&SweepReason::PaneClosedInRex));
        assert!(
            closed_f
                .reasons
                .contains(&SweepReason::UncommittedChanges { count: 1 })
        );
        assert!(
            closed_f
                .reasons
                .contains(&SweepReason::UntrackedFiles { count: 1 })
        );
        assert!(closed_f.reasons.iter().any(|r| matches!(
            r,
            SweepReason::UnmergedCommits { branch, count: 1, .. } if branch == "feat/lost-work"
        )));

        let missing_f = report
            .findings
            .iter()
            .find(|f| f.session_id.as_deref() == Some("t-missing"))
            .unwrap();
        assert_eq!(missing_f.kind, SweepKind::InterruptedOrLost);
        assert!(missing_f.reasons.contains(&SweepReason::FolderMissing));
        assert!(missing_f.reasons.contains(&SweepReason::CutOffMidTurn));
    }

    // [shepherd.disk]
    #[test]
    fn sweep_clears_squash_merged_branch_and_detects_orphaned_mission_worktree() {
        let dir = crate::TempDir::new("sweep-squash-wt");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);

        // Linked worktree with a branch whose commit was squash-merged in tracked_prs.
        let wt_merged = dir.join("wt-merged");
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat/merged-pr",
                wt_merged.to_str().unwrap(),
            ],
        );
        std::fs::write(wt_merged.join("a.txt"), "done\n").unwrap();
        git(&wt_merged, &["add", "a.txt"]);
        git(&wt_merged, &["commit", "-m", "done"]);
        let sha = run_git(
            &wt_merged,
            &["rev-parse", "HEAD"],
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap()
        .trim()
        .to_owned();

        // Orphaned Vapor-managed mission worktree with kept ignored artifact and no task row.
        let wt_orphan = dir.join(".local/state/vapor/worktrees/m-orphan/repo-orphan-w1");
        std::fs::create_dir_all(wt_orphan.parent().unwrap()).unwrap();
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "vapor/m-orphan/w1",
                wt_orphan.to_str().unwrap(),
            ],
        );
        std::fs::write(wt_orphan.join(".gitignore"), "report.pdf\n").unwrap();
        git(&wt_orphan, &["add", ".gitignore"]);
        git(&wt_orphan, &["commit", "-m", "ignore report"]);
        std::fs::write(wt_orphan.join("report.pdf"), "important output").unwrap();

        let state = test_daemon(&dir);
        let db = state.vapor_store().unwrap();
        db.tracked_pr_upsert(
            &state.host_id().0,
            &TrackedPrRecord {
                id: "pr-merged".into(),
                forge: ForgeKind::GitHub,
                forge_host: String::new(),
                repo: "vaportown/vapor".into(),
                pr: 123,
                url: "https://github.com/vaportown/vapor/pull/123".into(),
                kind: TrackedPrKind::Internal,
                origin_session: Some("t-merged".into()),
                head_sha: sha,
                is_draft: false,
                conflicting: false,
                checks_failed: false,
                state: "merged".into(),
                last_action: TrackedPrAction::None,
                last_notified_key: None,
                last_review_notified_at: 0,
                followup: None,
                created_at_secs: 100,
                updated_at_secs: 100,
            },
        )
        .unwrap();

        let mut merged_task = task(&state, "t-merged", &wt_merged, TaskState::Exited);
        merged_task.headline = crate::tasks::CLOSED_IN_REX.into();
        state.hold_tasks().upsert(merged_task);

        let report = collect_and_evaluate(&state, &SessionSweepRequest::default());
        // The squash-merged closed session must NOT be flagged.
        assert!(
            report
                .findings
                .iter()
                .all(|f| f.session_id.as_deref() != Some("t-merged")),
            "{:?}",
            report.findings
        );
        // The orphaned mission worktree MUST be flagged.
        let orphan = report
            .findings
            .iter()
            .find(|f| f.kind == SweepKind::OrphanedWorktree)
            .expect("expected orphaned mission worktree finding");
        assert_eq!(orphan.mission_id.as_deref(), Some("m-orphan"));
        assert!(orphan.reasons.iter().any(|r| matches!(
            r,
            SweepReason::KeptIgnoredFiles { sample } if sample.contains("report.pdf")
        )));
    }

    // [shepherd.disk]
    #[test]
    fn sweep_reports_a_codex_network_wait_until_work_resumes() {
        use vapor_proto::{LiveActivity, PoolEvent, SessionActivity};

        let dir = crate::TempDir::new("sweep-network");
        let state = test_daemon(&dir);
        let mut session = task(&state, "editor", &dir, TaskState::Working);
        session.pid = None;
        let id = session.session_id.clone().unwrap();
        state.hold_tasks().upsert(session);
        let report = |activity: LiveActivity| {
            state.emit_event(PoolEvent::SessionStatus {
                session_id: id.clone(),
                activity: SessionActivity::Working,
                attention: None,
                detail: Some(activity.label().into()),
            });
            let sweep = collect_and_evaluate(&state, &SessionSweepRequest::default());
            serde_json::to_value(sweep).unwrap()
        };
        let waiting = report(LiveActivity::WaitingForNetwork);
        assert_eq!(waiting["network_waits"], serde_json::json!(["editor"]));
        assert_eq!(waiting["network"]["state"], "unknown");
        assert!(!waiting.to_string().contains("private user prompt"));
        let working = report(LiveActivity::RunningCommands);
        assert_eq!(working["network_waits"], serde_json::json!([]));
    }

    // [shepherd.disk]
    #[test]
    fn shepherd_pr_sweep_cannot_infer_an_orphan_from_an_unavailable_session_list() {
        let dir = crate::TempDir::new("sweep-no-sessions");
        let state = test_daemon(&dir);
        std::fs::create_dir_all(dir.join(".local/state/vapor/worktrees/m-test/repo-w1")).unwrap();
        let copy = state.clone();
        assert!(
            std::thread::spawn(move || {
                let _tasks = copy.hold_tasks();
                panic!("interrupted session update");
            })
            .join()
            .is_err()
        );
        let report = collect_and_evaluate(&state, &SessionSweepRequest::default());
        assert!(report.unknowns.iter().any(|u| u.scope == "sessions"));
        assert!(report.findings.is_empty());
        assert!(!report.unknowns.iter().any(|u| u.scope == "github"));
        let request = SessionSweepRequest {
            github: true,
            ..Default::default()
        };
        let report = collect_with(&state, &request, || panic!("missing ownership"));
        assert!(report.unknowns.iter().any(|u| u.scope == "sessions"));
        assert!(report.unknowns.iter().any(|u| u.scope == "github"));
        assert!(report.github.is_none());
    }

    // [shepherd.disk]
    #[test]
    fn sweep_cannot_infer_a_missing_notification_from_a_failed_read() {
        let dir = crate::TempDir::new("sweep-no-store");
        let state = DaemonState::new(Default::default(), Some(dir.join("pool.json")), None)
            .with_home_dir(dir.to_path_buf());
        std::fs::create_dir_all(state.database_path().unwrap()).unwrap();
        let mut waiting = task(&state, "waiting", &dir, TaskState::Waiting);
        waiting.pid = None;
        waiting.updated_at_secs = DaemonState::now_secs() - 10_000;
        state.hold_tasks().upsert(waiting);
        let report = collect_and_evaluate(&state, &SessionSweepRequest::default());
        assert!(report.unknowns.iter().any(|u| u.scope == "vapor.db"));
        let item = &report.findings[0];
        assert_eq!(item.kind, SweepKind::StalledWaiting);
        assert_eq!(item.severity, SweepSeverity::Low);
        assert!(
            !item
                .reasons
                .contains(&SweepReason::MissingNeedsNotification)
        );
    }

    // [shepherd.disk]
    #[test]
    fn sweep_skips_mission_checkouts_and_respects_trailing_spaces_in_paths() {
        let dir = crate::TempDir::new("sweep-scope");
        let repo = dir.join("project ");
        std::fs::create_dir(&repo).unwrap();
        init_repo(&repo);
        std::fs::write(repo.join("todo"), "draft").unwrap();
        let state = test_daemon(&dir);
        let mut worker = task(&state, "worker", &repo, TaskState::Exited);
        worker.facets.insert(
            vapor_proto::missions::FACET.into(),
            vapor_proto::missions::facet("m-work", Role::Worker),
        );
        state.hold_tasks().upsert(worker);
        let report = collect_and_evaluate(
            &state,
            &SessionSweepRequest {
                include_missions: false,
                ..Default::default()
            },
        );
        assert_eq!(report.summary.worktrees_unreadable, 0);
        assert_eq!(report.summary.worktrees_scanned, 0);
        assert!(report.findings.is_empty());
        let report = collect_and_evaluate(&state, &SessionSweepRequest::default());
        assert_eq!(report.summary.worktrees_scanned, 1);
        let finding = &report.findings[0];
        assert_eq!(finding.folder.as_deref(), repo.to_str());
        let git = finding.git.as_ref().unwrap();
        assert_eq!(Path::new(&git.root), repo.canonicalize().unwrap());
        assert_eq!(git.untracked, 1);
    }

    // [shepherd.disk]
    #[test]
    fn sweep_does_not_run_checkout_helpers_or_write_the_index() {
        let dir = crate::TempDir::new("sweep-read-only");
        init_repo(&dir);
        let observer = dir.join(".git/observer");
        vapor_test_support::write_executable(&observer, "#!/bin/sh\ntouch .git/invoked\n", 0o700);
        git(
            &dir,
            &["config", "core.fsmonitor", observer.to_str().unwrap()],
        );
        git(
            &dir,
            &["config", "filter.sample.clean", observer.to_str().unwrap()],
        );
        std::fs::write(dir.join(".gitattributes"), "README.md filter=sample\n").unwrap();
        std::fs::write(dir.join("README.md"), "HELLO\n").unwrap();
        let index = std::fs::read(dir.join(".git/index")).unwrap();
        let result = inspect_worktree(
            &dir.canonicalize().unwrap(),
            false,
            Instant::now() + GIT_TOTAL_BUDGET,
        );
        assert!(!dir.join(".git/invoked").exists());
        assert_eq!(index, std::fs::read(dir.join(".git/index")).unwrap());
        assert_eq!(result.unwrap().evidence.dirty_tracked, 1);
    }

    // [shepherd.disk]
    #[test]
    fn expired_budget_and_failed_git_do_not_publish_partial_results_or_stderr() {
        let dir = crate::TempDir::new("sweep-unavailable");
        assert!(run_git(&dir, &["--version"], Instant::now()).is_err());
        let error = run_git(
            &dir,
            &["rev-parse", "--verify", "refs/heads/private-test-value"],
            Instant::now() + GIT_CMD_TIMEOUT,
        )
        .unwrap_err();
        assert!(!error.contains("private-test-value"));
    }

    // [shepherd.disk]
    #[test]
    fn sweep_counts_skips_separately_from_failed_reads_after_the_deadline() {
        let dir = crate::TempDir::new("sweep-coverage");
        let repo = dir.join("project");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let mut git = Inspections::default();
        let deadline = Instant::now();
        for _ in 0..2 {
            git.inspect(&dir.join("missing-before"), None, deadline);
            git.inspect(&repo, None, deadline);
            git.inspect(&dir.join("missing-after"), None, deadline);
        }
        assert!(git.truncated && git.roots.is_empty());
        assert_eq!((git.unreadable, git.skipped), (2, 1));
        assert_eq!(git.unknowns.len(), 3);
        assert!(git.unknowns[1].reason.contains("sweep budget"));
    }

    // [shepherd.disk]
    #[test]
    fn sweep_limits_broken_worktrees_too() {
        let dir = crate::TempDir::new("sweep-budget");
        let state = test_daemon(&dir);
        for i in 0..MAX_WORKTREES + 2 {
            std::fs::create_dir_all(
                dir.join(format!(".local/state/vapor/worktrees/m-a/project-w{i}")),
            )
            .unwrap();
        }
        let report = collect_and_evaluate(&state, &SessionSweepRequest::default());
        assert!(report.summary.truncated);
        assert_eq!(report.summary.worktrees_scanned, MAX_WORKTREES);
        assert_eq!(report.summary.worktrees_unreadable, 0);
        assert_eq!(report.summary.worktrees_skipped, Some(2));
        assert_eq!(
            report
                .unknowns
                .iter()
                .filter(|u| u.reason.contains("sweep budget"))
                .count(),
            1
        );
    }

    // [shepherd.disk]
    #[test]
    fn sweep_handles_unborn_head_and_detached_head_cleanly() {
        let dir = crate::TempDir::new("sweep-git-edges");
        let unborn = dir.join("unborn");
        std::fs::create_dir_all(&unborn).unwrap();
        git(&unborn, &["init", "-b", "main"]);
        std::fs::write(unborn.join("draft.rs"), "fn main() {}\n").unwrap();

        let detached = dir.join("detached");
        std::fs::create_dir_all(&detached).unwrap();
        init_repo(&detached);
        git(&detached, &["checkout", "--detach", "HEAD"]);
        std::fs::write(detached.join("extra.txt"), "commit on detached\n").unwrap();
        git(&detached, &["add", "extra.txt"]);
        git(&detached, &["commit", "-m", "detached commit"]);

        let state = test_daemon(&dir);
        let mut t1 = task(&state, "t-unborn", &unborn, TaskState::Exited);
        t1.headline = crate::tasks::CLOSED_IN_REX.into();
        let mut t2 = task(&state, "t-detached", &detached, TaskState::Exited);
        t2.headline = crate::tasks::CLOSED_IN_REX.into();
        {
            let mut tasks = state.hold_tasks();
            tasks.upsert(t1);
            tasks.upsert(t2);
        }

        let report = collect_and_evaluate(&state, &SessionSweepRequest::default());
        assert_eq!(report.findings.len(), 2, "{report:?}");
        let f1 = report
            .findings
            .iter()
            .find(|f| f.session_id.as_deref() == Some("t-unborn"))
            .unwrap();
        assert!(f1.git.as_ref().unwrap().unborn_head);
        assert!(
            f1.reasons
                .contains(&SweepReason::UntrackedFiles { count: 1 })
        );

        let f2 = report
            .findings
            .iter()
            .find(|f| f.session_id.as_deref() == Some("t-detached"))
            .unwrap();
        assert!(f2.git.as_ref().unwrap().detached);
        assert!(
            f2.reasons
                .iter()
                .any(|r| matches!(r, SweepReason::DetachedHeadUnmerged { count: 1, .. }))
        );
    }

    // [shepherd.disk]
    #[test]
    fn shepherd_pr_ownership_is_scoped_to_the_forge_and_host() {
        use vapor_core::shepherd_sweep::AuthoredPr;
        use vapor_proto::RevivalPacket;
        let dir = crate::TempDir::new("sweep-forge");
        let state = test_daemon(&dir);
        let store = state.vapor_store().unwrap();
        let owner = task(&state, "owner", &dir, TaskState::Working);
        state.hold_tasks().upsert(owner);
        for (pr, forge, host, path) in [
            (7, ForgeKind::GitLab, "", "-/merge_requests"),
            (8, ForgeKind::GitHub, "git.example.org", "pull"),
            (9, ForgeKind::GitHub, "github.com:443", "pull"),
        ] {
            let site = vapor_core::forge::effective_host(forge, host);
            let row = TrackedPrRecord {
                id: format!("tracked-{pr}"),
                forge,
                forge_host: host.into(),
                repo: "org/project".into(),
                pr,
                url: format!("https://{site}/org/project/{path}/{pr}"),
                kind: TrackedPrKind::Internal,
                origin_session: Some("owner".into()),
                head_sha: "a".repeat(40),
                is_draft: false,
                conflicting: false,
                checks_failed: false,
                state: "open".into(),
                last_action: TrackedPrAction::None,
                last_notified_key: None,
                last_review_notified_at: 0,
                followup: None,
                created_at_secs: 1,
                updated_at_secs: 1,
            };
            store.tracked_pr_upsert(&state.host_id().0, &row).unwrap();
        }
        let packet = RevivalPacket {
            event_key: "other-forge".into(),
            forge: ForgeKind::GitLab,
            repo: "org/project".into(),
            pr: 10,
            url: "https://gitlab.com/org/project/-/merge_requests/10".into(),
            head_sha: "a".repeat(40),
            action: TrackedPrAction::ChecksFailed,
            summary: String::new(),
            evaluation_prompt: String::new(),
            origin_session: Some("owner".into()),
        };
        store
            .pr_revival_put(&state.host_id().0, &packet, 1)
            .unwrap();
        let request = SessionSweepRequest {
            github: true,
            ..Default::default()
        };
        let report = collect_with(&state, &request, || {
            Some(
                (7..=10)
                    .map(|pr| AuthoredPr {
                        repo: "org/project".into(),
                        pr,
                        head_sha: "a".repeat(40),
                        draft: false,
                        auto_merge: false,
                        held: false,
                        archived: false,
                        updated_at_secs: 1,
                    })
                    .collect(),
            )
        });
        let github = report.github.unwrap();
        let ids: Vec<_> = github.review.iter().map(|r| r.pr).collect();
        assert_eq!(ids, [7, 8, 10]);
        assert_eq!(github.linked, 1);
        assert!(github.review.iter().all(|r| r.last_signal.is_none()));
    }

    // [shepherd.disk]
    #[test]
    fn shepherd_pr_inventory_is_opt_in_read_only_and_independent_of_local_limits() {
        use vapor_core::shepherd_sweep::AuthoredPr;
        use vapor_proto::shepherd_sweep::PrOwner;
        let dir = crate::TempDir::new("sweep-pr");
        let state = test_daemon(&dir);
        let store = state.vapor_store().unwrap();
        let request = SessionSweepRequest::default();
        let report = collect_with(&state, &request, || panic!("local sweep called GitHub"));
        assert!(report.github.is_none());
        let request = SessionSweepRequest {
            github: true,
            ..request
        };
        let before = store.commit_count();
        let report = collect_with(&state, &request, || None);
        assert!(report.github.is_none());
        assert_eq!(
            report
                .unknowns
                .iter()
                .filter(|r| r.scope == "github")
                .count(),
            1
        );
        let count = MAX_RECORDS as u64 + 17;
        let fetch = || {
            Some(
                (1..=count)
                    .map(|pr| AuthoredPr {
                        repo: "org/project".into(),
                        pr,
                        head_sha: "e".repeat(40),
                        draft: false,
                        auto_merge: false,
                        held: pr == 1,
                        archived: false,
                        updated_at_secs: 1,
                    })
                    .collect(),
            )
        };
        for _ in 0..2 {
            let report = collect_with(&state, &request, fetch);
            let github = report.github.unwrap();
            assert_eq!(github.open, count as usize);
            assert_eq!(github.held, 1);
            assert_eq!(github.review.len(), count as usize - 1);
            assert!(github.review.iter().all(|r| r.owner == PrOwner::Unknown));
            assert_eq!(github.review.last().unwrap().pr, count);
        }
        assert_eq!(store.commit_count(), before);
        assert!(state.list_tracked_prs().unwrap().is_empty());
        assert!(state.list_pr_revivals().unwrap().is_empty());
        let key = |url| repo_from_url(ForgeKind::GitHub, url, "org/project".into());
        assert_eq!(
            key("https://github.com:443/org/project/pull/7"),
            "org/project"
        );
        assert_eq!(
            key("https://git.example.org/org/project/pull/7"),
            "git.example.org/org/project"
        );
        assert_ne!(key("invalid"), "org/project");
    }

    // [shepherd.disk] Older CLIs reject a whole reply for one unknown kind or reason.
    #[tokio::test]
    async fn both_versions_of_the_sweep_show_the_stalled_handoff() {
        let dir = crate::TempDir::new("sweep-handoff-clients");
        let state = test_daemon(&dir);
        let mut waiting = task(&state, "moved", &dir, TaskState::Waiting);
        waiting.pid = None;
        waiting.attention = Some(vapor_proto::TaskAttention {
            kind: vapor_proto::AttentionKind::Error,
            message: vapor_proto::HANDOFF_TIMEOUT.into(),
            since_secs: waiting.updated_at_secs,
        });
        state.hold_tasks().upsert(waiting);
        let path = state.issue_local_token().unwrap().unwrap();
        let local = std::fs::read_to_string(path).unwrap();
        let app = crate::http::router(state);
        for (query, kind, reason) in [
            ("", "stalled_waiting", "waiting_too_long"),
            ("?handoffs=1", "stalled_handoff", "handoff_unconfirmed"),
        ] {
            let req = Request::post(format!("{SWEEP_ROUTE}{query}"))
                .header("host", "127.0.0.1")
                .header("authorization", format!("Bearer {}", local.trim()))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let report: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let item = &report["findings"][0];
            assert_eq!(item["kind"], kind);
            assert_eq!(item["severity"], "high");
            assert_eq!(item["reasons"][0]["code"], reason);
            assert!(item["next_step"].as_str().unwrap().contains("handoff"));
        }
    }

    // [shepherd.disk]
    #[tokio::test]
    async fn sweep_route_allows_local_person_and_session_while_refusing_pages() {
        let dir = crate::TempDir::new("sweep-http");
        let state = test_daemon(&dir);
        let tok_path = state.issue_local_token().unwrap().unwrap();
        let local_tok = std::fs::read_to_string(tok_path).unwrap().trim().to_owned();
        let app = crate::http::router(state.clone());

        // Unauthenticated requests are refused.
        let req = Request::post(SWEEP_ROUTE)
            .header("host", "127.0.0.1")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Browser origin is refused.
        let req = Request::post(SWEEP_ROUTE)
            .header("host", "127.0.0.1")
            .header("origin", "https://evil.example")
            .header("authorization", format!("Bearer {local_tok}"))
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Authenticated local person succeeds.
        for body in [
            r#"{"github":true,"folder":"/project"}"#,
            r#"{"github":true,"include_missions":false}"#,
        ] {
            let req = Request::post(SWEEP_ROUTE)
                .header("host", "127.0.0.1")
                .header("authorization", format!("Bearer {local_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        }
        let req = Request::post(SWEEP_ROUTE)
            .header("host", "127.0.0.1")
            .header("authorization", format!("Bearer {local_tok}"))
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Authenticated session caller succeeds, excludes itself, and cannot hide another session.
        let mut caller_task = task(&state, "self-sess", &dir.join("missing"), TaskState::Failed);
        caller_task.session_id = Some(SessionId("vapor-self-sess".into()));
        let other_task = task(
            &state,
            "other-sess",
            &dir.join("missing-other"),
            TaskState::Failed,
        );
        {
            let mut tasks = state.hold_tasks();
            tasks.upsert(caller_task);
            tasks.upsert(other_task);
        }
        let (_, session_tok) = state
            .tokens()
            .issue("vapor-self-sess", "report")
            .unwrap()
            .unwrap();
        let req = Request::post(SWEEP_ROUTE)
            .header("host", "127.0.0.1")
            .header("authorization", format!("Bearer {session_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(r#"{"exclude_session":"other-sess"}"#))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let report: SessionSweepReport = serde_json::from_slice(&body).unwrap();
        assert_eq!(report.findings.len(), 1, "{report:?}");
        assert_eq!(report.findings[0].session_id.as_deref(), Some("other-sess"));
    }

    // [shepherd.disk]
    #[test]
    fn sweep_dir_filter_respects_sibling_active_coowner_and_resume_facet_conversation() {
        let dir = crate::TempDir::new("sweep-dir-scope");
        let repo = dir.join("repo");
        let api = repo.join("packages/api");
        let web = repo.join("packages/web");
        std::fs::create_dir_all(&api).unwrap();
        std::fs::create_dir_all(&web).unwrap();
        init_repo(&repo);

        // Dirty file in repo root while a live session works in packages/web.
        std::fs::write(repo.join("README.md"), "in progress\n").unwrap();

        let state = test_daemon(&dir);
        let mut closed_api = task(&state, "t-closed-api", &api, TaskState::Exited);
        closed_api.headline = crate::tasks::CLOSED_IN_REX.into();
        let mut active_web = task(&state, "t-active-web", &web, TaskState::Working);
        active_web.pid = Some(std::process::id());
        active_web.rex_block = None;

        // Ended session in packages/api resumed in repo root with RESUME_FACET["id"] while Launching.
        let mut ended_resume = task(&state, "t-ended-resume", &api, TaskState::Failed);
        ended_resume.facets.insert(
            NATIVE_SESSION_FACET.into(),
            serde_json::json!({"id": "conv-resumed-1", "account_id": "codex:a"}),
        );
        let mut launching_successor = task(&state, "t-launching-next", &repo, TaskState::Launching);
        launching_successor.pid = Some(std::process::id());
        launching_successor.rex_block = None;
        launching_successor.updated_at_secs = DaemonState::now_secs();
        launching_successor.facets.insert(
            RESUME_FACET.into(),
            serde_json::json!({"id": "conv-resumed-1", "account_id": "codex:a"}),
        );

        {
            let mut tasks = state.hold_tasks();
            tasks.upsert(closed_api);
            tasks.upsert(active_web);
            tasks.upsert(ended_resume);
            tasks.upsert(launching_successor);
        }

        let report = collect_and_evaluate(
            &state,
            &SessionSweepRequest {
                folder: Some(api.to_string_lossy().into_owned()),
                ..SessionSweepRequest::default()
            },
        );
        assert!(report.findings.is_empty(), "{report:?}");
    }
}
