// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pull request shepherd: tracks internal and external pull requests across
//! restarts, monitors review feedback, conflicts, CI failures, and merges,
//! delivers courteous alerts to live sessions, builds ground-truth session
//! revival packets when the originating session exited, and triggers linked
//! post-merge follow-up obligations.

use std::future::Future;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::{
    Json,
    extract::{Path as UrlPath, State},
    http::StatusCode,
};
use serde_json::Value;
use vapor_core::landing::{PrState, valid_repo};
use vapor_core::shepherd::{
    DEFAULT_STALE_AFTER_SECS, PrLiveObservation, ShepherdEffect, evaluate_tracked_pr,
};
use vapor_proto::{
    RegisterTrackedPrRequest, SweepTrackedPrsRequest, SweepTrackedPrsResponse, TrackedPrAction,
    TrackedPrKind, TrackedPrRecord,
};
use vapor_store::shepherd::InboxMessageMeta;

use crate::DaemonState;

const GH_TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_SHEPHERD_INTERVAL_SECS: u64 = 15 * 60;
const MAX_TRACKED_LIST: usize = 200;

static PR_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_pr_id(now_secs: u64) -> String {
    let seq = PR_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("pr-{now_secs:x}-{seq}")
}

/// Discovered open pull request returned by `gh search prs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPr {
    pub repo: String,
    pub pr: u64,
    pub url: String,
    pub is_draft: bool,
    pub kind: TrackedPrKind,
}

type ShepherdFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// Forge abstraction for pull request shepherding so unit tests run offline.
pub trait ShepherdForge: Send + Sync {
    fn inspect_pr<'a>(&'a self, repo: &'a str, pr: u64) -> ShepherdFuture<'a, PrLiveObservation>;
    fn discover_prs<'a>(
        &'a self,
        owner: Option<&'a str>,
        author: Option<&'a str>,
    ) -> ShepherdFuture<'a, Vec<DiscoveredPr>>;
}

struct GhShepherdForge;

async fn run_gh(args: &[&str]) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("gh");
    cmd.args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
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

/// Parses an RFC-3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into Unix seconds.
pub(crate) fn parse_rfc3339_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.len() < 20 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u64 = s.get(11..13)?.parse().ok()?;
    let min: u64 = s.get(14..16)?.parse().ok()?;
    let sec: u64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // Howard Hinnant civil-from-days inverse (UTC).
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = u64::try_from(y - era * 400).ok()?;
    let m_adj = if month > 2 {
        u64::from(month - 3)
    } else {
        u64::from(month + 9)
    };
    let doy = (153 * m_adj + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + i64::try_from(doe).ok()? - 719_468;
    if days < 0 {
        return None;
    }
    Some(u64::try_from(days).ok()? * 86_400 + hour * 3_600 + min * 60 + sec)
}

/// Parses `gh pr view --json state,isDraft,headRefOid,mergeable,mergeStateStatus,author,comments,reviews,statusCheckRollup,updatedAt`.
pub(crate) fn parse_pr_observation(raw: &str) -> Result<PrLiveObservation, String> {
    let value: Value =
        serde_json::from_str(raw.trim()).map_err(|e| format!("invalid gh pr view JSON: {e}"))?;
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

    let failed_check = value
        .get("statusCheckRollup")
        .and_then(Value::as_array)
        .and_then(|checks| {
            checks.iter().find_map(|c| {
                let conclusion = c
                    .get("conclusion")
                    .or_else(|| c.get("state"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if matches!(
                    conclusion.to_ascii_uppercase().as_str(),
                    "FAILURE" | "ERROR" | "TIMED_OUT" | "CANCELLED"
                ) {
                    c.get("name")
                        .or_else(|| c.get("context"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                } else {
                    None
                }
            })
        });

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
        latest_external_activity_at,
        latest_external_author,
        latest_external_excerpt,
        updated_at_secs,
    })
}

fn parse_search_results(raw: &str, kind: TrackedPrKind) -> Result<Vec<DiscoveredPr>, String> {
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
            .unwrap_or_else(|| format!("https://github.com/{repo}/pull/{pr}"));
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
            repo: repo.to_ascii_lowercase(),
            pr,
            url,
            is_draft,
            kind,
        });
    }
    Ok(out)
}

impl ShepherdForge for GhShepherdForge {
    fn inspect_pr<'a>(&'a self, repo: &'a str, pr: u64) -> ShepherdFuture<'a, PrLiveObservation> {
        Box::pin(async move {
            let num = pr.to_string();
            let fields = "state,isDraft,headRefOid,mergeable,mergeStateStatus,author,comments,reviews,statusCheckRollup,updatedAt";
            let out = run_gh(&["pr", "view", &num, "-R", repo, "--json", fields]).await?;
            parse_pr_observation(&out)
        })
    }

