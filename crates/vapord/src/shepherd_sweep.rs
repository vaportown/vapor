// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Local read-only session sweep (`POST /v1/shepherd/sweep`).
//!
//! Aggregates daemon tasks, live Rex pane layout, process liveness, Git
//! worktree status, landings, tracked pull requests, unacknowledged revivals,
//! mission logs, and open notifications, then delegates classification to
//! `vapor_core::shepherd_sweep::evaluate_session_sweep`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use vapor_core::shepherd_sweep::{
    LandingFact, MissionSessionRole, PrFact, RevivalFact, SessionEndKind, SessionFact, SweepInput,
    WorktreeFact, evaluate_session_sweep,
};
use vapor_os::command_output::capture;
use vapor_os::paths::dot_git;
use vapor_proto::home::Role;
use vapor_proto::missions::{Status, mission_of};
use vapor_proto::shepherd_sweep::{
    SWEEP_ROUTE, SessionSweepReport, SessionSweepRequest, SweepRexStatus, SweepUnknown,
    WorktreeEvidence,
};
use vapor_proto::{LOST_FACET, NATIVE_SESSION_FACET, RESUME_FACET, TaskRecord, TaskState};

use crate::events_v2::Guard;
use crate::home::actions::{self, Ended};
use crate::http::PrivateJson;
use crate::rex_link;
use crate::state::DaemonState;
use crate::tokens::Writer;

const MAX_RECORDS: usize = 200;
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
    PrivateJson(mut request): PrivateJson<SessionSweepRequest>,
) -> Response {
    let peer = peer.map(|p| p.0.0);
    let caller = match guard.authenticated_writer(&headers, peer) {
        Ok(writer) => writer,
        Err((status, _)) => return status.into_response(),
    };
    if let Writer::Session { session } | Writer::Wrapper { session } = caller {
        // Always pin session and wrapper callers to excluding only themselves so Shepherd
        // never flags itself and no session can hide findings about another session.
        request.exclude_session = Some(session);
    }
    let daemon = state.clone();
    match crate::blocking::run(move || collect_and_evaluate(&daemon, &request)).await {
        Ok(report) => Json(report).into_response(),
        Err(err) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("session sweep failed: {err}") })),
        )
            .into_response(),
    }
}

