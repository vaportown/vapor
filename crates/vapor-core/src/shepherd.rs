// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Pure PR shepherd reducer: evaluates live GitHub pull request state against
//! tracked internal and external pull requests, produces idempotent courteous
//! notifications or ground-truth session revival packets, and fires post-merge
//! follow-up obligations once upstream pull requests merge.

use vapor_proto::{
    MessageDeliveryMode, PrFollowupObligation, RevivalPacket, TrackedPrAction, TrackedPrKind,
    TrackedPrRecord,
};

use crate::landing::PrState;

/// Default age (48 hours) after which an unchanged open PR is flagged stale.
pub const DEFAULT_STALE_AFTER_SECS: u64 = 48 * 60 * 60;

/// Fresh ground-truth state observed from the forge for one pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrLiveObservation {
    pub state: PrState,
    pub is_draft: bool,
    pub head_sha: String,
    pub conflicting: bool,
    pub failed_check: Option<String>,
    /// Timestamp of the newest external review or comment not authored by the PR author.
    pub latest_external_activity_at: Option<u64>,
    pub latest_external_author: Option<String>,
    pub latest_external_excerpt: Option<String>,
    /// Last updated timestamp reported by GitHub, in Unix seconds.
    pub updated_at_secs: u64,
}

/// Side effect returned by [`evaluate_tracked_pr`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShepherdEffect {
    /// Queue a courteous message for the live originating session.
    NotifyLiveSession {
        session_id: String,
        key: String,
        mode: MessageDeliveryMode,
        text: String,
    },
    /// The originating session is no longer live; revive it or start a fresh
    /// session with a ground-truth re-evaluation packet.
    EmitRevival { packet: RevivalPacket },
    /// The tracked pull request merged and its attached follow-up obligation
    /// should now run (fired at most once).
    TriggerFollowup {
        repo: String,
        pr: u64,
        obligation: PrFollowupObligation,
        text: String,
    },
}

fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn clean_excerpt(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return String::new();
    };
    let mut out = String::new();
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            if out.len() + 1 >= 140 {
                break;
            }
            out.push(' ');
        }
        for ch in word.chars() {
            if ch.is_control() || out.len() >= 140 {
                break;
            }
            out.push(ch);
        }
        if out.len() >= 140 {
            break;
        }
    }
    out
}

/// Builds a ground-truth re-evaluation prompt so a revived or newly spawned
/// session verifies whether the pull request is still relevant against current
/// `main` before editing code.
#[must_use]
pub fn build_revival_packet(
    record: &TrackedPrRecord,
    action: TrackedPrAction,
    summary: String,
) -> RevivalPacket {
    let kind_label = match record.kind {
        TrackedPrKind::External => "external upstream",
        TrackedPrKind::Internal => "repository",
    };
    let followup_clause = match &record.followup {
        Some(f) if action == TrackedPrAction::MergedFollowup => format!(
            " Follow-up obligation in {}: {}{}",
            f.target_repo,
            f.goal,
            f.context_ref
                .as_deref()
                .map(|r| format!(" (ref: {r})"))
                .unwrap_or_default()
        ),
        _ => String::new(),
    };
    let evaluation_prompt = if action == TrackedPrAction::MergedFollowup {
        format!(
            "Pull request {}#{} ({}) merged. {} Verify current main in the target repository before applying the follow-up.{}",
            record.repo, record.pr, record.url, summary, followup_clause
        )
    } else {
        format!(
            "Shepherd check for {} pull request {}#{} ({}) at commit {}: {} First fetch origin/main and inspect the latest diff and comments to evaluate whether this pull request is still relevant, useful, or already superseded. If superseded, close it with a note; otherwise resolve the issue and verify before pushing.",
            kind_label,
            record.repo,
            record.pr,
            record.url,
            short_sha(&record.head_sha),
            summary
        )
    };
    RevivalPacket {
        repo: record.repo.clone(),
        pr: record.pr,
        url: record.url.clone(),
        head_sha: record.head_sha.clone(),
        action,
        summary,
        evaluation_prompt,
        origin_session: record.origin_session.clone(),
    }
}