    fn discover_prs<'a>(
        &'a self,
        owner: Option<&'a str>,
        author: Option<&'a str>,
    ) -> ShepherdFuture<'a, Vec<DiscoveredPr>> {
        Box::pin(async move {
            let mut found = Vec::new();
            if let Some(owner) = owner.filter(|s| !s.trim().is_empty()) {
                let out = run_gh(&[
                    "search",
                    "prs",
                    "--owner",
                    owner,
                    "--state",
                    "open",
                    "--limit",
                    "50",
                    "--json",
                    "repository,number,url,isDraft,author",
                ])
                .await?;
                found.extend(parse_search_results(&out, TrackedPrKind::Internal)?);
            }
            if let Some(author) = author.filter(|s| !s.trim().is_empty()) {
                let out = run_gh(&[
                    "search",
                    "prs",
                    "--author",
                    author,
                    "--state",
                    "open",
                    "--limit",
                    "50",
                    "--json",
                    "repository,number,url,isDraft,author",
                ])
                .await?;
                found.extend(parse_search_results(&out, TrackedPrKind::External)?);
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
        if !valid_repo(&req.repo) || req.pr == 0 {
            return Err((
                StatusCode::BAD_REQUEST,
                "repo must be owner/name and pr must be > 0".to_owned(),
            ));
        }
        let repo = req.repo.to_ascii_lowercase();
        let url = if req.url.trim().is_empty() {
            format!("https://github.com/{repo}/pull/{}", req.pr)
        } else {
            req.url.trim().to_owned()
        };
        let now = Self::now_secs();
        let record = TrackedPrRecord {
            id: next_pr_id(now),
            repo,
            pr: req.pr,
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
            followup: req.followup,
            created_at_secs: now,
            updated_at_secs: now,
        };
        let db = self
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.tracked_pr_upsert(&self.host_id().0, &record)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    }

    /// Lists all pull requests tracked by this host.
    pub fn list_tracked_prs(&self) -> Result<Vec<TrackedPrRecord>, (StatusCode, String)> {
        let db = self
            .vapor_store()
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.tracked_prs_list(&self.host_id().0, MAX_TRACKED_LIST)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e))
    }

    /// Removes a tracked pull request by id.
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
        let mut response = SweepTrackedPrsResponse::default();
        if req.discover_owner.is_some() || req.discover_author.is_some() {
            let discovered = forge
                .discover_prs(
                    req.discover_owner.as_deref(),
                    req.discover_author.as_deref(),
                )
                .await
                .map_err(|e| (StatusCode::BAD_GATEWAY, e))?;
            for item in discovered {
                let _ = self.track_pr(RegisterTrackedPrRequest {
                    repo: item.repo,
                    pr: item.pr,
                    url: item.url,
                    kind: item.kind,
                    origin_session: None,
                    followup: None,
                })?;
                response.discovered += 1;
            }
        }

        let stale_after = req.stale_after_secs.unwrap_or(DEFAULT_STALE_AFTER_SECS);
        let tracked = self.list_tracked_prs()?;
        let now = Self::now_secs();

        for mut record in tracked {
            // Skip closed PRs and already-merged PRs whose follow-up already fired (or had none).
            let done_merged = record.state == "merged"
                && record
                    .followup
                    .as_ref()
                    .is_none_or(|f| f.triggered_at_secs.is_some());
            if record.state == "closed" || done_merged {
                continue;
            }
            let Ok(obs) = forge.inspect_pr(&record.repo, record.pr).await else {
                continue;
            };
            response.checked += 1;
            let origin_live = record
                .origin_session
                .as_deref()
                .is_some_and(|s| self.resolve_live_session(s).is_some());
            let effects = evaluate_tracked_pr(&mut record, &obs, origin_live, now, stale_after);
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
                        if let Ok(crate::inbox::Queued::Queued) =
                            self.queue_session_message_with_meta(&session_id, &key, &text, meta)
                        {
                            response.notifications_queued += 1;
                        }
                    }
                    ShepherdEffect::EmitRevival { packet } => {
                        response.revivals.push(packet);
                    }
                    ShepherdEffect::TriggerFollowup { .. } => {
                        response.followups_triggered += 1;
                    }
                }
            }
            if let Ok(db) = self.vapor_store() {
                let _ = db.tracked_pr_save(&record);
            }
        }
        Ok(response)
    }

    /// Spawns the background PR shepherd loop (default 15-minute cadence).
    /// Set `VAPOR_PR_SHEPHERD_INTERVAL_SECS=0` to disable automatic background sweeps.
    pub fn spawn_pr_shepherd_supervisor(&self) -> tokio::task::JoinHandle<()> {
        let interval_secs = std::env::var("VAPOR_PR_SHEPHERD_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_SHEPHERD_INTERVAL_SECS);
        let state = self.clone();
        tokio::spawn(async move {
            if interval_secs == 0 {
                return;
            }
            let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs.max(60)));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip immediate tick at startup so daemon boot stays instant.
            ticker.tick().await;
            let forge = GhShepherdForge;
            loop {
                ticker.tick().await;
                let has_tracked = state
                    .list_tracked_prs()
                    .map(|list| !list.is_empty())
                    .unwrap_or(false);
                if has_tracked {
                    let _ = state
                        .sweep_tracked_prs_with(&forge, SweepTrackedPrsRequest::default())
                        .await;
                }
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
    let forge = GhShepherdForge;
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
        let obs = parse_pr_observation(json).unwrap();
        assert_eq!(obs.state, PrState::Open);
        assert_eq!(obs.latest_external_author.as_deref(), Some("ystreet"));
        assert!(
            obs.latest_external_excerpt
                .as_deref()
                .unwrap()
                .contains("Co-Authored-By")
        );
    }

    #[tokio::test]
    async fn sweep_delivers_btw_to_live_session_and_triggers_followup_on_merge() {
        let state = DaemonState::new(Default::default(), None, None);
        state
            .upsert_account(AccountRecord {
                facets: Default::default(),
                id: AccountId("claude:work".into()),
                label: "work".into(),
                provider: ProviderKind::Claude,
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
        let rec_id = state
            .adopt_session(AdoptSessionRequest {
                native_session_id: None,
                pid: std::process::id(),
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("wrap-turn".into()),
                account_id: AccountId("claude:work".into()),
                provider: ProviderKind::Claude,
                cwd: "/work/vapor".into(),
                rex_session: None,
                rex_block: None,
            })
            .await
            .unwrap()
            .id;

        state
            .track_pr(RegisterTrackedPrRequest {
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
}