pub(crate) fn collect_and_evaluate(
    state: &DaemonState,
    request: &SessionSweepRequest,
) -> SessionSweepReport {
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
    let layout = rex_link::layout(state);
    let (rex_status, live_blocks): (SweepRexStatus, BTreeSet<String>) = match &layout {
        Some(layout) => {
            let blocks: BTreeSet<String> = layout.panes.iter().map(|p| p.block.clone()).collect();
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
    let mut raw_tasks: Vec<TaskRecord> = state
        .with_tasks(|tasks| {
            tasks
                .records()
                .filter(|t| t.host_id.as_ref().is_none_or(|h| h == &host_id))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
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

    // Snapshot SQLite facts (open notifications, landings, PRs, revivals, missions).
    let (
        open_notifs,
        landings,
        prs,
        revivals,
        mission_statuses,
        shepherd_ids,
        worker_reports,
        worker_reports_known,
    ) = match state.vapor_store() {
        Ok(db) => {
            let notifs = match db.sessions_with_open_notifications() {
                Ok(list) => list.into_iter().collect::<BTreeSet<_>>(),
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "notifications".into(),
                        reason: format!("Could not read open notifications: {e}"),
                    });
                    BTreeSet::new()
                }
            };
            let landings = match db.landings(&host_id.0, MAX_RECORDS) {
                Ok(rows) => {
                    if rows.len() >= MAX_RECORDS {
                        truncated = true;
                    }
                    rows.into_iter()
                        .map(|row| {
                            let sessions = row
                                .sessions
                                .into_iter()
                                .flat_map(|s| std::iter::once(s.session).chain(s.wrapper_session))
                                .collect();
                            LandingFact {
                                id: row.id,
                                repo: row.repo,
                                pr: row.pr,
                                phase: row.phase,
                                merge_requested: row.merge,
                                head_sha: row.head_sha,
                                sessions,
                                updated_at_secs: row.updated,
                                has_next_poll: row.next_poll.is_some(),
                                cancel_requested: row.cancel_requested.is_some(),
                            }
                        })
                        .collect()
                }
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "landings".into(),
                        reason: format!("Could not read landings: {e}"),
                    });
                    Vec::new()
                }
            };
            let prs = match db.tracked_prs_list(&host_id.0, MAX_RECORDS) {
                Ok(rows) => {
                    if rows.len() >= MAX_RECORDS {
                        truncated = true;
                    }
                    rows.into_iter()
                        .map(|r| PrFact {
                            id: r.id,
                            repo: r.repo,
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
                        .collect()
                }
                Err(e) => {
                    unknowns.push(SweepUnknown {
                        scope: "prs".into(),
                        reason: format!("Could not read tracked pull requests: {e}"),
                    });
                    Vec::new()
                }
            };
            let revivals = match db.pr_revivals_with_created(&host_id.0, MAX_RECORDS) {
                Ok(rows) => {
                    if rows.len() >= MAX_RECORDS {
                        truncated = true;
                    }
                    rows.into_iter()
                        .map(|(r, created_at_secs)| RevivalFact {
                            event_key: r.event_key,
                            repo: r.repo,
                            pr: r.pr,
                            action: r.action,
                            origin_session: r.origin_session,
                            created_at_secs,
                        })
                        .collect()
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
                BTreeSet::new(),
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

    // Discover Vapor-managed mission worktrees under ~/.local/state/vapor/worktrees.
    let state_dir = state.effective_home_dir().join(".local/state/vapor");
    let kept_worktrees = crate::missions::kept(&state_dir);

    // Map each distinct folder to its inspected Git worktree (deduplicated & bounded).
    let mut path_to_root: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut inspected_roots: BTreeMap<String, WorktreeFact> = BTreeMap::new();
    let mut worktrees_unreadable = 0usize;
    let git_deadline = Instant::now() + GIT_TOTAL_BUDGET;

    let mut inspect_candidate = |folder: &Path,
                                 mission_meta: Option<(String, String, Option<String>)>,
                                 cache_only: bool,
                                 inspected_roots: &mut BTreeMap<String, WorktreeFact>,
                                 unknowns: &mut Vec<SweepUnknown>,
                                 unreadable: &mut usize,
                                 truncated: &mut bool|
     -> Option<String> {
        let key = folder.to_string_lossy().into_owned();
        if let Some(cached) = path_to_root.get(&key) {
            if let Some(root) = cached
                && let Some((m, w, st)) = mission_meta
                && let Some(wt) = inspected_roots.get_mut(root)
                && wt.vapor_mission_id.is_none()
            {
                wt.vapor_mission_id = Some(m);
                wt.vapor_worker_name = Some(w);
                wt.mission_status = st;
            }
            return cached.clone();
        }
        if cache_only {
            return None;
        }
        if !folder.exists() {
            path_to_root.insert(key, None);
            return None;
        }
        let check_ignored = mission_meta.is_some();
        // Fast check: is this inside any git checkout at all?
        let has_git = match dot_git(folder) {
            Ok(Some(_)) => true,
            Ok(None) => {
                // For Vapor-managed mission worktrees, a missing .git means broken worktree.
                if let Some((m, w, st)) = mission_meta {
                    let canon = folder
                        .canonicalize()
                        .unwrap_or_else(|_| folder.to_path_buf());
                    let root = canon.to_string_lossy().into_owned();
                    inspected_roots.insert(
                        root.clone(),
                        WorktreeFact {
                            evidence: WorktreeEvidence {
                                root: root.clone(),
                                error: Some("Missing .git metadata in mission worktree.".into()),
                                ..WorktreeEvidence::default()
                            },
                            head_sha: None,
                            vapor_mission_id: Some(m),
                            vapor_worker_name: Some(w),
                            mission_status: st,
                            in_scope: true,
                        },
                    );
                    path_to_root.insert(key, Some(root.clone()));
                    return Some(root);
                }
                false
            }
            Err(err) => {
                *unreadable += 1;
                unknowns.push(SweepUnknown {
                    scope: key.clone(),
                    reason: format!("Could not check Git folder: {err}"),
                });
                path_to_root.insert(key, None);
                return None;
            }
        };
        if !has_git {
            path_to_root.insert(key, None);
            return None;
        }
        if inspected_roots.len() >= MAX_WORKTREES || Instant::now() >= git_deadline {
            *truncated = true;
            *unreadable += 1;
            unknowns.push(SweepUnknown {
                scope: key.clone(),
                reason: "Skipped Git inspection after reaching the sweep budget.".into(),
            });
            path_to_root.insert(key, None);
            return None;
        }
        let remaining = git_deadline.saturating_duration_since(Instant::now());
        let timeout = GIT_CMD_TIMEOUT.min(remaining);
        let root_path = match run_git(folder, &["rev-parse", "--show-toplevel"], timeout) {
            Ok(raw) => {
                let p = PathBuf::from(raw.trim());
                p.canonicalize().unwrap_or(p)
            }
            Err(err) => {
                let canon = folder
                    .canonicalize()
                    .unwrap_or_else(|_| folder.to_path_buf());
                let root = canon.to_string_lossy().into_owned();
                if let Some((m, w, st)) = mission_meta {
                    inspected_roots.insert(
                        root.clone(),
                        WorktreeFact {
                            evidence: WorktreeEvidence {
                                root: root.clone(),
                                error: Some(err),
                                ..WorktreeEvidence::default()
                            },
                            head_sha: None,
                            vapor_mission_id: Some(m),
                            vapor_worker_name: Some(w),
                            mission_status: st,
                            in_scope: true,
                        },
                    );
                    path_to_root.insert(key, Some(root.clone()));
                    return Some(root);
                }
                *unreadable += 1;
                unknowns.push(SweepUnknown {
                    scope: root,
                    reason: err,
                });
                path_to_root.insert(key, None);
                return None;
            }
        };
        let root_str = root_path.to_string_lossy().into_owned();
        if let Some(existing) = inspected_roots.get_mut(&root_str) {
            if let Some((m, w, st)) = mission_meta
                && existing.vapor_mission_id.is_none()
            {
                existing.vapor_mission_id = Some(m);
                existing.vapor_worker_name = Some(w);
                existing.mission_status = st;
            }
            path_to_root.insert(key, Some(root_str.clone()));
            return Some(root_str);
        }
        match inspect_worktree(&root_path, check_ignored, git_deadline) {
            Ok(mut wt) => {
                if let Some((m, w, st)) = mission_meta {
                    wt.vapor_mission_id = Some(m);
                    wt.vapor_worker_name = Some(w);
                    wt.mission_status = st;
                }
                inspected_roots.insert(root_str.clone(), wt);
                path_to_root.insert(key, Some(root_str.clone()));
                Some(root_str)
            }
            Err(err) => {
                *unreadable += 1;
                unknowns.push(SweepUnknown {
                    scope: root_str,
                    reason: err,
                });
                path_to_root.insert(key, None);
                None
            }
        }
    };

    // Inspect Vapor-managed mission worktrees first (filtered by --dir if specified).
    if request.include_missions {
        for kept in kept_worktrees {
            let matches_dir = folder_filter.as_ref().is_none_or(|filter| {
                let canon = kept.at.canonicalize().unwrap_or_else(|_| kept.at.clone());
                canon.starts_with(filter)
            });
            if !matches_dir {
                continue;
            }
            let status = mission_statuses.get(&kept.mission).cloned();
            inspect_candidate(
                &kept.at,
                Some((kept.mission, kept.worker, status)),
                false,
                &mut inspected_roots,
                &mut unknowns,
                &mut worktrees_unreadable,
                &mut truncated,
            );
        }
    }

    // Pass 1: inspect Git checkouts for in-scope tasks first so `inspected_roots` holds
    // every canonical repository root touched by `--dir` (or all tasks when unfiltered).
    let mut task_scope: Vec<(bool, bool, Option<PathBuf>)> = Vec::with_capacity(raw_tasks.len());
    for task in &raw_tasks {
        let cwd_path = Path::new(&task.cwd);
        let folder_missing = !task.cwd.trim().is_empty() && !cwd_path.exists();
        let canon_cwd = (!folder_missing && !task.cwd.trim().is_empty()).then(|| {
            cwd_path
                .canonicalize()
                .unwrap_or_else(|_| cwd_path.to_path_buf())
        });
        let in_scope = folder_filter.as_ref().is_none_or(|filter| {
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
            inspect_candidate(
                cwd_path,
                None,
                false,
                &mut inspected_roots,
                &mut unknowns,
                &mut worktrees_unreadable,
                &mut truncated,
            );
        }
        task_scope.push((in_scope, folder_missing, canon_cwd));
    }

    // Pass 2: build SessionFacts for ALL host tasks (marking `in_scope`) so supersession and
    // active checkout co-ownership still see out-of-filter live or resuming sessions.
    let inspected_root_paths: Vec<(PathBuf, String)> = inspected_roots
        .keys()
        .map(|root| (PathBuf::from(root), root.clone()))
        .collect();
    let mut sessions = Vec::with_capacity(raw_tasks.len());
    for (task, (in_scope, folder_missing, canon_cwd)) in raw_tasks.iter().zip(task_scope) {
        let cwd_path = Path::new(&task.cwd);
        let is_live = matches!(
            task.state,
            TaskState::Launching | TaskState::Working | TaskState::Waiting | TaskState::Idle
        );
        let canonical_worktree = if task.cwd.trim().is_empty() {
            None
        } else if let Some(cached) = inspect_candidate(
            cwd_path,
            None,
            true,
            &mut inspected_roots,
            &mut unknowns,
            &mut worktrees_unreadable,
            &mut truncated,
        ) {
            Some(cached)
        } else if !in_scope
            && is_live
            && let Some(canon) = canon_cwd.as_deref()
        {
            // Out-of-filter live session sharing an inspected Git checkout root (zero extra git calls).
            inspected_root_paths
                .iter()
                .filter(|(root_path, _)| canon.starts_with(root_path))
                .max_by_key(|(root_path, _)| root_path.as_os_str().len())
                .map(|(_, root)| root.clone())
        } else {
            None
        };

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
            (Some(_), Some(block)) => Some(live_blocks.contains(block)),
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
        let has_open_notification = open_notifs.contains(&task.id)
            || task
                .session_id
                .as_ref()
                .is_some_and(|s| open_notifs.contains(&s.0));

        sessions.push(SessionFact {
            id: task.id.clone(),
            wrapper_session_id: task.session_id.as_ref().map(|s| s.0.clone()),
            provider: task.provider,
            title: task.title.clone(),
            folder: task.cwd.clone(),
            canonical_worktree,
            folder_missing,
            state: task.state,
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

    // Filter PRs, revivals, and landings when --dir scopes the sweep to a single folder.
    let scoped_session_ids: BTreeSet<String> = sessions
        .iter()
        .filter(|s| s.in_scope)
        .flat_map(|s| std::iter::once(s.id.clone()).chain(s.wrapper_session_id.clone()))
        .collect();
    let (prs, revivals, landings) = if folder_filter.is_some() {
        let prs = prs
            .into_iter()
            .filter(|pr| {
                pr.origin_session
                    .as_deref()
                    .is_some_and(|s| scoped_session_ids.contains(s))
            })
            .collect();
        let revivals = revivals
            .into_iter()
            .filter(|rv| {
                rv.origin_session
                    .as_deref()
                    .is_some_and(|s| scoped_session_ids.contains(s))
            })
            .collect();
        let landings = landings
            .into_iter()
            .filter(|l| l.sessions.iter().any(|s| scoped_session_ids.contains(s)))
            .collect();
        (prs, revivals, landings)
    } else {
        (prs, revivals, landings)
    };

    let input = SweepInput {
        now_secs: now,
        since_secs: request.since_secs,
        stale_after_secs: request.stale_after_secs,
        exclude_session: request.exclude_session.clone(),
        include_missions: request.include_missions,
        rex_status,
        sessions,
        worktrees: inspected_roots.into_values().collect(),
        prs,
        revivals,
        landings,
        unknowns,
        worktrees_unreadable,
        truncated,
        worker_reports_known,
    };
    evaluate_session_sweep(&input)
}

fn run_git(folder: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    if timeout.is_zero() {
        return Err("Git inspection timed out.".into());
    }
    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks")
        .args(args)
        .current_dir(folder)
        .env("GIT_TERMINAL_PROMPT", "0");
    let cmd_deadline = Instant::now() + timeout;
    let out = capture(&mut cmd, GIT_MAX_OUTPUT, || Instant::now() >= cmd_deadline)
        .map_err(|e| format!("Git {} failed: {e}", args.first().copied().unwrap_or("")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("Git exited with {}.", out.status)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn inspect_worktree(
    root: &Path,
    check_ignored: bool,
    deadline: Instant,
) -> Result<WorktreeFact, String> {
    let budget = || GIT_CMD_TIMEOUT.min(deadline.saturating_duration_since(Instant::now()));
    let status_args: &[&str] = if check_ignored {
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=normal",
            "--ignored=matching",
            "--ignore-submodules=none",
        ]
    } else {
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=normal",
            "--ignore-submodules=none",
        ]
    };
    let raw_status = run_git(root, status_args, budget())?;

    let mut evidence = WorktreeEvidence {
        root: root.to_string_lossy().into_owned(),
        ..WorktreeEvidence::default()
    };
    let mut head_sha: Option<String> = None;

    // Parse porcelain=v2 -z records (rename entries `2 ` have an extra NUL-terminated path).
    let mut parts = raw_status.split('\0').peekable();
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
        if Instant::now() >= deadline {
            return Err("Git inspection timed out before branch status completed.".into());
        }
        evidence.has_remote = run_git(root, &["remote"], budget())
            .map(|r| !r.trim().is_empty())
            .unwrap_or(false);
        if Instant::now() >= deadline {
            return Err("Git inspection timed out before branch comparison completed.".into());
        }
        if let Some(base) = detect_base_ref(root, budget()) {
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
                    let count_str = run_git(root, &["rev-list", "--count", &range], budget())?;
                    if let Ok(ahead) = count_str.trim().parse::<usize>()
                        && ahead > 0
                    {
                        evidence.has_upstream = true;
                        evidence.ahead_of_upstream = ahead;
                    }
                }
            } else {
                let range = format!("{base}..HEAD");
                let count_str = run_git(root, &["rev-list", "--count", &range], budget())?;
                if let Ok(ahead) = count_str.trim().parse::<usize>() {
                    evidence.ahead_of_base = ahead;
                    if ahead > 0
                        && ahead <= MAX_CHERRY_COMMITS
                        && let Ok(cherry) = run_git(root, &["cherry", &base, "HEAD"], budget())
                    {
                        let lines: Vec<&str> = cherry
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .collect();
                        if !lines.is_empty() && lines.iter().all(|l| l.starts_with('-')) {
                            evidence.merged_by_patch_id = true;
                        }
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

fn detect_base_ref(root: &Path, timeout: Duration) -> Option<String> {
    if let Ok(sym) = run_git(
        root,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
        timeout,
    ) {
        let name = sym.trim();
        if !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    for candidate in [
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
        "refs/heads/main",
        "refs/heads/master",
    ] {
        if run_git(
            root,
            &["rev-parse", "--verify", "--quiet", candidate],
            timeout,
        )
        .is_ok()
        {
            return Some(candidate.to_owned());
        }
    }
    None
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
        ForgeKind, ProviderKind, SessionId, TaskOrigin, TaskRecord, TaskState, TrackedPrAction,
        TrackedPrKind, TrackedPrRecord,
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
        let sha = run_git(&wt_merged, &["rev-parse", "HEAD"], Duration::from_secs(5))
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
