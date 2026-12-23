// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A host-side rehearsal for one local recipient. Both presenters inspect the same
//! authenticated escalation. Neither posts, dismisses, or answers a notification.

use super::*;
use crate::session_approval::{live_wrapper_pid, register_test_wrapper};
use serde::{Deserialize, Serialize};
use vapor_events::{DAEMON_SOURCE, Trust};
use vapor_proto::{
    ApprovalState,
    session_approval::{ReportRole, Subject},
};
use vapor_store::EventFilter;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    subject: Subject,
    approval_id: String,
    event_log_id: String,
    escalation_seq: u64,
}

impl Receipt {
    // A receipt names one immutable event. After restart, this check alone
    // cannot say who reported it or whether a person still needs to act.
    fn recorded(&self, state: &DaemonState) -> bool {
        let Some(after) = self.escalation_seq.checked_sub(1) else {
            return false;
        };
        let Ok(db) = state.vapor_store() else {
            return false;
        };
        let Ok(page) = db.events_after(&state.host_id().0, after, 1, &EventFilter::default())
        else {
            return false;
        };
        let [event] = page.events.as_slice() else {
            return false;
        };
        page.gap.is_none()
            && page.log == self.event_log_id
            && event.seq == self.escalation_seq
            && event.host == self.subject.host_id
            && event.source == DAEMON_SOURCE
            && event.trust == Trust::Internal
            && event.event_type.as_str() == "approval.decided"
            && event.subject.kind() == "approval"
            && event.subject.id() == self.approval_id
            && event.refs.session.as_ref() == Some(&self.subject.task_id)
            && event.data["wrapper_session"] == self.subject.session_id
            && event.data["approval_id"] == self.approval_id
            && event.data["state"] == "escalated"
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Presenter {
    Mac,
    Rex,
}

struct Shadow {
    receipt: Receipt,
    // Only the host sees the enrollment ID. No token or message in the receipt.
    enrollment: String,
    first: Option<Presenter>,
}

fn enrolled<'a>(state: &DaemonState, key: &Subject, token: &'a str) -> Option<(&'a str, Writer)> {
    let writer = state.tokens().resolve(token)?;
    let Writer::Wrapper { session } = &writer else {
        return None;
    };
    if session != &key.session_id
        || !key.valid()
        || state.count_tasks(|task| task.session_id.as_ref().is_some_and(|id| id.0 == *session))
            != 1
    {
        return None;
    }
    state.with_approval_task(&key.task_id, |task| live_wrapper_pid(state, task, key))??;
    Some((ReportRole::Wrapper.parts(token)?.0, writer))
}

impl Shadow {
    // Observe one synchronous report in the fixture. A personal token or hook
    // can also write an internal event. Never infer the writer from trust alone.
    fn report(state: &DaemonState, subject: &Subject, token: &str, bytes: &[u8]) -> Option<Self> {
        let (enrollment, writer) = enrolled(state, subject, token)?;
        let report = parse(bytes).ok()?;
        let PoolEvent::ApprovalUpdated(request) = &report.event else {
            return None;
        };
        let seq = request
            .approval_id
            .strip_prefix(&subject.session_id)?
            .strip_prefix('/')?;
        if request.state != ApprovalState::Escalated
            || request.session_id.0 != subject.session_id
            || seq.starts_with('0')
            || seq.parse::<u64>().is_err()
        {
            return None;
        }
        let mut appended = None;
        super::super::accept_once(
            state,
            (&writer, None),
            bytes,
            &mut None,
            Some(&mut appended),
        )
        .ok()?;
        let seq = appended?;
        let db = state.vapor_store().ok()?;
        let filter = EventFilter {
            subject: Some(format!("approval/{}", request.approval_id)),
            ..Default::default()
        };
        let page = db
            .events_after(&subject.host_id, seq.checked_sub(1)?, 1, &filter)
            .ok()?;
        let [event] = page.events.as_slice() else {
            return None;
        };
        let expected = format!(
            "{}{}/{}",
            crate::events_v2::REPORT_ID_PREFIX,
            report.session,
            report.id
        );
        if page.gap.is_some() || event.seq != seq || event.id != expected {
            return None;
        }
        let shadow = Self {
            receipt: Receipt {
                subject: subject.clone(),
                approval_id: request.approval_id.clone(),
                event_log_id: page.log,
                escalation_seq: event.seq,
            },
            enrollment: enrollment.to_owned(),
            first: None,
        };
        shadow.current(state, token).then_some(shadow)
    }

