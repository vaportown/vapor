// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! How each `PoolEvent` the daemon broadcasts becomes log events.
//!
//! The data of a built-in event holds ids, counts, states, and times only. Prompt
//! text, titles, headlines, attention messages, working folders, transcript paths,
//! harness labels, and limit reasons stay out: the v1 broadcast carries them
//! to the readers that were built for it, and the log never holds a copy.
//!
//! A session's subject is always `session/<id>` with the id of its session record,
//! the id `/v1/tasks` lists. The wrapper reports its own id for the same session;
//! the daemon resolves it to the record and the event keeps it in
//! `data.wrapper_session`. A report for a wrapper session with no record yet has
//! the subject `wrapper-session/<id>`, never `session/`.

use crate::Draft;
use crate::envelope::{Refs, Subject, Timestamp};
use serde_json::{Value, json};
use vapor_proto::{
    AccountReadiness, AccountRecord, ApprovalState, HarnessQuotaMark, PoolEvent, QuotaMarkKind,
    QuotaWindow, SessionActivity, TaskRecord, UsageSnapshot,
};

fn subject(kind: &str, id: &str) -> Option<Subject> {
    Subject::new(kind, id).ok()
}

fn draft(
    event_type: &'static str,
    subject: Option<Subject>,
    refs: Refs,
    time: Option<Timestamp>,
    data: Value,
) -> Option<Draft> {
    Some(Draft {
        event_type,
        subject: subject?,
        refs,
        time,
        data,
    })
}

fn snake<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn window(window: Option<&QuotaWindow>) -> Value {
    window.map_or(Value::Null, |w| {
        json!({
            "used_bp": w.used.0,
            "resets_at": w.resets_at_secs,
            "window_secs": w.window_secs,
        })
    })
}

/// The readiness state of a harness without its free-text reason.
fn readiness(readiness: &AccountReadiness) -> (&'static str, Option<u64>) {
    match readiness {
        AccountReadiness::Ready => ("ready", None),
        AccountReadiness::Limited { resets_at_secs, .. } => ("limited", *resets_at_secs),
        AccountReadiness::Held { .. } => ("held", None),
        AccountReadiness::SignedOut => ("signed_out", None),
    }
}

/// The `harness.updated` data for a harness record. Reconciliation compares this
/// with the last recorded value, so it holds only what defines the harness's state.
/// Session counts are left out: leases change them without an `AccountUpdated`
/// broadcast, and `harness.lease.acquired` and `harness.lease.released` record those.
pub fn harness_state(account: &AccountRecord) -> Value {
    let (state, resets_at) = readiness(&account.readiness);
    json!({
        "provider": account.provider.as_str(),
        "readiness": state,
        "resets_at": resets_at,
        "supports_images": account.supports_images,
    })
}

/// The `session.updated` data for a session record (a v1 `TaskRecord`).
pub fn session_state(task: &TaskRecord) -> Value {
    json!({
        "state": snake(&task.state),
        "origin": snake(&task.origin),
        "provider": task.provider.as_str(),
        "harness": task.account_id.as_ref().map(|a| a.0.as_str()),
        "wrapper_session": task.session_id.as_ref().map(|s| s.0.as_str()),
        "tier": task.tier.as_ref().map(snake),
        "model": task.model.as_deref(),
        "needs_you": task.attention.as_ref().map(|a| snake(&a.kind)),
        "created_at": task.created_at_secs,
        "updated_at": task.updated_at_secs,
    })
}

/// The subject and references of a session record.
pub fn session_target(task: &TaskRecord) -> Option<(Subject, Refs)> {
    let refs = Refs {
        session: Some(task.id.clone()),
        harness: task.account_id.as_ref().map(|a| a.0.clone()),
        project: (!task.project.is_empty()).then(|| task.project.clone()),
        mission: None,
    };
    Some((subject("session", &task.id)?, refs))
}

/// The subject and references of a harness record.
pub fn harness_target(id: &str) -> Option<(Subject, Refs)> {
    let refs = Refs {
        harness: Some(id.to_owned()),
        ..Refs::default()
    };
    Some((subject("harness", id)?, refs))
}

