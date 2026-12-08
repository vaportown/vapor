//! How each `PoolEvent` the daemon broadcasts becomes log events.
//!
//! The data of a built-in event holds ids, counts, states, and times only. Prompt
//! text, titles, headlines, attention messages, working folders, transcript paths,
//! harness labels, and limit reasons stay out: the v1 broadcast carries them
//! to the readers that were built for it, and the log never holds a copy.

use crate::Draft;
use crate::envelope::{Refs, Subject, Timestamp};
use serde_json::{Value, json};
use vapor_proto::{
    AccountReadiness, AccountRecord, PoolEvent, QuotaWindow, SessionActivity, TaskRecord,
    UsageSnapshot,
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
pub fn harness_state(account: &AccountRecord) -> Value {
    let (state, resets_at) = readiness(&account.readiness);
    json!({
        "provider": account.provider.as_str(),
        "readiness": state,
        "resets_at": resets_at,
        "active_sessions": account.active_sessions,
        "active_frontier_sessions": account.active_frontier_sessions,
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
        "title_pinned": task.title_pinned,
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

/// Maps one broadcast to the log events it stands for.
///
/// `Snapshot` maps to nothing: it is a full copy that the v1 socket sends to catch a
/// reader up, and the log's reader catches up by cursor instead. A record that names
/// an id the envelope cannot carry (empty, or holding whitespace) is skipped.
// spec[impl event.content.no-prompt-text]
pub fn from_pool_event(event: &PoolEvent) -> Vec<Draft> {
    let session_refs = |session: &str, harness: Option<&str>| Refs {
        session: Some(session.to_owned()),
        harness: harness.map(str::to_owned),
        ..Refs::default()
    };
    let out = match event {
        PoolEvent::Snapshot(_) => None,
        PoolEvent::LeaseAcquired(lease) => draft(
            "harness.lease.acquired",
            subject("lease", &lease.token.0.to_string()),
            session_refs(&lease.session_id.0, Some(&lease.account_id.0)),
            Some(Timestamp::from_secs(lease.acquired_at_secs)),
            json!({
                "token": lease.token.0,
                "provider": lease.provider.as_str(),
                "tier": snake(&lease.tier),
                "lease_host": lease.host_id.0,
                "expires_at": lease.expires_at_secs,
            }),
        ),
        PoolEvent::LeaseReleased { token, session_id } => draft(
            "harness.lease.released",
            subject("lease", &token.0.to_string()),
            session_refs(&session_id.0, None),
            None,
            json!({ "token": token.0 }),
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
            subject("session", &session_id.0),
            session_refs(&session_id.0, Some(&account_id.0)),
            Some(Timestamp::from_secs(*started_at_secs)),
            json!({ "provider": provider.as_str(), "harness": account_id.0 }),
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
            subject("session", &session_id.0),
            session_refs(&session_id.0, Some(&account_id.0)),
            None,
            json!({
                "provider": provider.as_str(),
                "harness": account_id.0,
                "exit_code": exit_code,
                "duration_secs": duration_secs,
            }),
        ),
        PoolEvent::LimitHit {
            session_id,
            account_id,
            provider,
            reason: _,
        } => harness_target(&account_id.0).and_then(|(subject, mut refs)| {
            refs.session = Some(session_id.0.clone());
            draft(
                "harness.limit.reached",
                Some(subject),
                refs,
                None,
                json!({ "provider": provider.as_str(), "session": session_id.0 }),
            )
        }),
        PoolEvent::HandoffCommitted(receipt) => draft(
            "session.switch_committed",
            subject("session", &receipt.session_id.0),
            session_refs(&receipt.session_id.0, Some(&receipt.to_account.0)),
            Some(Timestamp::from_secs(receipt.committed_at_secs)),
            json!({
                "swap_epoch": receipt.swap_epoch.0,
                "from_harness": receipt.from_account.0,
                "to_harness": receipt.to_account.0,
                "to_provider": receipt.to_provider.as_str(),
            }),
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
            subject("session", &session_id.0),
            session_refs(&session_id.0, None),
            None,
            json!({
                "activity": snake::<SessionActivity>(activity),
                "needs_you": attention.as_ref().map(|a| snake(&a.kind)),
            }),
        ),
        // The title itself is the client's summary of the conversation, which is model
        // output; the event says only that the session was named.
        PoolEvent::SessionTitle {
            session_id,
            title: _,
        } => draft(
            "session.titled",
            subject("session", &session_id.0),
            session_refs(&session_id.0, None),
            None,
            json!({}),
        ),
    };
    out.into_iter().collect()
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
    // well-formed subjects, and only `snapshot` maps to nothing.
    // spec[verify event.log.single]
    // spec[verify event.envelope.subject]
    #[test]
    fn every_fixture_pool_event_maps_to_registered_events() {
        let events = fixture_events();
        assert_eq!(events.len(), 14, "the v1 fixture lists 14 variants");
        let expected = [
            (
                "account_updated",
                "harness.updated",
                "harness/claude:personal",
            ),
            (
                "handoff_committed",
                "session.switch_committed",
                "session/sess-01",
            ),
            ("lease_acquired", "harness.lease.acquired", "lease/7"),
            ("lease_released", "harness.lease.released", "lease/7"),
            ("limit_hit", "harness.limit.reached", "harness/codex:team"),
            (
                "reset_eligible",
                "harness.reset_eligible",
                "harness/claude:work",
            ),
            ("session_ended", "session.ended", "session/sess-01"),
            ("session_started", "session.started", "session/sess-01"),
            (
                "session_status",
                "session.activity.changed",
                "session/sess-01",
            ),
            ("session_title", "session.titled", "session/sess-01"),
            ("task_removed", "session.removed", "session/task-01"),
            ("task_updated", "session.updated", "session/task-01"),
            (
                "usage_observed",
                "harness.usage.observed",
                "harness/claude:work",
            ),
        ];
        for (name, event_type, subject) in expected {
            let drafts = from_pool_event(&events[name]);
            assert_eq!(drafts.len(), 1, "{name}");
            let draft = &drafts[0];
            assert_eq!(draft.event_type, event_type, "{name}");
            assert_eq!(draft.subject.to_string(), subject, "{name}");
            let (_, spec) = lookup(draft.event_type).expect("registered");
            assert!(spec.emitted, "{event_type} is emitted and must say so");
            assert!(draft.data.is_object(), "{name}");
        }
        assert!(from_pool_event(&events["snapshot"]).is_empty());
    }

    // No built-in event holds the fixture's prompt, or any other free text the v1
    // records carry: titles, headlines, attention messages, folders, transcript
    // paths, labels, limit reasons, or claim links.
    // spec[verify event.content.no-prompt-text]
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
        for event in &events {
            for draft in from_pool_event(event) {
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
    }
}
