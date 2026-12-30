// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Pull request shepherd for GitHub: tracks internal and external pull requests across
//! restarts, monitors review feedback, conflicts, CI failures, and merges,
//! delivers courteous alerts to live sessions, builds ground-truth session
//! revival packets when the originating session exited, and triggers linked
//! post-merge follow-up obligations.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Path as UrlPath, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use serde_json::Value;
use vapor_core::forge::{
    canonical_change_request_url, effective_host, parse_change_request_url, valid_forge_host,
    valid_forge_repo,
};
use vapor_core::landing::{PrState, valid_sha};
use vapor_core::shepherd::{
    DEFAULT_STALE_AFTER_SECS, PrLiveObservation, ShepherdEffect, build_revival_packet,
    evaluate_tracked_pr,
};
use vapor_proto::{
    ForgeKind, RegisterTrackedPrRequest, RevivalPacket, SweepTrackedPrsRequest,
    SweepTrackedPrsResponse, TrackedPrAction, TrackedPrKind, TrackedPrRecord,
};
use vapor_store::shepherd::InboxMessageMeta;

use crate::DaemonState;
use crate::forge_client::{self, DiscoveredPr, parse_rfc3339_secs};

const GH_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_SHEPHERD_INTERVAL_SECS: u64 = 15 * 60;
const MAX_CONCURRENT_INSPECTS: usize = 4;
const GITHUB_ONLY: &str = "Vapor watches pull requests on GitHub only";

fn valid_forge_login(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.len() <= 100
        && !trimmed.starts_with('-')
        && !trimmed.ends_with('-')
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
}

fn parse_env_logins(name: &str) -> Vec<String> {
    std::env::var(name)
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| valid_forge_login(s))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Guarded local-only routes for pull request shepherding and revival packets.
pub(crate) fn routes() -> Router<DaemonState> {
    Router::new()
        .route("/v1/prs", get(list_prs))
        .route("/v1/prs/track", post(track_pr))
        .route("/v1/prs/{id}", delete(untrack_pr))
        .route("/v1/prs/sweep", post(sweep_prs))
        .route("/v1/prs/revivals", get(list_revivals))
        .route("/v1/prs/revivals/{event_key}/ack", post(ack_revival))
}
const MAX_TRACKED_LIST: usize = 200;

static PR_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_pr_id(now_secs: u64) -> String {
    let seq = PR_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("pr-{now_secs:x}-{seq}")
}

type ShepherdFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// The pull request reads of the shepherd, so unit tests run offline.
pub trait ShepherdForge: Send + Sync {
    fn inspect_pr<'a>(
        &'a self,
        forge: ForgeKind,
        forge_host: &'a str,
        repo: &'a str,
        pr: u64,
    ) -> ShepherdFuture<'a, PrLiveObservation>;
    fn discover_prs<'a>(
        &'a self,
        forge: ForgeKind,
        forge_host: &'a str,
        owner: Option<&'a str>,
        author: Option<&'a str>,
    ) -> ShepherdFuture<'a, Vec<DiscoveredPr>>;
}

struct GhShepherd;