fn usage(usage: &UsageSnapshot) -> Value {
    json!({
        "observed_at": usage.observed_at_secs,
        "five_hour": window(usage.five_hour.as_ref()),
        "weekly": window(usage.weekly.as_ref()),
        "groups": usage.groups.len(),
        "earned_reset_available": usage.earned_reset_available,
    })
}

/// The wrapper session id a broadcast names, if it names one.
pub fn wrapper_session(event: &PoolEvent) -> Option<&str> {
    match event {
        PoolEvent::LeaseAcquired(lease) => Some(&lease.session_id.0),
        PoolEvent::LeaseReleased { session_id, .. }
        | PoolEvent::SessionStarted { session_id, .. }
        | PoolEvent::SessionEnded { session_id, .. }
        | PoolEvent::LimitHit { session_id, .. }
        | PoolEvent::SessionStatus { session_id, .. }
        | PoolEvent::SessionTitle { session_id, .. } => Some(&session_id.0),
        PoolEvent::HandoffCommitted(receipt) => Some(&receipt.session_id.0),
        PoolEvent::ApprovalUpdated(approval) => Some(&approval.session_id.0),
        PoolEvent::NativeSessionCopied(copy) => Some(&copy.session_id.0),
        PoolEvent::SwitchMissed(miss) => Some(&miss.session_id.0),
        PoolEvent::SwitchAttemptRejected(attempt) => Some(&attempt.session_id.0),
        PoolEvent::ScreenRedrawn(redraw) => Some(&redraw.session_id.0),
        _ => None,
    }
}

/// A session event names the session record when the daemon knows it, or the
/// wrapper session itself.
fn reported(wrapper: &str, record: Option<&str>) -> Option<Subject> {
    match record {
        Some(record) => subject("session", record),
        None => subject("wrapper-session", wrapper),
    }
}

/// Adds the wrapper's session id to an event's data.
fn with_wrapper(mut data: Value, wrapper: &str) -> Value {
    if let Some(map) = data.as_object_mut() {
        map.insert("wrapper_session".into(), json!(wrapper));
    }
    data
}