/// Evaluates one tracked pull request against its latest forge observation.
///
/// Updates `record` in place and returns idempotent [`ShepherdEffect`]s.
pub fn evaluate_tracked_pr(
    record: &mut TrackedPrRecord,
    obs: &PrLiveObservation,
    origin_live: bool,
    now_secs: u64,
    stale_after_secs: u64,
) -> Vec<ShepherdEffect> {
    let mut effects = Vec::new();
    if !obs.head_sha.is_empty() {
        record.head_sha = obs.head_sha.clone();
    }
    record.is_draft = obs.is_draft;
    record.conflicting = obs.conflicting;
    record.checks_failed = obs.failed_check.is_some();
    record.updated_at_secs = now_secs;

    match obs.state {
        PrState::Merged => {
            record.state = "merged".to_owned();
            if let Some(followup) = record.followup.as_mut()
                && followup.triggered_at_secs.is_none()
            {
                followup.triggered_at_secs = Some(now_secs);
                let obligation = followup.clone();
                record.last_action = TrackedPrAction::MergedFollowup;
                let key = format!("shepherd/{}/merged-followup", record.id);
                record.last_notified_key = Some(key.clone());
                let summary = format!(
                    "Pull request {}#{} merged; trigger follow-up in {}: {}.",
                    record.repo, record.pr, obligation.target_repo, obligation.goal
                );
                effects.push(ShepherdEffect::TriggerFollowup {
                    repo: record.repo.clone(),
                    pr: record.pr,
                    obligation,
                    text: summary.clone(),
                });
                if origin_live && let Some(session_id) = record.origin_session.clone() {
                    effects.push(ShepherdEffect::NotifyLiveSession {
                        session_id,
                        key,
                        mode: MessageDeliveryMode::MainTurn,
                        text: summary,
                    });
                } else {
                    effects.push(ShepherdEffect::EmitRevival {
                        packet: build_revival_packet(
                            record,
                            TrackedPrAction::MergedFollowup,
                            summary,
                        ),
                    });
                }
            } else {
                record.last_action = TrackedPrAction::None;
            }
            return effects;
        }
        PrState::Closed => {
            record.state = "closed".to_owned();
            record.last_action = TrackedPrAction::None;
            return effects;
        }
        PrState::Open => {
            record.state = "open".to_owned();
        }
    }

    // Priority order for open pull requests:
    // 1. Merge conflict
    // 2. Failing check
    // 3. New external review/comment
    // 4. Stale unchanged PR
    let candidate = if obs.conflicting {
        let key = format!("shepherd/{}/conflict/{}", record.id, record.head_sha);
        let summary = format!(
            "Pull request {}#{} at commit {} has merge conflicts with its base branch.",
            record.repo,
            record.pr,
            short_sha(&record.head_sha)
        );
        Some((
            TrackedPrAction::Conflict,
            key,
            MessageDeliveryMode::MainTurn,
            summary,
        ))
    } else if let Some(check) = obs.failed_check.as_deref() {
        let key = format!(
            "shepherd/{}/checks/{}/{}",
            record.id, record.head_sha, check
        );
        let summary = format!(
            "Check {check} failed on pull request {}#{} at commit {}.",
            record.repo,
            record.pr,
            short_sha(&record.head_sha)
        );
        Some((
            TrackedPrAction::ChecksFailed,
            key,
            MessageDeliveryMode::MainTurn,
            summary,
        ))
    } else if let Some(activity_ts) = obs.latest_external_activity_at {
        let key = format!("shepherd/{}/review/{activity_ts}", record.id);
        let author = obs
            .latest_external_author
            .as_deref()
            .filter(|a| !a.is_empty())
            .unwrap_or("reviewer");
        let excerpt = clean_excerpt(obs.latest_external_excerpt.as_deref());
        let summary = if excerpt.is_empty() {
            format!(
                "New review activity from {author} on pull request {}#{}.",
                record.repo, record.pr
            )
        } else {
            format!(
                "New review activity from {author} on pull request {}#{}: \"{excerpt}\"",
                record.repo, record.pr
            )
        };
        // Use `/btw` side-chat when alerting a live session about review feedback
        // so an actively working agent is informed without losing its current plan.
        Some((
            TrackedPrAction::ReviewRequested,
            key,
            MessageDeliveryMode::BtwSideChat,
            summary,
        ))
    } else if stale_after_secs > 0
        && now_secs.saturating_sub(obs.updated_at_secs) >= stale_after_secs
    {
        let day_bucket = now_secs / 86_400;
        let key = format!("shepherd/{}/stale/{day_bucket}", record.id);
        let age_hours = now_secs.saturating_sub(obs.updated_at_secs) / 3600;
        let summary = format!(
            "Pull request {}#{} has had no updates for {age_hours} hours and needs triage against current main.",
            record.repo, record.pr
        );
        Some((
            TrackedPrAction::Stale,
            key,
            MessageDeliveryMode::BtwSideChat,
            summary,
        ))
    } else {
        None
    };

    let Some((action, key, mode, summary)) = candidate else {
        record.last_action = TrackedPrAction::None;
        return effects;
    };

    record.last_action = action;
    if record.last_notified_key.as_deref() == Some(key.as_str()) {
        return effects;
    }
    record.last_notified_key = Some(key.clone());

    if origin_live && let Some(session_id) = record.origin_session.clone() {
        effects.push(ShepherdEffect::NotifyLiveSession {
            session_id,
            key,
            mode,
            text: summary,
        });
    } else {
        effects.push(ShepherdEffect::EmitRevival {
            packet: build_revival_packet(record, action, summary),
        });
    }
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn sample_record(
        kind: TrackedPrKind,
        followup: Option<PrFollowupObligation>,
    ) -> TrackedPrRecord {
        TrackedPrRecord {
            id: "pr-1".into(),
            repo: "ystreet/turn-proto".into(),
            pr: 121,
            url: "https://github.com/ystreet/turn-proto/pull/121".into(),
            kind,
            origin_session: Some("sess-1".into()),
            head_sha: "2077b496cefe0d43028d7c07e899a8784a43793d".into(),
            is_draft: false,
            conflicting: false,
            checks_failed: false,
            state: "open".into(),
            last_action: TrackedPrAction::None,
            last_notified_key: None,
            followup,
            created_at_secs: 1_000,
            updated_at_secs: 1_000,
        }
    }

    #[test]
    fn maintainer_comment_uses_btw_for_live_session_and_is_idempotent() {
        let mut rec = sample_record(TrackedPrKind::External, None);
        let obs = PrLiveObservation {
            state: PrState::Open,
            is_draft: false,
            head_sha: rec.head_sha.clone(),
            conflicting: false,
            failed_check: None,
            latest_external_activity_at: Some(2_000),
            latest_external_author: Some("ystreet".into()),
            latest_external_excerpt: Some("Please remove the Co-Authored-By. LGTM.".into()),
            updated_at_secs: 2_000,
        };
        let first = evaluate_tracked_pr(&mut rec, &obs, true, 2_100, DEFAULT_STALE_AFTER_SECS);
        assert_eq!(first.len(), 1);
        match &first[0] {
            ShepherdEffect::NotifyLiveSession {
                session_id,
                mode,
                text,
                ..
            } => {
                assert_eq!(session_id, "sess-1");
                assert_eq!(*mode, MessageDeliveryMode::BtwSideChat);
                assert!(text.contains("ystreet"));
                assert!(text.contains("Co-Authored-By"));
            }
            other => panic!("expected live notification, got {other:?}"),
        }
        // Re-running the same observation never duplicates the alert.
        let second = evaluate_tracked_pr(&mut rec, &obs, true, 2_200, DEFAULT_STALE_AFTER_SECS);
        assert!(second.is_empty());
    }

    #[test]
    fn exited_session_emits_ground_truth_revival_packet() {
        let mut rec = sample_record(TrackedPrKind::Internal, None);
        let obs = PrLiveObservation {
            state: PrState::Open,
            is_draft: false,
            head_sha: rec.head_sha.clone(),
            conflicting: true,
            failed_check: None,
            latest_external_activity_at: None,
            latest_external_author: None,
            latest_external_excerpt: None,
            updated_at_secs: 2_000,
        };
        let effects = evaluate_tracked_pr(&mut rec, &obs, false, 2_100, DEFAULT_STALE_AFTER_SECS);
        assert_eq!(effects.len(), 1);
        match &effects[0] {
            ShepherdEffect::EmitRevival { packet } => {
                assert_eq!(packet.action, TrackedPrAction::Conflict);
                assert!(
                    packet
                        .evaluation_prompt
                        .contains("evaluate whether this pull request is still relevant")
                );
                assert!(packet.evaluation_prompt.contains("If superseded, close it"));
            }
            other => panic!("expected revival packet, got {other:?}"),
        }
    }

    #[test]
    fn merged_external_pr_triggers_followup_obligation_exactly_once() {
        let mut rec = sample_record(
            TrackedPrKind::External,
            Some(PrFollowupObligation {
                target_repo: "vaportown/vapor".into(),
                goal: "Bump turn-proto dependency and drop local BINDING workaround".into(),
                context_ref: Some("crates/vapor-view-peers".into()),
                triggered_at_secs: None,
            }),
        );
        let merged = PrLiveObservation {
            state: PrState::Merged,
            is_draft: false,
            head_sha: rec.head_sha.clone(),
            conflicting: false,
            failed_check: None,
            latest_external_activity_at: None,
            latest_external_author: None,
            latest_external_excerpt: None,
            updated_at_secs: 3_000,
        };
        let first = evaluate_tracked_pr(&mut rec, &merged, false, 3_100, DEFAULT_STALE_AFTER_SECS);
        assert_eq!(first.len(), 2);
        assert!(matches!(first[0], ShepherdEffect::TriggerFollowup { .. }));
        assert!(matches!(first[1], ShepherdEffect::EmitRevival { .. }));
        assert_eq!(
            rec.followup.as_ref().unwrap().triggered_at_secs,
            Some(3_100)
        );

        // Second sweep after merge never re-triggers the follow-up.
        let second = evaluate_tracked_pr(&mut rec, &merged, false, 4_000, DEFAULT_STALE_AFTER_SECS);
        assert!(second.is_empty());
    }

    proptest! {
        #[test]
        fn repeated_identical_sweeps_never_duplicate_effects(
            conflicting in any::<bool>(),
            failed in any::<bool>(),
            review_ts in proptest::option::of(1_000u64..10_000),
            origin_live in any::<bool>(),
        ) {
            let mut rec = sample_record(TrackedPrKind::Internal, None);
            let obs = PrLiveObservation {
                state: PrState::Open,
                is_draft: false,
                head_sha: rec.head_sha.clone(),
                conflicting,
                failed_check: failed.then(|| "CI/Fast".into()),
                latest_external_activity_at: review_ts,
                latest_external_author: Some("reviewer".into()),
                latest_external_excerpt: Some("Please check edge case".into()),
                updated_at_secs: 1_000,
            };
            let _ = evaluate_tracked_pr(&mut rec, &obs, origin_live, 20_000, DEFAULT_STALE_AFTER_SECS);
            let second = evaluate_tracked_pr(&mut rec, &obs, origin_live, 20_060, DEFAULT_STALE_AFTER_SECS);
            prop_assert!(second.is_empty());
        }
    }
}