async fn run_gh(host: &str, args: &[&str]) -> Result<String, String> {
    let bin = forge_client::find_cli("gh").unwrap_or_else(|| std::path::PathBuf::from("gh"));
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd.env("GH_HOST", if host.is_empty() { "github.com" } else { host })
        .env_remove("GH_REPO");
    let output = tokio::time::timeout(GH_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("gh timed out after {}s", GH_TIMEOUT.as_secs()))?
        .map_err(|err| format!("failed to start gh: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            format!("gh exited with {}", output.status)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

async fn inspect_pr_view(
    raw: &str,
    forge_host: &str,
    repo: &str,
    pr: u64,
    lookup: impl AsyncFnOnce(Option<&str>, &str, u64, &str) -> Option<bool>,
) -> Result<PrLiveObservation, String> {
    let value: Value =
        serde_json::from_str(raw.trim()).map_err(|e| format!("invalid gh pr view JSON: {e}"))?;
    let mut obs = parse_pr_observation(&value)?;
    // A fork workflow can be held before it creates a check, even when
    // another service has already posted a status.
    if obs.state == PrState::Open
        && value["isCrossRepository"] == true
        && valid_sha(&obs.head_sha)
        && obs.failed_check.is_none()
        && obs.asking_check.is_none()
        && value["statusCheckRollup"]
            .as_array()
            .is_some_and(|checks| checks.iter().all(Value::is_object))
    {
        let host = (!forge_host.is_empty() && !forge_host.eq_ignore_ascii_case("github.com"))
            .then_some(forge_host);
        obs.action_required = lookup(host, repo, pr, &obs.head_sha).await.unwrap_or(false);
    }
    Ok(obs)
}

fn parse_pr_observation(value: &Value) -> Result<PrLiveObservation, String> {
    let state = match value.get("state").and_then(Value::as_str).unwrap_or("") {
        "OPEN" => PrState::Open,
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        other => return Err(format!("unknown PR state {other:?}")),
    };
    let is_draft = value
        .get("isDraft")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let head_sha = value
        .get("headRefOid")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let conflicting = matches!(
        value.get("mergeable").and_then(Value::as_str),
        Some("CONFLICTING")
    ) || matches!(
        value.get("mergeStateStatus").and_then(Value::as_str),
        Some("DIRTY")
    );
    let pr_author = value
        .get("author")
        .and_then(|a| a.get("login"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let updated_at_secs = value
        .get("updatedAt")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_secs)
        .unwrap_or(0);

    let name = |check: &Value| {
        check
            .get("name")
            .or_else(|| check.get("context"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let mut failed_check = None;
    let mut asking_check: Option<String> = None;
    if let Some(checks) = value["statusCheckRollup"].as_array() {
        for check in checks {
            let conclusion = check
                .get("conclusion")
                .or_else(|| check.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let completed = check
                .get("status")
                .is_none_or(|status| status == "COMPLETED");
            match conclusion.to_ascii_uppercase().as_str() {
                // Two of them can ask at once. Name the same one on every read.
                "ACTION_REQUIRED" if state == PrState::Open && completed => {
                    asking_check = asking_check.into_iter().chain(name(check)).min();
                }
                "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED" if failed_check.is_none() => {
                    failed_check = name(check);
                }
                _ => {}
            }
        }
    }

    let mut latest_external: Option<(u64, String, String)> = None;
    let consider = |acc: &mut Option<(u64, String, String)>, item: &Value, ts_key: &str| {
        let author = item
            .get("author")
            .and_then(|a| a.get("login"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if author.is_empty() || author.eq_ignore_ascii_case(pr_author) {
            return;
        }
        let Some(ts) = item
            .get(ts_key)
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_secs)
        else {
            return;
        };
        let body = item
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if acc.as_ref().is_none_or(|(prev, _, _)| ts >= *prev) {
            *acc = Some((ts, author.to_owned(), body));
        }
    };
    if let Some(comments) = value.get("comments").and_then(Value::as_array) {
        for c in comments {
            consider(&mut latest_external, c, "createdAt");
        }
    }
    if let Some(reviews) = value.get("reviews").and_then(Value::as_array) {
        for r in reviews {
            consider(&mut latest_external, r, "submittedAt");
        }
    }
    let (latest_external_activity_at, latest_external_author, latest_external_excerpt) =
        match latest_external {
            Some((ts, author, excerpt)) => (Some(ts), Some(author), Some(excerpt)),
            None => (None, None, None),
        };

    Ok(PrLiveObservation {
        state,
        is_draft,
        head_sha,
        conflicting,
        failed_check,
        asking_check,
        action_required: false,
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt,
        updated_at_secs,
    })
}

fn parse_search_results(
    host: &str,
    raw: &str,
    kind: TrackedPrKind,
) -> Result<Vec<DiscoveredPr>, String> {
    let eff_host = if host.is_empty() || host.eq_ignore_ascii_case("github.com") {
        String::new()
    } else {
        host.to_ascii_lowercase()
    };
    let items: Vec<Value> =
        serde_json::from_str(raw.trim()).map_err(|e| format!("invalid gh search prs JSON: {e}"))?;
    let mut out = Vec::new();
    for item in items {
        let Some(repo) = item
            .get("repository")
            .and_then(|r| r.get("nameWithOwner"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Some(pr) = item.get("number").and_then(Value::as_u64) else {
            continue;
        };
        let url = item
            .get("url")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                canonical_change_request_url(ForgeKind::GitHub, &eff_host, repo, pr)
            });
        let is_draft = item
            .get("isDraft")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let author = item
            .get("author")
            .and_then(|a| a.get("login"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if author.contains("dependabot") {
            continue;
        }
        out.push(DiscoveredPr {
            forge: ForgeKind::GitHub,
            forge_host: eff_host.clone(),
            repo: repo.to_ascii_lowercase(),
            pr,
            url,
            is_draft,
            kind,
        });
    }
    Ok(out)
}

impl ShepherdForge for GhShepherd {
    fn inspect_pr<'a>(
        &'a self,
        forge: ForgeKind,
        forge_host: &'a str,
        repo: &'a str,
        pr: u64,
    ) -> ShepherdFuture<'a, PrLiveObservation> {
        Box::pin(async move {
            if !forge.is_github() {
                return Err(GITHUB_ONLY.to_owned());
            }
            let num = pr.to_string();
            let fields = "state,isDraft,isCrossRepository,headRefOid,mergeable,mergeStateStatus,author,comments,reviews,statusCheckRollup,updatedAt";
            let out = run_gh(
                forge_host,
                &["pr", "view", &num, "-R", repo, "--json", fields],
            )
            .await?;
            inspect_pr_view(
                &out,
                forge_host,
                repo,
                pr,
                crate::landing::actions_need_attention,
            )
            .await
        })
    }

    fn discover_prs<'a>(
        &'a self,
        forge: ForgeKind,
        forge_host: &'a str,
        owner: Option<&'a str>,
        author: Option<&'a str>,
    ) -> ShepherdFuture<'a, Vec<DiscoveredPr>> {
        Box::pin(async move {
            if !forge.is_github() {
                return Err(GITHUB_ONLY.to_owned());
            }
            let mut found = Vec::new();
            let mut seen: HashSet<(String, u64)> = HashSet::new();
            for (flag, login, kind) in [
                ("--owner", owner, TrackedPrKind::Internal),
                ("--author", author, TrackedPrKind::External),
            ] {
                let Some(login) = login.map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if !valid_forge_login(login) {
                    let role = flag.trim_start_matches("--");
                    return Err(format!("invalid GitHub {role} `{login}`"));
                }
                let out = run_gh(
                    forge_host,
                    &[
                        "search",
                        "prs",
                        flag,
                        login,
                        "--state",
                        "open",
                        "--limit",
                        "50",
                        "--json",
                        "repository,number,url,isDraft,author",
                    ],
                )
                .await?;
                for item in parse_search_results(forge_host, &out, kind)? {
                    if seen.insert((item.repo.clone(), item.pr)) {
                        found.push(item);
                    }
                }
            }
            Ok(found)
        })
    }
}

impl DaemonState {
    /// Registers or updates a tracked pull request on this host.
    pub fn track_pr(
        &self,
        req: RegisterTrackedPrRequest,
    ) -> Result<TrackedPrRecord, (StatusCode, String)> {
        if !req.forge.is_github() {
            return Err((StatusCode::BAD_REQUEST, GITHUB_ONLY.to_owned()));
        }
        let (forge, forge_host, repo, pr, url) = if !req.url.trim().is_empty() {
            let parsed = parse_change_request_url(req.url.trim(), Some(req.forge))
                .map_err(|e| (StatusCode::BAD_REQUEST, e))?;
            let stored_host = if parsed
                .host
                .eq_ignore_ascii_case(parsed.forge.default_host())
            {
                String::new()
            } else {
                parsed.host
            };
            (
                parsed.forge,
                stored_host,
                parsed.repo,
                parsed.number,
                parsed.url,
            )
        } else {
            if !valid_forge_repo(req.forge, &req.repo) || req.pr == 0 {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "invalid repository `{}` or pr number for forge `{}`",
                        req.repo,
                        req.forge.as_str()
                    ),
                ));
            }
            let trimmed_host = req.forge_host.trim();
            if !trimmed_host.is_empty() && !valid_forge_host(trimmed_host) {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("invalid forge_host `{trimmed_host}`"),
                ));
            }
            let repo = req.repo.trim().to_ascii_lowercase();
            let eff = effective_host(req.forge, trimmed_host);
            let stored_host = if eff.eq_ignore_ascii_case(req.forge.default_host()) {
                String::new()
            } else {
                eff
            };
            let url = canonical_change_request_url(req.forge, &stored_host, &repo, req.pr);
            (req.forge, stored_host, repo, req.pr, url)
        };
        let now = Self::now_secs();
        let record = TrackedPrRecord {
            id: next_pr_id(now),
            forge,
            forge_host,
            repo,
            pr,
            url,
            kind: req.kind,
            origin_session: req.origin_session,
            head_sha: String::new(),
            is_draft: false,
            conflicting: false,
            checks_failed: false,
            state: "open".to_owned(),
            last_action: TrackedPrAction::None,
            last_notified_key: None,
            last_review_notified_at: 0,
            followup: req.followup,
            created_at_secs: now,
            updated_at_secs: now,
        };
        let db = self
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        // Tracking can also name a historical origin for revival. If it is
        // live, order the write against its final snapshot.
        let origin = record
            .origin_session
            .as_deref()
            .and_then(|id| self.resolve_live_session(id));
        let _delivery = origin
            .as_ref()
            .map(|(id, wrapper)| {
                self.admit_delivery(id, Some(wrapper)).ok_or_else(|| {
                    (
                        StatusCode::CONFLICT,
                        "The session changed or is closing. Choose a running session.".to_owned(),
                    )
                })
            })
            .transpose()?;
        db.tracked_pr_upsert(&self.host_id().0, &record)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    }

    /// Inserts a discovered pull/merge request without clobbering any existing tracked record.
    fn insert_discovered_pr(&self, item: &DiscoveredPr) -> Result<bool, (StatusCode, String)> {
        if !valid_forge_repo(item.forge, &item.repo) || item.pr == 0 {
            return Ok(false);
        }
        let repo = item.repo.to_ascii_lowercase();
        let stored_host = if item.forge_host.trim().is_empty()
            || item
                .forge_host
                .eq_ignore_ascii_case(item.forge.default_host())
        {
            String::new()
        } else {
            item.forge_host.trim().to_ascii_lowercase()
        };
        let url = canonical_change_request_url(item.forge, &stored_host, &repo, item.pr);
        let now = Self::now_secs();
        let record = TrackedPrRecord {
            id: next_pr_id(now),
            forge: item.forge,
            forge_host: stored_host,
            repo,
            pr: item.pr,
            url,
            kind: item.kind,
            origin_session: None,
            head_sha: String::new(),
            is_draft: false,
            conflicting: false,
            checks_failed: false,
            state: "open".to_owned(),
            last_action: TrackedPrAction::None,
            last_notified_key: None,
            last_review_notified_at: 0,
            followup: None,
            created_at_secs: now,
            updated_at_secs: now,
        };
        let db = self
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.tracked_pr_insert_if_missing(&self.host_id().0, &record)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    }

    /// Lists a page of tracked pull requests on this host, open requests first.
    pub fn list_tracked_prs(&self) -> Result<Vec<TrackedPrRecord>, (StatusCode, String)> {
        let db = self
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.tracked_prs_list(&self.host_id().0, MAX_TRACKED_LIST)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    }

    /// Lists unacknowledged revival packets persisted by the PR shepherd.
    pub fn list_pr_revivals(&self) -> Result<Vec<RevivalPacket>, (StatusCode, String)> {
        let db = self
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.pr_revivals_list(&self.host_id().0, MAX_TRACKED_LIST)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    }

    /// Marks a persisted revival packet acknowledged by `event_key`.
    pub fn ack_pr_revival(&self, event_key: &str) -> Result<bool, (StatusCode, String)> {
        let db = self
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.pr_revival_ack(&self.host_id().0, event_key, Self::now_secs())
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    }

    /// Removes a tracked pull request by id or `owner/repo#number`.
    pub fn untrack_pr(&self, id: &str) -> Result<bool, (StatusCode, String)> {
        let db = self
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.tracked_pr_delete(&self.host_id().0, id)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    }

    /// Sweeps tracked pull requests against `forge`, optionally discovering open PRs first.
    pub async fn sweep_tracked_prs_with(
        &self,
        forge: &dyn ShepherdForge,
        req: SweepTrackedPrsRequest,
    ) -> Result<SweepTrackedPrsResponse, (StatusCode, String)> {
        if let Some(owner) = req
            .discover_owner
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !valid_forge_login(owner)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("invalid discover_owner `{owner}`"),
            ));
        }
        if let Some(author) = req
            .discover_author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !valid_forge_login(author)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("invalid discover_author `{author}`"),
            ));
        }
        if let Some(host) = req
            .forge_host
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !valid_forge_host(host)
        {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("invalid forge_host `{host}`"),
            ));
        }

        let discover_host = req.forge_host.as_deref().unwrap_or("");
        let discover_forge = req.forge.unwrap_or_default();
        let mut response = SweepTrackedPrsResponse::default();
        if req.discover_owner.is_some() || req.discover_author.is_some() {
            let discovered = forge
                .discover_prs(
                    discover_forge,
                    discover_host,
                    req.discover_owner.as_deref(),
                    req.discover_author.as_deref(),
                )
                .await
                .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
            let state = self.clone();
            let newly_inserted = crate::blocking::run(move || {
                let mut seen: HashSet<(ForgeKind, String, String, u64)> = HashSet::new();
                let mut count = 0usize;
                // Process Internal items before External so owned-org PRs are never
                // misclassified as external when both owner and author are supplied.
                for kind in [TrackedPrKind::Internal, TrackedPrKind::External] {
                    for item in discovered.iter().filter(|item| item.kind == kind) {
                        if seen.insert((
                            item.forge,
                            item.forge_host.to_ascii_lowercase(),
                            item.repo.to_ascii_lowercase(),
                            item.pr,
                        )) && state.insert_discovered_pr(item)?
                        {
                            count += 1;
                        }
                    }
                }
                Ok::<usize, (StatusCode, String)>(count)
            })
            .await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
            response.discovered = newly_inserted;
        }

        let stale_after = req.stale_after_secs.unwrap_or(DEFAULT_STALE_AFTER_SECS);
        let state_for_list = self.clone();
        let active_records = crate::blocking::run(move || {
            let db = state_for_list
                .vapor_store()
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            db.tracked_prs_to_inspect(&state_for_list.host_id().0, MAX_TRACKED_LIST)
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
        if active_records.is_empty() {
            return Ok(response);
        }
        let now = Self::now_secs();
        let mut inspected: Vec<(TrackedPrRecord, PrLiveObservation)> = Vec::new();
        for chunk in active_records.chunks(MAX_CONCURRENT_INSPECTS) {
            let futs = chunk
                .iter()
                .map(|rec| forge.inspect_pr(rec.forge, &rec.forge_host, &rec.repo, rec.pr));
            let results = futures_util::future::join_all(futs).await;
            for (rec, res) in chunk.iter().cloned().zip(results) {
                if let Ok(obs) = res {
                    inspected.push((rec, obs));
                }
            }
        }

        let state_for_apply = self.clone();
        let apply_result = crate::blocking::run(move || {
            let host = state_for_apply.host_id().0.clone();
            let db = state_for_apply
                .vapor_store()
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let mut checked = 0usize;
            let mut notifications_queued = 0usize;
            let mut followups_triggered = 0usize;
            let mut revivals = Vec::new();

            for (mut record, obs) in inspected {
                checked += 1;
                let origin_live = record
                    .origin_session
                    .as_deref()
                    .is_some_and(|s| state_for_apply.resolve_live_session(s).is_some());
                let effects = evaluate_tracked_pr(&mut record, &obs, origin_live, now, stale_after);
                let mut all_delivered = true;

                for effect in effects {
                    match effect {
                        ShepherdEffect::NotifyLiveSession {
                            session_id,
                            key,
                            mode,
                            text,
                        } => {
                            let meta = InboxMessageMeta {
                                message_id: key.clone(),
                                from_session: Some("pr-shepherd".to_owned()),
                                correlation_id: Some(key.clone()),
                                delivery_mode: mode,
                                expects_reply: false,
                                reply_to_id: None,
                                created: now,
                            };
                            match state_for_apply.queue_session_message_with_meta(
                                &session_id,
                                &key,
                                &text,
                                meta,
                            ) {
                                Ok(crate::inbox::Queued::Queued) => {
                                    notifications_queued += 1;
                                }
                                Ok(crate::inbox::Queued::AlreadyQueued) => {}
                                Ok(crate::inbox::Queued::NoSession) | Err(_) => {
                                    // Live session vanished or refused key: fall back to a
                                    // durable revival packet instead of dropping the event.
                                    let packet = build_revival_packet(
                                        &record,
                                        record.last_action,
                                        key,
                                        text,
                                    );
                                    if db.pr_revival_put(&host, &packet, now).is_ok() {
                                        revivals.push(packet);
                                    } else {
                                        all_delivered = false;
                                    }
                                }
                            }
                        }
                        ShepherdEffect::EmitRevival { packet } => {
                            if db.pr_revival_put(&host, &packet, now).is_ok() {
                                revivals.push(packet);
                            } else {
                                all_delivered = false;
                            }
                        }
                        ShepherdEffect::TriggerFollowup { .. } => {
                            followups_triggered += 1;
                        }
                    }
                }

                // Persist updated deduplication/trigger markers only once every
                // emitted effect was durably queued or stored in `pr_revivals`.
                if all_delivered {
                    let _ = db.tracked_pr_save(&record);
                }
            }
            Ok::<_, (StatusCode, String)>((
                checked,
                notifications_queued,
                followups_triggered,
                revivals,
            ))
        })
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

        response.checked = apply_result.0;
        response.notifications_queued = apply_result.1;
        response.followups_triggered = apply_result.2;
        response.revivals = apply_result.3;
        Ok(response)
    }

    /// Spawns the background PR shepherd loop (default 15-minute cadence).
    /// Set `VAPOR_PR_SHEPHERD_INTERVAL_SECS=0` to disable automatic background sweeps.
    /// Optional `VAPOR_PR_SHEPHERD_OWNERS` and `VAPOR_PR_SHEPHERD_AUTHORS` (comma-separated)
    /// enable automatic open pull request discovery on each sweep.
    pub fn spawn_pr_shepherd_supervisor(&self) -> tokio::task::JoinHandle<()> {
        let interval_secs = std::env::var("VAPOR_PR_SHEPHERD_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_SHEPHERD_INTERVAL_SECS);
        let owners = parse_env_logins("VAPOR_PR_SHEPHERD_OWNERS");
        let authors = parse_env_logins("VAPOR_PR_SHEPHERD_AUTHORS");
        let state = self.clone();
        crate::spawn_background(async move {
            if interval_secs == 0 {
                return;
            }
            let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs.max(60)));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip immediate tick at startup so daemon boot stays instant.
            ticker.tick().await;
            let forge = GhShepherd;
            loop {
                ticker.tick().await;
                if !owners.is_empty() || !authors.is_empty() {
                    // Discover every configured owner before any author so owned-org PRs
                    // are always classified as Internal, then run a single sweep pass.
                    let mut all_discovered = Vec::new();
                    for owner in &owners {
                        if let Ok(items) = forge
                            .discover_prs(ForgeKind::GitHub, "", Some(owner.as_str()), None)
                            .await
                        {
                            all_discovered.extend(items);
                        }
                    }
                    for author in &authors {
                        if let Ok(items) = forge
                            .discover_prs(ForgeKind::GitHub, "", None, Some(author.as_str()))
                            .await
                        {
                            all_discovered.extend(items);
                        }
                    }
                    let state_ins = state.clone();
                    let _ = crate::blocking::run(move || {
                        let mut seen: HashSet<(ForgeKind, String, String, u64)> = HashSet::new();
                        for item in &all_discovered {
                            if seen.insert((
                                item.forge,
                                item.forge_host.to_ascii_lowercase(),
                                item.repo.to_ascii_lowercase(),
                                item.pr,
                            )) {
                                let _ = state_ins.insert_discovered_pr(item);
                            }
                        }
                    })
                    .await;
                }
                let _ = state
                    .sweep_tracked_prs_with(&forge, SweepTrackedPrsRequest::default())
                    .await;
            }
        })
    }
}