/// Maps one broadcast to the log events it stands for.
///
/// `record` is the id of the session record for the wrapper session the broadcast
/// names (see [`wrapper_session`]), when the daemon has one.
///
/// `Snapshot` maps to nothing: it is a full copy that the v1 socket sends to catch a
/// reader up, and the log's reader catches up by cursor instead. A record that names
/// an id the envelope cannot carry (empty, or holding whitespace) is skipped.
pub fn from_pool_event(event: &PoolEvent, record: Option<&str>) -> Vec<Draft> {
    let session_refs = |harness: Option<&str>| Refs {
        session: record.map(str::to_owned),
        harness: harness.map(str::to_owned),
        ..Refs::default()
    };
    let out = match event {
        PoolEvent::Snapshot(_) => None,
        PoolEvent::LeaseAcquired(lease) => draft(
            "harness.lease.acquired",
            subject("lease", &lease.token.0.to_string()),
            session_refs(Some(&lease.account_id.0)),
            Some(Timestamp::from_secs(lease.acquired_at_secs)),
            with_wrapper(
                json!({
                    "token": lease.token.0,
                    "provider": lease.provider.as_str(),
                    "tier": snake(&lease.tier),
                    "lease_host": lease.host_id.0,
                    "expires_at": lease.expires_at_secs,
                }),
                &lease.session_id.0,
            ),
        ),
        PoolEvent::LeaseReleased { token, session_id } => draft(
            "harness.lease.released",
            subject("lease", &token.0.to_string()),
            session_refs(None),
            None,
            with_wrapper(json!({ "token": token.0 }), &session_id.0),
        ),
        PoolEvent::AccountUpdated(account) => {
            harness_target(&account.id.0).and_then(|(subject, refs)| {
                draft(
                    "harness.updated",
                    Some(subject),
                    refs,
                    None,
                    harness_state(account),
                )
            })
        }
        PoolEvent::UsageObserved {
            account_id,
            provider,
            usage: observed,
        } => harness_target(&account_id.0).and_then(|(subject, refs)| {
            let mut data = usage(observed);
            data["provider"] = json!(provider.as_str());
            draft(
                "harness.usage.observed",
                Some(subject),
                refs,
                Some(Timestamp::from_secs(observed.observed_at_secs)),
                data,
            )
        }),
        PoolEvent::SessionStarted {
            session_id,
            account_id,
            provider,
            started_at_secs,
            cwd: _,
        } => draft(
            "session.started",
            reported(&session_id.0, record),
            session_refs(Some(&account_id.0)),
            Some(Timestamp::from_secs(*started_at_secs)),
            with_wrapper(
                json!({ "provider": provider.as_str(), "harness": account_id.0 }),
                &session_id.0,
            ),
        ),
        PoolEvent::SessionEnded {
            session_id,
            account_id,
            provider,
            exit_code,
            duration_secs,
            cwd: _,
            transcript_path: _,
        } => draft(
            "session.ended",
            reported(&session_id.0, record),
            session_refs(Some(&account_id.0)),
            None,
            with_wrapper(
                json!({
                    "provider": provider.as_str(),
                    "harness": account_id.0,
                    "exit_code": exit_code,
                    "duration_secs": duration_secs,
                }),
                &session_id.0,
            ),
        ),
        PoolEvent::LimitHit {
            session_id,
            account_id,
            provider,
            ..
        } => harness_target(&account_id.0).and_then(|(subject, mut refs)| {
            refs.session = record.map(str::to_owned);
            draft(
                "harness.limit.reached",
                Some(subject),
                refs,
                None,
                with_wrapper(json!({ "provider": provider.as_str() }), &session_id.0),
            )
        }),
        PoolEvent::HandoffCommitted(receipt) => draft(
            "session.switch.committed",
            reported(&receipt.session_id.0, record),
            session_refs(Some(&receipt.to_account.0)),
            Some(Timestamp::from_secs(receipt.committed_at_secs)),
            with_wrapper(
                json!({
                    "swap_epoch": receipt.swap_epoch.0,
                    "from_harness": receipt.from_account.0,
                    "to_harness": receipt.to_account.0,
                    "to_provider": receipt.to_provider.as_str(),
                }),
                &receipt.session_id.0,
            ),
        ),
        PoolEvent::SwitchMissed(miss) => draft(
            if miss.why.failed() {
                "session.switch.failed"
            } else {
                "session.switch.cancelled"
            },
            reported(&miss.session_id.0, record),
            session_refs(Some(&miss.account_id.0)),
            Some(Timestamp::from_secs(miss.at_secs)),
            with_wrapper(
                json!({
                    "provider": miss.provider.as_str(),
                    "harness": miss.account_id.0,
                    "to_harness": miss.to_account.as_ref().map(|id| &id.0),
                    "why": snake(&miss.why),
                }),
                &miss.session_id.0,
            ),
        ),
        PoolEvent::SwitchAttemptRejected(attempt) => draft(
            "session.switch.attempt.rejected",
            reported(&attempt.session_id.0, record),
            session_refs(Some(&attempt.account_id.0)),
            Some(Timestamp::from_secs(attempt.at_secs)),
            with_wrapper(
                json!({
                    "swap_epoch": attempt.swap_epoch.0,
                    "attempt": attempt.attempt,
                    "from_harness": attempt.from_account.0,
                    "from_provider": attempt.from_provider.as_str(),
                    "harness": attempt.account_id.0,
                    "provider": attempt.provider.as_str(),
                    "stage": snake(&attempt.stage),
                    "reason": snake(&attempt.reason),
                    "question": attempt.question.as_ref().map(snake),
                    "elapsed_ms": attempt.elapsed_ms,
                    "same_conversation": attempt.same_conversation,
                    "opening_history": attempt.opening_history,
                    "screen": attempt.screen.as_ref().map(snake),
                    "blocker": attempt.blocker.as_ref().map(snake),
                    "has_text": attempt.has_text,
                    "frame_complete": attempt.frame_complete,
                    "drawn_since_resize": attempt.drawn_since_resize,
                    "exit_code": attempt.exit_code,
                }),
                &attempt.session_id.0,
            ),
        ),
        PoolEvent::ScreenRedrawn(redraw) => draft(
            "session.screen.redrawn",
            reported(&redraw.session_id.0, record),
            session_refs(Some(&redraw.account_id.0)),
            Some(Timestamp::from_secs(redraw.at_secs)),
            with_wrapper(
                json!({
                    "provider": redraw.provider.as_str(),
                    "harness": redraw.account_id.0,
                    "why": snake(&redraw.why),
                    "control": redraw.control,
                    "helped": redraw.helped,
                }),
                &redraw.session_id.0,
            ),
        ),
        PoolEvent::ResetEligible {
            account_id,
            provider,
            claim_url,
        } => harness_target(&account_id.0).and_then(|(subject, refs)| {
            draft(
                "harness.reset_eligible",
                Some(subject),
                refs,
                None,
                json!({ "provider": provider.as_str(), "claimable": claim_url.is_some() }),
            )
        }),
        PoolEvent::TaskUpdated(task) => session_target(task).and_then(|(subject, refs)| {
            draft(
                "session.updated",
                Some(subject),
                refs,
                Some(Timestamp::from_secs(task.updated_at_secs)),
                session_state(task),
            )
        }),
        PoolEvent::TaskRemoved { task_id } => draft(
            "session.removed",
            subject("session", task_id),
            Refs {
                session: Some(task_id.clone()),
                ..Refs::default()
            },
            None,
            json!({}),
        ),
        PoolEvent::SessionStatus {
            session_id,
            activity,
            attention,
            detail: _,
        } => draft(
            "session.activity.changed",
            reported(&session_id.0, record),
            session_refs(None),
            None,
            with_wrapper(
                json!({
                    "activity": snake::<SessionActivity>(activity),
                    "needs_you": attention.as_ref().map(|a| snake(&a.kind)),
                }),
                &session_id.0,
            ),
        ),
        // The title itself is the client's summary of the conversation, which is model
        // output; the event says only that the session was named.
        PoolEvent::SessionTitle {
            session_id,
            title: _,
        } => draft(
            "session.titled",
            reported(&session_id.0, record),
            session_refs(None),
            None,
            with_wrapper(json!({}), &session_id.0),
        ),
        // What was asked for, the client's reason and the judge's rationale are text from
        // the client and a model; the event keeps ids, the kind, the state and who decided.
        PoolEvent::ApprovalUpdated(approval) => draft(
            if approval.state == ApprovalState::Reviewing {
                "approval.requested"
            } else {
                "approval.decided"
            },
            subject("approval", &approval.approval_id),
            session_refs(Some(&approval.account_id.0)),
            Some(Timestamp::from_secs(
                approval
                    .decided_at_secs
                    .unwrap_or(approval.requested_at_secs),
            )),
            with_wrapper(
                json!({
                    "approval_id": approval.approval_id,
                    "kind": snake(&approval.kind),
                    "state": snake(&approval.state),
                    "provider": approval.provider.as_str(),
                    "judge": approval.judge.as_ref().map(|j| json!({
                        "provider": j.provider.as_str(),
                        "model": j.model,
                        "harness": j.account_id.0,
                    })),
                    "requested_at": approval.requested_at_secs,
                    "decided_at": approval.decided_at_secs,
                }),
                &approval.session_id.0,
            ),
        ),
        // Native session ids, the harness, and what became of the copy; never the login
        // the client named.
        PoolEvent::NativeSessionCopied(copy) => draft(
            "session.native.copied",
            reported(&copy.session_id.0, record),
            session_refs(Some(&copy.account_id.0)),
            Some(Timestamp::from_secs(copy.copied_at_secs)),
            with_wrapper(
                json!({
                    "provider": copy.provider.as_str(),
                    "harness": copy.account_id.0,
                    "from_id": copy.from_id,
                    "to_id": copy.to_id,
                    "outcome": snake(&copy.outcome),
                }),
                &copy.session_id.0,
            ),
        ),
    };
    out.into_iter().collect()
}