    fn current(&self, state: &DaemonState, token: &str) -> bool {
        let key = &self.receipt.subject;
        let Some((id, _)) = enrolled(state, key, token) else {
            return false;
        };
        if id != self.enrollment || !self.receipt.recorded(state) {
            return false;
        }
        let Some(records) = state.session_approvals(&key.task_id) else {
            return false;
        };
        let mut active = records.iter().filter(|r| !r.state.is_final());
        active.next().is_some_and(|r| {
            r.state == ApprovalState::Escalated
                && r.approval_id == self.receipt.approval_id
                && r.session_id.0 == key.session_id
        }) && active.next().is_none()
    }

    // Replay both orders at a single decision point for this recipient.
    // None means this observation has no authority over the existing presenter.
    fn observe(
        &mut self,
        state: &DaemonState,
        token: &str,
        presented: &Receipt,
        by: Presenter,
    ) -> Option<bool> {
        if presented != &self.receipt || !self.current(state, token) {
            return None;
        }
        let notify = self.first.is_none();
        self.first.get_or_insert(by);
        Some(notify)
    }
}

#[test]
fn receipt_matches_the_mac_example_without_rounding_or_text() {
    let sample = r#"{"subject":{"host_id":"host-one","task_id":"task-one","created_at_secs":1830000000,"session_id":"wrapper-one"},"approval_id":"wrapper-one/9007199254740993","event_log_id":"0123456789abcdeffedcba9876543210","escalation_seq":9007199254740993}"#;
    let receipt: Receipt = serde_json::from_str(sample).unwrap();
    assert_eq!(receipt.escalation_seq, 9_007_199_254_740_993);
    assert_eq!(serde_json::to_string(&receipt).unwrap(), sample);
    for invalid in [
        sample.replace("993}", "993.0}"),
        sample.replace("993}", "993,\"text\":\"test\"}"),
    ] {
        assert!(serde_json::from_str::<Receipt>(&invalid).is_err());
    }
}

// Keep the report data identical, including its request time, across two
// separate permission waits. Only the authenticated receipt can tell them apart.
fn update(name: &str, id: &str, status: &str) -> Vec<u8> {
    body(name, "approval.decided", &approval("s1", id, status))
}

async fn setup(label: &str) -> (crate::TempDir, DaemonState, Subject, String, String) {
    let (dir, state) = file_state(label);
    let session = SessionId("s1".into());
    let task = state
        .adopt_session(AdoptSessionRequest {
            native_session_id: None,
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: session.clone(),
            account_id: AccountId("claude:work".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            rex_session: None,
            rex_block: None,
        })
        .await
        .unwrap();
    let subject = Subject {
        host_id: state.host_id().0.clone(),
        task_id: task.id,
        created_at_secs: task.created_at_secs,
        session_id: session.0.clone(),
    };
    let (wrapper, agent) = state.tokens().issue("s1", "enrolled").unwrap().unwrap();
    (dir, state, subject, wrapper, agent)
}

#[tokio::test]
async fn both_presenters_need_one_current_wrapper_receipt() {
    let (dir, state, subject, wrapper, agent) = setup("wrapper-receipt").await;
    let session = SessionId(subject.session_id.clone());
    let writer = state.tokens().resolve(&wrapper).unwrap();
    let question = update("pause", "s1/1", "escalated");
    assert!(Shadow::report(&state, &subject, &wrapper, &question).is_none());
    register_test_wrapper(&state, &session);
    assert!(Shadow::report(&state, &subject, &agent, &question).is_none());
    let mut stale = subject.clone();
    stale.created_at_secs += 1;
    assert!(Shadow::report(&state, &stale, &wrapper, &question).is_none());

    let mut first = Shadow::report(&state, &subject, &wrapper, &question).unwrap();
    let request = first.receipt.clone();
    let before = state.vapor_store().unwrap().event_head().unwrap();
    for (presenter, would_post) in [
        (Presenter::Mac, true),
        (Presenter::Rex, false),
        (Presenter::Mac, false),
    ] {
        assert_eq!(
            first.observe(&state, &wrapper, &request, presenter),
            Some(would_post)
        );
    }
    assert_eq!(first.first, Some(Presenter::Mac));
    assert_eq!(state.vapor_store().unwrap().event_head().unwrap(), before);
    assert!(Shadow::report(&state, &subject, &wrapper, &question).is_none());
    accepted(&state, &writer, &update("answer", "s1/1", "answered"));
    assert_eq!(
        first.observe(&state, &wrapper, &request, Presenter::Rex),
        None
    );
    assert!(
        Shadow::report(
            &state,
            &subject,
            &wrapper,
            &update("late", "s1/1", "escalated")
        )
        .is_none()
    );

    let mut second = Shadow::report(
        &state,
        &subject,
        &wrapper,
        &update("next", "s1/2", "escalated"),
    )
    .unwrap();
    let next = second.receipt.clone();
    let mut changed_log = next.clone();
    changed_log.event_log_id = "elsewhere".into();
    assert!(!changed_log.recorded(&state));
    assert_eq!(
        second.observe(&state, &wrapper, &changed_log, Presenter::Rex),
        None
    );
    assert_ne!(next.escalation_seq, request.escalation_seq);
    let mut wrong_position = next.clone();
    wrong_position.escalation_seq = request.escalation_seq;
    assert!(!wrong_position.recorded(&state));
    assert_eq!(
        second.observe(&state, &wrapper, &request, Presenter::Mac),
        None
    );
    assert_eq!(
        second.observe(&state, &wrapper, &next, Presenter::Rex),
        Some(true)
    );
    assert_eq!(
        second.observe(&state, &wrapper, &next, Presenter::Mac),
        Some(false)
    );
    accepted(&state, &writer, &update("withdraw", "s1/2", "withdrawn"));
    assert!(!second.current(&state, &wrapper));

    // A personal report has the same log trust and ID prefix. Replaying its
    // report ID under the wrapper cannot turn it into a wrapper receipt.
    let personal = update("personal", "s1/3", "escalated");
    accepted(&state, &Writer::Person, &personal);
    assert!(Shadow::report(&state, &subject, &wrapper, &personal).is_none());
    let overlap = update("overlap", "s1/4", "escalated");
    assert!(Shadow::report(&state, &subject, &wrapper, &overlap).is_none());
    for (n, id) in [("end3", "s1/3"), ("end4", "s1/4")] {
        accepted(&state, &writer, &update(n, id, "withdrawn"));
    }

    let last = Shadow::report(
        &state,
        &subject,
        &wrapper,
        &update("restart", "s1/5", "escalated"),
    )
    .unwrap();
    assert!(last.current(&state, &wrapper));
    // Rotate only the enrollment. Keep the wrapper process and task live.
    for n in 0..crate::tokens::MAX_SESSIONS {
        state.tokens().issue(&format!("test-{n}"), "start").unwrap();
    }
    let (replacement, _) = state.tokens().issue("s1", "replacement").unwrap().unwrap();
    assert!(enrolled(&state, &subject, &replacement).is_some());
    assert!(!last.current(&state, &replacement));
    assert!(!last.current(&state, &wrapper));
    assert!(last.receipt.recorded(&state));
    drop(state);
    let reopened =
        DaemonState::load_or_new(RoutingPolicy::default(), Some(dir.join("pool.json")), None)
            .unwrap();
    assert!(request.recorded(&reopened));
    assert!(last.receipt.recorded(&reopened));
    let (new_grant, _) = reopened.tokens().issue("s1", "fresh").unwrap().unwrap();
    assert!(reopened.tokens().resolve(&wrapper).is_none());
    assert_ne!(
        ReportRole::Wrapper.parts(&new_grant).unwrap().0,
        last.enrollment
    );
    assert!(!last.current(&reopened, &new_grant));
    assert!(!last.current(&reopened, &wrapper));
}

#[tokio::test]
async fn a_late_append_can_recover_the_event_but_not_prove_who_reported_it() {
    let (dir, state, subject, wrapper, _) = setup("wrapper-late").await;
    register_test_wrapper(&state, &SessionId(subject.session_id.clone()));
    let database = vapor_store::sqlite_ffi::open_raw_for_tests(dir.join("vapor.db")).unwrap();
    database
        .execute_batch(
            "CREATE TRIGGER block_one BEFORE INSERT ON events
        WHEN NEW.id='report/s1/personal' BEGIN SELECT RAISE(ABORT, 'fixture append failure'); END",
        )
        .unwrap();
    let report = update("personal", "s1/1", "escalated");
    assert!(matches!(
        accept(&state, &Writer::Person, &report),
        Err(Refusal(StatusCode::SERVICE_UNAVAILABLE, _))
    ));
    database.execute_batch("DROP TRIGGER block_one").unwrap();
    drop(database);
    assert_eq!(state.event_log().lost().0, 1);
    let shadow = Shadow::report(&state, &subject, &wrapper, &report);
    assert_eq!(state.event_log().lost().0, 0);
    assert_eq!(logged(&dir, "report/s1/personal").len(), 1);
    assert!(shadow.is_none());
}

// A familiar approval on an unauthenticated channel carries no delivery
// authority. A later wrapper report for the same approval gets a new sequence.
#[tokio::test]
async fn a_legacy_escalation_and_partial_matches_leave_both_presenters_unchanged() {
    let (_dir, state, subject, wrapper, agent) = setup("wrapper-legacy").await;
    register_test_wrapper(&state, &SessionId(subject.session_id.clone()));
    let db = state.vapor_store().unwrap();
    let before = db.event_head().unwrap();
    for id in ["s1/+1", "s1/0", "s1/01", "s1/18446744073709551616", "s2/1"] {
        assert!(
            Shadow::report(
                &state,
                &subject,
                &wrapper,
                &update("invalid", id, "escalated")
            )
            .is_none(),
            "{id}"
        );
    }
    assert_eq!(db.event_head().unwrap(), before);
    state.emit_event_as(
        approval("s1", "s1/1", "escalated"),
        vapor_events::Origin {
            trust: Trust::Legacy,
            ..vapor_events::Origin::INTERNAL
        },
    );
    let page = db
        .events_after(&subject.host_id, before, 1, &EventFilter::default())
        .unwrap();
    let event = page.events.first().unwrap();
    assert_eq!(event.trust, Trust::Legacy);
    let legacy = Receipt {
        subject: subject.clone(),
        approval_id: "s1/1".into(),
        event_log_id: page.log,
        escalation_seq: event.seq,
    };
    assert!(!legacy.recorded(&state));
    let mut active = Shadow::report(
        &state,
        &subject,
        &wrapper,
        &update("real", "s1/1", "escalated"),
    )
    .unwrap();
    let actual = active.receipt.clone();
    assert_ne!(legacy.escalation_seq, actual.escalation_seq);
    assert!(
        active
            .observe(&state, &agent, &actual, Presenter::Mac)
            .is_none()
    );
    assert!(
        active
            .observe(&state, &wrapper, &legacy, Presenter::Mac)
            .is_none()
    );
    for (field, value) in [
        ("/subject/host_id", json!("another-host")),
        ("/subject/task_id", json!("another-task")),
        (
            "/subject/created_at_secs",
            json!(subject.created_at_secs + 1),
        ),
        ("/subject/session_id", json!("another-wrapper")),
        ("/approval_id", json!("s1/2")),
        ("/event_log_id", json!("another-log")),
        ("/escalation_seq", json!(0)),
    ] {
        let mut payload = serde_json::to_value(&actual).unwrap();
        *payload.pointer_mut(field).unwrap() = value;
        let different: Receipt = serde_json::from_value(payload).unwrap();
        assert_eq!(
            active.observe(&state, &wrapper, &different, Presenter::Rex),
            None,
            "{field}"
        );
    }
    assert_eq!(active.first, None);
    assert_eq!(
        active.observe(&state, &wrapper, &actual, Presenter::Mac),
        Some(true)
    );
    assert_eq!(
        active.observe(&state, &wrapper, &actual, Presenter::Rex),
        Some(false)
    );
}