/// `GET /v1/prs`
pub(crate) async fn list_prs(
    State(state): State<DaemonState>,
) -> Result<Json<Vec<TrackedPrRecord>>, (StatusCode, String)> {
    let prs = crate::blocking::run(move || state.list_tracked_prs())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(prs))
}

/// `GET /v1/prs/revivals`
pub(crate) async fn list_revivals(
    State(state): State<DaemonState>,
) -> Result<Json<Vec<RevivalPacket>>, (StatusCode, String)> {
    let revivals = crate::blocking::run(move || state.list_pr_revivals())
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(revivals))
}

/// `POST /v1/prs/revivals/{event_key}/ack`
pub(crate) async fn ack_revival(
    State(state): State<DaemonState>,
    UrlPath(event_key): UrlPath<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let acked = crate::blocking::run(move || state.ack_pr_revival(&event_key))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    if acked {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            "unknown or already acknowledged revival packet".to_owned(),
        ))
    }
}

/// `POST /v1/prs/track`
pub(crate) async fn track_pr(
    State(state): State<DaemonState>,
    Json(body): Json<RegisterTrackedPrRequest>,
) -> Result<Json<TrackedPrRecord>, (StatusCode, String)> {
    let record = crate::blocking::run(move || state.track_pr(body))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(record))
}