/// The `harness.limit.reset` event for a usage window that reset, timed when the
/// daemon saw it. A limit reached or a mark with no window maps to nothing: the
/// wrapper's report records `harness.limit.reached`.
///
/// The data holds the provider, the window and its model group, use before and
/// after in basis points, the scheduled and observed times, and how early.
pub fn limit_reset(mark: &HarnessQuotaMark) -> Option<Draft> {
    if mark.kind != QuotaMarkKind::Reset {
        return None;
    }
    let window = mark.window?;
    let (subject, refs) = harness_target(&mark.account_id.0)?;
    draft(
        "harness.limit.reset",
        Some(subject),
        refs,
        Some(Timestamp::from_secs(mark.observed_at_secs)),
        json!({
            "provider": mark.provider.as_str(),
            "window": window.as_str(),
            "group": mark.group,
            "used_before_bp": mark.used_before.map(|b| b.0),
            "used_after_bp": mark.used_after.map(|b| b.0),
            "scheduled_reset_at": mark.scheduled_reset_at_secs,
            "observed_at": mark.observed_at_secs,
            "previous_observed_at": mark.previous_observed_at_secs,
            "early": mark.early_by_secs.is_some(),
            "early_by_secs": mark.early_by_secs,
            "cause": mark.cause.map(|c| c.as_str()),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::lookup;
    use std::collections::BTreeMap;

    const V1: &str = include_str!("../../vapor-proto/fixtures/v1.json");

    fn fixture_events() -> BTreeMap<String, PoolEvent> {
        let fixtures: Value = serde_json::from_str(V1).unwrap();
        serde_json::from_value(fixtures["pool_events"].clone()).unwrap()
    }

    // Every v1 broadcast in the pinned fixture maps to registered types with
    // well-formed subjects, and only `snapshot` maps to nothing. Resolving the
    // wrapper's session changes the subject only for events about that session.
    #[test]
    fn every_fixture_pool_event_maps_to_registered_events() {
        let events = fixture_events();
        assert_eq!(events.len(), 15, "the v1 fixture lists 15 variants");
        let expected = [
            ("approval_updated", "approval.decided", "approval/sess-01/1"),
            (
                "account_updated",
                "harness.updated",
                "harness/claude:personal",
            ),
            (
                "handoff_committed",
                "session.switch.committed",
                "session/task-01",
            ),
            ("lease_acquired", "harness.lease.acquired", "lease/7"),
            ("lease_released", "harness.lease.released", "lease/7"),
            ("limit_hit", "harness.limit.reached", "harness/codex:team"),
            (
                "reset_eligible",
                "harness.reset_eligible",
                "harness/claude:work",
            ),
            ("session_ended", "session.ended", "session/task-01"),
            ("session_started", "session.started", "session/task-01"),
            (
                "session_status",
                "session.activity.changed",
                "session/task-01",
            ),
            ("session_title", "session.titled", "session/task-01"),
            ("task_removed", "session.removed", "session/task-01"),
            ("task_updated", "session.updated", "session/task-01"),
            (
                "usage_observed",
                "harness.usage.observed",
                "harness/claude:work",
            ),
        ];
        for (name, event_type, subject) in expected {
            let event = &events[name];
            let record = wrapper_session(event).map(|_| "task-01");
            let drafts = from_pool_event(event, record);
            assert_eq!(drafts.len(), 1, "{name}");
            let draft = &drafts[0];
            assert_eq!(draft.event_type, event_type, "{name}");
            assert_eq!(draft.subject.to_string(), subject, "{name}");
            let (_, spec) = lookup(draft.event_type).expect("registered");
            assert!(spec.emitted, "{event_type} is emitted and must say so");
            assert!(draft.data.is_object(), "{name}");
            if let Some(wrapper) = wrapper_session(event) {
                assert_eq!(draft.refs.session.as_deref(), Some("task-01"), "{name}");
                assert_eq!(draft.data["wrapper_session"], wrapper, "{name}");

                let early = &from_pool_event(event, None)[0];
                assert_eq!(early.refs.session, None, "{name}");
                assert_eq!(early.data["wrapper_session"], wrapper, "{name}");
                let expected = if subject.starts_with("session/") {
                    format!("wrapper-session/{wrapper}")
                } else {
                    subject.to_owned()
                };
                assert_eq!(early.subject.to_string(), expected, "{name}");
            }
        }
        assert!(from_pool_event(&events["snapshot"], None).is_empty());
    }

    // A session activity report that arrives before the record names the wrapper
    // session. Once resolved, it shares the session record's subject.
    #[test]
    fn a_wrapper_report_without_a_record_is_not_a_session_subject() {
        let events = fixture_events();
        let report = from_pool_event(&events["session_status"], None);
        assert_eq!(report[0].subject.to_string(), "wrapper-session/sess-01");
        assert_eq!(report[0].refs.session, None);
        let record = from_pool_event(&events["task_updated"], None);
        let resolved = from_pool_event(&events["session_status"], Some("task-01"));
        assert_eq!(record[0].subject, resolved[0].subject);
        assert_eq!(record[0].refs.session, resolved[0].refs.session);
    }

    // No built-in event holds the fixture's prompt, or any other free text the v1
    // records carry: titles, headlines, attention messages, folders, transcript
    // paths, labels, limit reasons, or claim links.
    #[test]
    fn no_built_in_event_holds_prompt_text_or_other_session_content() {
        let fixtures: Value = serde_json::from_str(V1).unwrap();
        let task: TaskRecord = serde_json::from_value(fixtures["task_record"].clone()).unwrap();
        let mut forbidden = vec![
            task.prompt.clone(),
            task.title.clone(),
            task.headline.clone(),
            task.cwd.clone(),
        ];
        let mut events: Vec<PoolEvent> = fixture_events().into_values().collect();
        events.push(PoolEvent::SwitchMissed(vapor_proto::SwitchMissed {
            session_id: vapor_proto::SessionId("sess-01".into()),
            account_id: vapor_proto::AccountId("claude:work".into()),
            provider: vapor_proto::ProviderKind::Claude,
            to_account: Some(vapor_proto::AccountId("codex:work".into())),
            why: vapor_proto::SwitchMissedWhy::Client,
            at_secs: 1,
        }));
        events.push(PoolEvent::SwitchAttemptRejected(
            vapor_proto::SwitchAttemptRejected {
                session_id: vapor_proto::SessionId("sess-01".into()),
                swap_epoch: vapor_proto::SwapEpoch(0),
                attempt: 1,
                from_account: vapor_proto::AccountId("codex:work".into()),
                from_provider: vapor_proto::ProviderKind::Codex,
                account_id: vapor_proto::AccountId("codex:backup".into()),
                provider: vapor_proto::ProviderKind::Codex,
                stage: vapor_proto::SwitchAttemptStage::Admission,
                reason: vapor_proto::SwitchAttemptReason::DidNotStart,
                question: None,
                elapsed_ms: 8_000,
                at_secs: 1,
                same_conversation: Some(true),
                opening_history: Some(true),
                screen: Some(vapor_proto::SwitchScreenState::Unknown),
                blocker: Some(vapor_proto::SwitchAttemptBlocker::NotReady),
                has_text: Some(true),
                frame_complete: Some(true),
                drawn_since_resize: Some(true),
                exit_code: None,
            },
        ));
        events.push(PoolEvent::ScreenRedrawn(vapor_proto::ScreenRedrawn {
            session_id: vapor_proto::SessionId("sess-01".into()),
            account_id: vapor_proto::AccountId("claude:work".into()),
            provider: vapor_proto::ProviderKind::Claude,
            why: vapor_proto::ScreenDoubt::Dialog,
            control: Some("CSI ?6h".into()),
            helped: true,
            at_secs: 1,
        }));
        // A record whose every text field is a marker that must not reach the log.
        let mut marked = task.clone();
        marked.prompt = "PROMPT-MARKER refactor the payment flow".into();
        marked.title = "TITLE-MARKER".into();
        marked.headline = "HEADLINE-MARKER".into();
        marked.cwd = "/CWD-MARKER/src".into();
        marked.attention = Some(vapor_proto::TaskAttention {
            kind: vapor_proto::AttentionKind::Question,
            message: "ATTENTION-MARKER which branch?".into(),
            since_secs: 1,
        });
        events.push(PoolEvent::TaskUpdated(marked));
        events.push(PoolEvent::SessionTitle {
            session_id: vapor_proto::SessionId("sess-01".into()),
            title: "WINDOW-TITLE-MARKER".into(),
        });
        events.push(PoolEvent::SessionStatus {
            session_id: vapor_proto::SessionId("sess-01".into()),
            activity: SessionActivity::NeedsYou,
            attention: None,
            detail: Some("DETAIL-MARKER approve rm -rf?".into()),
        });
        forbidden.extend(
            [
                "PROMPT-MARKER",
                "TITLE-MARKER",
                "HEADLINE-MARKER",
                "CWD-MARKER",
                "ATTENTION-MARKER",
                "WINDOW-TITLE-MARKER",
                "DETAIL-MARKER",
            ]
            .map(String::from),
        );
        for event in &events {
            match event {
                PoolEvent::SessionEnded {
                    cwd,
                    transcript_path,
                    ..
                } => {
                    forbidden.push(cwd.clone());
                    forbidden.extend(transcript_path.clone());
                }
                PoolEvent::SessionStarted { cwd, .. } => forbidden.push(cwd.clone()),
                PoolEvent::LimitHit { reason, .. } => forbidden.push(reason.clone()),
                PoolEvent::ResetEligible { claim_url, .. } => forbidden.extend(claim_url.clone()),
                PoolEvent::AccountUpdated(account) => {
                    forbidden.push(account.label.clone());
                    forbidden.extend(account.config_dir.clone());
                }
                PoolEvent::SessionTitle { title, .. } => forbidden.push(title.clone()),
                PoolEvent::SessionStatus {
                    attention, detail, ..
                } => {
                    forbidden.extend(attention.as_ref().map(|a| a.message.clone()));
                    forbidden.extend(detail.clone());
                }
                _ => {}
            }
        }
        forbidden.retain(|text| !text.is_empty());
        assert!(forbidden.contains(&task.prompt));
        let drafts = events
            .iter()
            .flat_map(|event| from_pool_event(event, Some("task-01")));
        for draft in drafts {
            if draft.event_type == "session.screen.redrawn" {
                assert_eq!(draft.data["control"], "CSI ?6h");
            }
            let written = serde_json::to_string(&draft.data).unwrap()
                + &serde_json::to_string(&draft.refs).unwrap()
                + &draft.subject.to_string();
            for text in &forbidden {
                assert!(
                    !written.contains(text.as_str()),
                    "{} carries {text:?}: {written}",
                    draft.event_type
                );
            }
        }
    }

    #[test]
    fn switch_attempt_rejected_maps_to_session_subject_and_candidate_harness_ref() {
        let attempt = vapor_proto::SwitchAttemptRejected {
            session_id: vapor_proto::SessionId("sess-01".into()),
            swap_epoch: vapor_proto::SwapEpoch(1),
            attempt: 2,
            from_account: vapor_proto::AccountId("codex:work".into()),
            from_provider: vapor_proto::ProviderKind::Codex,
            account_id: vapor_proto::AccountId("codex:backup".into()),
            provider: vapor_proto::ProviderKind::Codex,
            stage: vapor_proto::SwitchAttemptStage::Admission,
            reason: vapor_proto::SwitchAttemptReason::Asks,
            question: Some(vapor_proto::SwitchStartQuestion::Folder),
            elapsed_ms: 3_210,
            at_secs: 1_800_000_010,
            same_conversation: Some(true),
            opening_history: Some(true),
            screen: Some(vapor_proto::SwitchScreenState::WorkspaceTrustDialog),
            blocker: Some(vapor_proto::SwitchAttemptBlocker::FolderQuestion),
            has_text: Some(true),
            frame_complete: Some(true),
            drawn_since_resize: Some(false),
            exit_code: None,
        };
        let event = PoolEvent::SwitchAttemptRejected(attempt);
        assert_eq!(wrapper_session(&event), Some("sess-01"));
        let resolved = from_pool_event(&event, Some("task-01"));
        assert_eq!(resolved.len(), 1);
        let draft = &resolved[0];
        assert_eq!(draft.event_type, "session.switch.attempt.rejected");
        assert_eq!(draft.subject.to_string(), "session/task-01");
        assert_eq!(draft.refs.session.as_deref(), Some("task-01"));
        assert_eq!(draft.refs.harness.as_deref(), Some("codex:backup"));
        assert_eq!(draft.time, Some(Timestamp::from_secs(1_800_000_010)));
        assert_eq!(
            draft.data,
            json!({
                "wrapper_session": "sess-01",
                "swap_epoch": 1,
                "attempt": 2,
                "from_harness": "codex:work",
                "from_provider": "codex",
                "harness": "codex:backup",
                "provider": "codex",
                "stage": "admission",
                "reason": "asks",
                "question": "folder",
                "elapsed_ms": 3210,
                "same_conversation": true,
                "opening_history": true,
                "screen": "workspace_trust_dialog",
                "blocker": "folder_question",
                "has_text": true,
                "frame_complete": true,
                "drawn_since_resize": false,
                "exit_code": null,
            })
        );
        let (family, spec) = lookup("session.switch.attempt.rejected").expect("registered");
        assert_eq!(family.name, "session switch");
        assert!(spec.emitted);

        let early = from_pool_event(&event, None);
        assert_eq!(early[0].subject.to_string(), "wrapper-session/sess-01");
        assert_eq!(early[0].refs.session, None);
        assert_eq!(early[0].refs.harness.as_deref(), Some("codex:backup"));
    }

    #[test]
    fn a_window_reset_maps_to_a_live_limit_reset_event() {
        use vapor_proto::{AccountId, BasisPoints, ProviderKind, QuotaResetCause, QuotaWindowName};
        let mut mark = HarnessQuotaMark {
            account_id: AccountId("codex:team".into()),
            provider: ProviderKind::Codex,
            kind: QuotaMarkKind::Reset,
            window: Some(QuotaWindowName::Weekly),
            group: None,
            observed_at_secs: 1_800_000_000,
            previous_observed_at_secs: Some(1_799_999_940),
            scheduled_reset_at_secs: Some(1_800_259_200),
            used_before: Some(BasisPoints::FULL),
            used_after: Some(BasisPoints::ZERO),
            early_by_secs: Some(259_200),
            cause: Some(QuotaResetCause::Observed),
        };
        let draft = limit_reset(&mark).expect("a reset maps");
        assert_eq!(draft.event_type, "harness.limit.reset");
        assert_eq!(draft.subject.to_string(), "harness/codex:team");
        assert_eq!(draft.refs.harness.as_deref(), Some("codex:team"));
        assert_eq!(draft.time, Some(Timestamp::from_secs(1_800_000_000)));
        assert_eq!(
            draft.data,
            json!({
                "provider": "codex",
                "window": "weekly",
                "group": null,
                "used_before_bp": 10_000,
                "used_after_bp": 0,
                "scheduled_reset_at": 1_800_259_200u64,
                "observed_at": 1_800_000_000u64,
                "previous_observed_at": 1_799_999_940u64,
                "early": true,
                "early_by_secs": 259_200,
                "cause": "observed",
            })
        );
        let (family, spec) = lookup("harness.limit.reset").expect("registered");
        assert_eq!(family.name, "harness");
        assert!(spec.emitted, "the daemon emits harness.limit.reset");

        mark.kind = QuotaMarkKind::LimitReached;
        assert!(limit_reset(&mark).is_none());
        mark.kind = QuotaMarkKind::Reset;
        mark.window = None;
        assert!(limit_reset(&mark).is_none());
    }
}