/// `DELETE /v1/prs/{id}`
pub(crate) async fn untrack_pr(
    State(state): State<DaemonState>,
    UrlPath(id): UrlPath<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    let removed = crate::blocking::run(move || state.untrack_pr(&id))
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            "unknown tracked pull request".to_owned(),
        ))
    }
}

/// `POST /v1/prs/sweep`
pub(crate) async fn sweep_prs(
    State(state): State<DaemonState>,
    Json(body): Json<SweepTrackedPrsRequest>,
) -> Result<Json<SweepTrackedPrsResponse>, (StatusCode, String)> {
    let forge = GhShepherd;
    let report = state.sweep_tracked_prs_with(&forge, body).await?;
    Ok(Json(report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use vapor_proto::{
        AccountId, AccountReadiness, AccountRecord, AdoptSessionRequest, MessageDeliveryMode,
        PrFollowupObligation, ProviderKind, SessionId,
    };

    struct FakeShepherdForge {
        observations: HashMap<(String, u64), PrLiveObservation>,
    }

    impl ShepherdForge for FakeShepherdForge {
        fn inspect_pr<'a>(
            &'a self,
            _forge: ForgeKind,
            _forge_host: &'a str,
            repo: &'a str,
            pr: u64,
        ) -> ShepherdFuture<'a, PrLiveObservation> {
            let key = (repo.to_ascii_lowercase(), pr);
            let obs = self
                .observations
                .get(&key)
                .cloned()
                .ok_or_else(|| format!("missing fixture for {repo}#{pr}"));
            Box::pin(async move { obs })
        }

        fn discover_prs<'a>(
            &'a self,
            _forge: ForgeKind,
            _forge_host: &'a str,
            _owner: Option<&'a str>,
            _author: Option<&'a str>,
        ) -> ShepherdFuture<'a, Vec<DiscoveredPr>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[test]
    fn parses_rfc3339_and_pr_observation_with_external_review_comment() {
        assert_eq!(
            parse_rfc3339_secs("2026-12-11T02:07:13Z"),
            Some(1_796_954_833)
        );
        let json = r#"{
            "state": "OPEN",
            "isDraft": false,
            "headRefOid": "2077b496cefe0d43028d7c07e899a8784a43793d",
            "mergeable": "MERGEABLE",
            "mergeStateStatus": "CLEAN",
            "author": {"login": "hraness"},
            "updatedAt": "2026-12-11T02:07:13Z",
            "comments": [
                {"author": {"login": "hraness"}, "body": "self comment", "createdAt": "2026-12-10T01:00:00Z"},
                {"author": {"login": "ystreet"}, "body": "Please remove the Co-Authored-By.\n\nLGTM.", "createdAt": "2026-12-11T02:07:13Z"}
            ],
            "reviews": [],
            "statusCheckRollup": []
        }"#;
        let obs = parse_pr_observation(&serde_json::from_str(json).unwrap()).unwrap();
        assert_eq!(obs.state, PrState::Open);
        assert_eq!(obs.latest_external_author.as_deref(), Some("ystreet"));
        assert!(
            obs.latest_external_excerpt
                .as_deref()
                .unwrap()
                .contains("Co-Authored-By")
        );
    }

    async fn unexpected_lookup(_: Option<&str>, _: &str, _: u64, _: &str) -> Option<bool> {
        panic!("unexpected Actions lookup")
    }

    #[tokio::test]
    async fn open_fork_with_an_empty_rollup_checks_actions_on_the_same_host_and_head() {
        let head = "a".repeat(40);
        let view = serde_json::json!({
            "state":"OPEN", "isCrossRepository":true, "headRefOid":head,
            "statusCheckRollup":[]
        });
        for (host, expected) in [
            ("", None),
            ("github.com", None),
            ("git.example.org", Some("git.example.org")),
        ] {
            let obs = inspect_pr_view(
                &view.to_string(),
                host,
                "org/repo",
                7,
                async |h, repo, pr, sha| {
                    assert_eq!((h, repo, pr, sha), (expected, "org/repo", 7, head.as_str()));
                    Some(true)
                },
            )
            .await
            .unwrap();
            assert!(obs.action_required);
            assert_eq!(obs.failed_check, None);
        }
        for (name, invalid) in [
            ("state", serde_json::json!("CLOSED")),
            ("state", serde_json::json!("MERGED")),
            ("headRefOid", serde_json::json!("abc")),
            ("isCrossRepository", serde_json::json!(false)),
            ("statusCheckRollup", Value::Null),
            ("statusCheckRollup", serde_json::json!({})),
            ("statusCheckRollup", serde_json::json!([null])),
        ] {
            let mut other = view.clone();
            other[name] = invalid;
            let obs = inspect_pr_view(&other.to_string(), "", "org/repo", 7, unexpected_lookup)
                .await
                .unwrap();
            assert!(!obs.action_required);
        }
        let mut unrelated = view.clone();
        unrelated["statusCheckRollup"] = serde_json::json!([{"context":"lint","state":"SUCCESS"}]);
        let obs = inspect_pr_view(
            &unrelated.to_string(),
            "",
            "org/repo",
            7,
            async |_, _, _, _| Some(true),
        )
        .await
        .unwrap();
        assert!(obs.action_required);
        let mut missing = view;
        missing.as_object_mut().unwrap().remove("statusCheckRollup");
        let obs = inspect_pr_view(&missing.to_string(), "", "org/repo", 7, unexpected_lookup)
            .await
            .unwrap();
        assert!(!obs.action_required);
        assert!(
            inspect_pr_view("{", "", "org/repo", 7, unexpected_lookup)
                .await
                .is_err()
        );
    }

    // [land.commit] The check is no workflow that GitHub holds, and it clears on a retry.
    #[tokio::test]
    async fn a_check_that_asks_for_action_is_named_until_it_runs_again() {
        for (status, conclusion, asks) in [
            ("COMPLETED", "ACTION_REQUIRED", Some("DCO")),
            ("IN_PROGRESS", "ACTION_REQUIRED", None),
            ("IN_PROGRESS", "", None),
            ("COMPLETED", "SUCCESS", None),
        ] {
            let view = serde_json::json!({
                "state":"OPEN", "isCrossRepository":true, "headRefOid":"a".repeat(40),
                "statusCheckRollup":[{"name":"DCO","status":status,"conclusion":conclusion}]
            });
            let mut read_runs = false;
            let obs = inspect_pr_view(&view.to_string(), "", "org/repo", 7, async |_, _, _, _| {
                read_runs = true;
                Some(true)
            })
            .await
            .unwrap();
            assert_eq!(obs.asking_check.as_deref(), asks, "{status} {conclusion}");
            assert_eq!(obs.failed_check, None, "{status} {conclusion}");
            // The check comes first, so its workflows can wait for the next look.
            assert_eq!(read_runs, asks.is_none(), "{status} {conclusion}");
            assert_eq!(obs.action_required, asks.is_none(), "{status} {conclusion}");
        }
        let mut merged = serde_json::json!({
            "state":"OPEN", "statusCheckRollup":[
                {"name":"lint","status":"COMPLETED","conclusion":"FAILURE"},
                {"name":"DCO","status":"COMPLETED","conclusion":"ACTION_REQUIRED"},
                {"name":"Build","status":"COMPLETED","conclusion":"ACTION_REQUIRED"}
            ]
        });
        // The order GitHub lists them in says nothing about them.
        for _ in 0..2 {
            let obs = parse_pr_observation(&merged).unwrap();
            assert_eq!(obs.failed_check.as_deref(), Some("lint"));
            assert_eq!(obs.asking_check.as_deref(), Some("Build"));
            merged["statusCheckRollup"]
                .as_array_mut()
                .unwrap()
                .reverse();
        }
        merged["state"] = serde_json::json!("MERGED");
        assert_eq!(parse_pr_observation(&merged).unwrap().asking_check, None);
    }

    /// A running session of the wrapper `wrap-turn`.
    async fn session(state: &DaemonState) -> String {
        state
            .upsert_account(AccountRecord {
                facets: Default::default(),
                id: AccountId("codex:work".into()),
                label: "work".into(),
                provider: ProviderKind::Codex,
                host_id: None,
                pinned_host: None,
                config_dir: None,
                readiness: AccountReadiness::Ready,
                usage: None,
                active_sessions: 0,
                active_frontier_sessions: 0,
                supports_images: true,
            })
            .await
            .unwrap();
        state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("wrap-turn".into()),
                account_id: AccountId("codex:work".into()),
                provider: ProviderKind::Codex,
                cwd: "/work/vapor".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn sweep_delivers_btw_to_live_session_and_triggers_followup_on_merge() {
        let state = DaemonState::new(Default::default(), None, None);
        let rec_id = session(&state).await;

        state
            .track_pr(RegisterTrackedPrRequest {
                forge: ForgeKind::GitHub,
                forge_host: String::new(),
                repo: "ystreet/turn-proto".into(),
                pr: 121,
                url: String::new(),
                kind: TrackedPrKind::External,
                origin_session: Some(rec_id.clone()),
                followup: Some(PrFollowupObligation {
                    target_repo: "vaportown/vapor".into(),
                    goal: "Bump turn-proto crate".into(),
                    context_ref: None,
                    triggered_at_secs: None,
                }),
            })
            .unwrap();

        let mut observations = HashMap::new();
        observations.insert(
            ("ystreet/turn-proto".to_owned(), 121),
            PrLiveObservation {
                state: PrState::Open,
                is_draft: false,
                head_sha: "2077b49".into(),
                conflicting: false,
                failed_check: None,
                asking_check: None,
                action_required: false,
                latest_external_activity_at: Some(1_796_954_833),
                latest_external_author: Some("ystreet".into()),
                latest_external_excerpt: Some("Please remove Co-Authored-By. LGTM.".into()),
                updated_at_secs: 1_796_954_833,
            },
        );
        let forge = FakeShepherdForge { observations };
        let sweep1 = state
            .sweep_tracked_prs_with(&forge, SweepTrackedPrsRequest::default())
            .await
            .unwrap();
        assert_eq!(sweep1.checked, 1);
        assert_eq!(sweep1.notifications_queued, 1);
        assert!(sweep1.revivals.is_empty());

        // Claiming while actively working with supports_btw=true delivers the `/btw` alert!
        let msg = state
            .claim_session_message(
                "wrap-turn",
                vapor_proto::SessionDeliveryState::ActivelyWorking,
                true,
            )
            .unwrap()
            .expect("expected btw review alert while actively working");
        assert_eq!(msg.delivery_mode, MessageDeliveryMode::BtwSideChat);
        assert!(msg.text.contains("ystreet"));

        // Now mark the external PR merged -> triggers follow-up once!
        let mut merged_obs = HashMap::new();
        merged_obs.insert(
            ("ystreet/turn-proto".to_owned(), 121),
            PrLiveObservation {
                state: PrState::Merged,
                is_draft: false,
                head_sha: "e593057".into(),
                conflicting: false,
                failed_check: None,
                asking_check: None,
                action_required: false,
                latest_external_activity_at: None,
                latest_external_author: None,
                latest_external_excerpt: None,
                updated_at_secs: 1_796_960_000,
            },
        );
        let merged_forge = FakeShepherdForge {
            observations: merged_obs,
        };
        let sweep2 = state
            .sweep_tracked_prs_with(&merged_forge, SweepTrackedPrsRequest::default())
            .await
            .unwrap();
        assert_eq!(sweep2.followups_triggered, 1);
    }

    // A session stays listed until its wrapper reports the exit, also once its pane closed. It
    // takes no line then, so each update waits as a revival that names the action of its own
    // pull request.
    #[tokio::test]
    async fn an_update_that_a_closing_session_cannot_take_keeps_its_action_as_a_revival() {
        use TrackedPrAction::{
            ActionRequired, ChecksFailed, Conflict, MergedFollowup, ReviewRequested, Stale,
        };
        let state = DaemonState::new(Default::default(), None, None);
        let id = session(&state).await;
        let quiet = PrLiveObservation {
            state: PrState::Open,
            is_draft: false,
            head_sha: "2077b49".into(),
            conflicting: false,
            failed_check: None,
            asking_check: None,
            action_required: false,
            latest_external_activity_at: None,
            latest_external_author: None,
            latest_external_excerpt: None,
            updated_at_secs: 0,
        };
        let confirm = "permission before closing, commenting, or pushing";
        // What a pull request shows, the action for it, and what the prompt advises.
        type Change = fn(&mut PrLiveObservation);
        let updates: [(Change, TrackedPrAction, &str); 6] = [
            (|seen| seen.conflicting = true, Conflict, confirm),
            (
                |seen| seen.failed_check = Some("test".into()),
                ChecksFailed,
                confirm,
            ),
            (
                |seen| seen.asking_check = Some("DCO".into()),
                ActionRequired,
                "leave that to a maintainer",
            ),
            (
                |seen| seen.latest_external_activity_at = Some(1_796_954_833),
                ReviewRequested,
                confirm,
            ),
            (|seen| seen.updated_at_secs = 1, Stale, "base branch"),
            (
                |seen| seen.state = PrState::Merged,
                MergedFollowup,
                "Bump turn-proto crate",
            ),
        ];
        let mut observations = HashMap::new();
        for (pr, (change, action, _)) in (1..).zip(&updates) {
            let followup = (*action == MergedFollowup).then(|| PrFollowupObligation {
                target_repo: "vaportown/vapor".into(),
                goal: "Bump turn-proto crate".into(),
                context_ref: None,
                triggered_at_secs: None,
            });
            let tracked = state.track_pr(RegisterTrackedPrRequest {
                forge: ForgeKind::GitHub,
                forge_host: String::new(),
                repo: "o/r".into(),
                pr,
                url: String::new(),
                kind: TrackedPrKind::External,
                origin_session: Some(id.clone()),
                followup,
            });
            tracked.unwrap();
            let mut seen = quiet.clone();
            change(&mut seen);
            observations.insert(("o/r".to_owned(), pr), seen);
        }
        state
            .change_session(&id, |task| {
                use crate::home::actions::{ENDED, Ended};
                let closed = serde_json::json!(Ended::Closed);
                task.facets.insert(ENDED.into(), closed);
            })
            .await;
        assert!(state.resolve_live_session(&id).is_some());

        let forge = FakeShepherdForge { observations };
        let sweep = async || {
            let swept = state.sweep_tracked_prs_with(&forge, SweepTrackedPrsRequest::default());
            swept.await.unwrap()
        };
        let swept = sweep().await;
        assert_eq!((swept.checked, swept.notifications_queued), (6, 0));

        let mut waiting = state.list_pr_revivals().unwrap();
        waiting.sort_by_key(|packet| packet.pr);
        assert_eq!(waiting.len(), updates.len());
        for (packet, (pr, (_, action, advice))) in waiting.iter().zip((1..).zip(&updates)) {
            assert_eq!((packet.pr, packet.action), (pr, *action));
            let prompt = &packet.evaluation_prompt;
            assert!(
                prompt.contains(&packet.summary) && prompt.contains(advice),
                "{prompt}"
            );
        }

        // Each update was told once. The next sweep adds nothing.
        assert!(sweep().await.revivals.is_empty());
        assert_eq!(state.list_pr_revivals().unwrap().len(), 6);
    }

    #[tokio::test]
    async fn shepherd_pr_reaches_open_work_beyond_a_full_page_of_completed_rows() {
        let state = DaemonState::new(Default::default(), None, None);
        let db = state.vapor_store().unwrap();
        for pr in 1..=MAX_TRACKED_LIST as u64 + 1 {
            let mut row = state
                .track_pr(RegisterTrackedPrRequest {
                    forge: ForgeKind::GitHub,
                    forge_host: String::new(),
                    repo: "org/project".into(),
                    pr,
                    url: String::new(),
                    kind: TrackedPrKind::Internal,
                    origin_session: None,
                    followup: None,
                })
                .unwrap();
            row.updated_at_secs = pr;
            if pr != 1 {
                row.state = "merged".into();
            }
            db.tracked_pr_save(&row).unwrap();
        }
        assert_eq!(state.list_tracked_prs().unwrap()[0].pr, 1);
        let forge = FakeShepherdForge {
            observations: HashMap::from([(
                ("org/project".into(), 1),
                parse_pr_observation(
                    &serde_json::json!({"state":"OPEN", "headRefOid":"a".repeat(40)}),
                )
                .unwrap(),
            )]),
        };
        let result = state
            .sweep_tracked_prs_with(&forge, Default::default())
            .await
            .unwrap();
        assert_eq!(result.checked, 1);
    }

    #[tokio::test]
    async fn ended_session_persists_durable_revival_and_discovery_preserves_internal_kind() {
        struct DiscoveringForge {
            discovered: Vec<DiscoveredPr>,
            observations: HashMap<(String, u64), PrLiveObservation>,
        }
        impl ShepherdForge for DiscoveringForge {
            fn inspect_pr<'a>(
                &'a self,
                _forge: ForgeKind,
                _forge_host: &'a str,
                repo: &'a str,
                pr: u64,
            ) -> ShepherdFuture<'a, PrLiveObservation> {
                let key = (repo.to_ascii_lowercase(), pr);
                let obs = self
                    .observations
                    .get(&key)
                    .cloned()
                    .ok_or_else(|| format!("missing {repo}#{pr}"));
                Box::pin(async move { obs })
            }
            fn discover_prs<'a>(
                &'a self,
                _forge: ForgeKind,
                _forge_host: &'a str,
                _owner: Option<&'a str>,
                _author: Option<&'a str>,
            ) -> ShepherdFuture<'a, Vec<DiscoveredPr>> {
                let items = self.discovered.clone();
                Box::pin(async move { Ok(items) })
            }
        }

        let state = DaemonState::new(Default::default(), None, None);
        // Discovery returning the same owned-org PR as both External and Internal keeps Internal
        // and counts it once, and subsequent sweeps count 0 new discoveries.
        let mut observations = HashMap::new();
        observations.insert(
            ("vaportown/vapor".to_owned(), 295),
            PrLiveObservation {
                state: PrState::Open,
                is_draft: false,
                head_sha: "abc1234".into(),
                conflicting: true,
                failed_check: None,
                asking_check: None,
                action_required: false,
                latest_external_activity_at: None,
                latest_external_author: None,
                latest_external_excerpt: None,
                updated_at_secs: 1_796_954_833,
            },
        );
        let forge = DiscoveringForge {
            discovered: vec![
                DiscoveredPr {
                    forge: ForgeKind::GitHub,
                    forge_host: String::new(),
                    repo: "vaportown/vapor".into(),
                    pr: 295,
                    url: "https://github.com/vaportown/vapor/pull/295".into(),
                    is_draft: false,
                    kind: TrackedPrKind::External,
                },
                DiscoveredPr {
                    forge: ForgeKind::GitHub,
                    forge_host: String::new(),
                    repo: "vaportown/vapor".into(),
                    pr: 295,
                    url: "https://github.com/vaportown/vapor/pull/295".into(),
                    is_draft: false,
                    kind: TrackedPrKind::Internal,
                },
            ],
            observations,
        };
        let req = SweepTrackedPrsRequest {
            forge: None,
            forge_host: None,
            discover_owner: Some("vaportown".into()),
            discover_author: Some("hraness".into()),
            stale_after_secs: None,
        };
        let first = state
            .sweep_tracked_prs_with(&forge, req.clone())
            .await
            .unwrap();
        assert_eq!(first.discovered, 1);
        assert_eq!(first.revivals.len(), 1);

        let list = state.list_tracked_prs().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].kind, TrackedPrKind::Internal);

        // Revival packet is durably stored in pr_revivals and can be listed & acked.
        let pending = state.list_pr_revivals().unwrap();
        assert_eq!(pending.len(), 1);
        assert!(!pending[0].event_key.is_empty());
        assert!(state.ack_pr_revival(&pending[0].event_key).unwrap());
        assert!(state.list_pr_revivals().unwrap().is_empty());

        // Second sweep does not over-count discovered PRs.
        let second = state.sweep_tracked_prs_with(&forge, req).await.unwrap();
        assert_eq!(second.discovered, 0);
    }
}
