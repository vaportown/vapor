// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{Poll, decode, endpoint_allowed, query};
use crate::DaemonState;
use serde_json::{Value, json};
use vapor_notify::{AnswerPath, Need, Reason};
use vapor_proto::{
    AccountId, AdoptSessionRequest, AttachTaskRequest, HandoffReceipt, PoolEvent, ProviderKind,
    SessionId, SwapEpoch, TaskRecord,
};
use vapor_proto::{AttentionKind, HostId, SessionActivity, TaskAttention, TaskState};
use vapor_store::notifications::{ListQuery, NotificationRow};

async fn adopted(state: &DaemonState, session: &str) -> TaskRecord {
    state
        .adopt_session(adoption(session, Some(state.host_id().clone())))
        .await
        .unwrap()
}

fn adoption(session: &str, host_id: Option<HostId>) -> AdoptSessionRequest {
    AdoptSessionRequest {
        pid: std::process::id(),
        host_id,
        session_id: SessionId(session.into()),
        account_id: AccountId("claude:work".into()),
        provider: ProviderKind::Claude,
        cwd: "/w".into(),
        rex_session: None,
        rex_block: None,
        native_session_id: None,
    }
}

async fn tasks(state: &DaemonState) -> Value {
    let (status, rows) = crate::relay::execute_rpc(
        &crate::http::relay_router(state.clone()),
        "GET",
        "/v1/tasks",
        None,
    )
    .await;
    assert_eq!(status, 200);
    rows
}

// spec[verify notification.browser.private]
#[tokio::test]
async fn neither_a_stored_facet_nor_an_emitted_event_can_claim_a_shared_tab() {
    let state = DaemonState::new(Default::default(), None, None);
    let mut forged = adopted(&state, "wrapper").await;
    forged.facets.insert(
        "vapor.browser".into(),
        json!({
            "kind":"handoff", "count":1, "since_secs":1, "shared":true, "request_id":"a".repeat(64),
        }),
    );
    state.hold_tasks().upsert(forged.clone());
    assert!(tasks(&state).await[0]["facets"]["vapor.browser"].is_null());
    let mut event = PoolEvent::TaskUpdated(forged);
    state.populate_event_facets(&mut event).await;
    let PoolEvent::TaskUpdated(row) = event else {
        panic!()
    };
    assert!(!row.facets.contains_key("vapor.browser"));
}

impl DaemonState {
    /// A synthetic Browser pause for the relay's loopback fixture.
    pub(crate) async fn browser_fixture(&self, waiting: bool) {
        let requests = if waiting {
            adopted(self, "wrapper").await;
            vec![one("a", "handoff", true, json!({"sessionId":"wrapper"}))]
        } else {
            Vec::new()
        };
        observe(self, &mut Poll::default(), &requests, 42);
    }
}

fn rows(state: &DaemonState, all: bool) -> Vec<NotificationRow> {
    state
        .vapor_store()
        .unwrap()
        .notifications(&ListQuery {
            all,
            limit: 50,
            ..ListQuery::default()
        })
        .unwrap()
}

fn one(request: &str, kind: &str, shared: bool, link: Value) -> Value {
    json!({"link":link,"kind":kind, "shared":shared, "requestId":request.repeat(64)})
}

fn reply(data: &[Value]) -> Vec<super::Request> {
    decode(&serde_json::to_vec(&json!({"ok":true,"data":data})).unwrap()).unwrap()
}

fn status(state: &DaemonState, attention: Option<TaskAttention>) {
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("wrapper".into()),
        activity: if attention.is_some() {
            SessionActivity::NeedsYou
        } else {
            SessionActivity::Working
        },
        attention,
        detail: None,
    });
}

fn observe(state: &DaemonState, poll: &mut Poll, data: &[Value], at: u64) {
    let active = state.browser_targets();
    poll.update(state, &active, Some(reply(data)), at);
}

// spec[verify notification.system.single]
// spec[verify notification.needs-you.through-triggers]
// spec[verify notification.browser.private]
#[tokio::test]
async fn one_open_only_request_reaches_live_events_and_snapshots_without_changing_the_session() {
    let state = DaemonState::new(Default::default(), None, None);
    let task = adopted(&state, "wrapper").await;
    let mut poll = Poll::default();
    let mut rx = state.subscribe();
    let request = one("a", "pick", false, json!({"sessionId":"wrapper"}));
    observe(&state, &mut poll, std::slice::from_ref(&request), 10);

    let mut event = rx.try_recv().unwrap();
    state.populate_event_facets(&mut event).await;
    let PoolEvent::TaskUpdated(visible) = event else {
        panic!()
    };
    let list = tasks(&state).await;
    assert_eq!(list[0], json!(&visible));
    assert_eq!(
        list[0]["facets"]["vapor.browser"],
        json!({
            "kind":"pick","primary":true,"count":1,"since_secs":10,"shared":false,"request_id":"a".repeat(64),
        })
    );
    let wanted = visible.attention.as_ref().unwrap();
    assert_eq!(wanted.kind, AttentionKind::Question);
    assert_eq!(wanted.since_secs, 10);
    assert_eq!(visible.state, task.state);
    assert_eq!(visible.updated_at_secs, task.updated_at_secs);
    assert_eq!(state.get_task(&task.id), Some(task.clone()));
    let active = rows(&state, false);
    assert_eq!(active.len(), 1);
    let row = &active[0];
    assert_eq!(row.content.need, Some(Need::Handoff));
    assert_eq!(row.content.origin.signal, "browser");
    assert_eq!(row.content.refs.session.as_deref(), Some(task.id.as_str()));
    assert!(row.content.refs.browser_tab.is_none());
    assert_eq!(
        row.content.request.as_ref().unwrap().answer_path,
        AnswerPath::None
    );
    assert!(!row.to_json().to_string().contains(&"a".repeat(64)));

    observe(&state, &mut poll, std::slice::from_ref(&request), 12);
    assert!(rx.try_recv().is_err());
    assert_eq!(tasks(&state).await, list);
    let db = state.vapor_store().unwrap();
    assert_eq!(db.needs_you_count().unwrap(), 1);
    let count = |name: &str| {
        db.events_after(
            &state.host_id().0,
            0,
            200,
            &vapor_store::EventFilter {
                event_type: Some(name.into()),
                subject: None,
            },
        )
        .unwrap()
        .events
        .len()
    };
    assert_eq!(count("notification.opened"), 1);
    let original = TaskAttention {
        kind: AttentionKind::Permission,
        message: "Run tests?".into(),
        since_secs: 14,
    };
    status(&state, Some(original.clone()));
    let list = tasks(&state).await;
    assert_eq!(list[0]["attention"], json!(&original));
    assert_eq!(list[0]["facets"]["vapor.browser"]["primary"], false);
    assert_eq!(list[0]["facets"]["vapor.browser"]["since_secs"], 10);
    let active = rows(&state, false);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].content.need, Some(Need::Permission));
    status(&state, None);
    let active = rows(&state, false);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].content.need, Some(Need::Handoff));

    observe(&state, &mut poll, &[], 15);
    let list = tasks(&state).await;
    assert!(list[0]["attention"].is_null());
    assert!(list[0]["facets"]["vapor.browser"].is_null());
    assert!(rows(&state, false).is_empty());
    assert_eq!(db.needs_you_count().unwrap(), 0);
    assert_eq!(count("notification.opened"), count("notification.resolved"));
    assert!(rows(&state, true).iter().all(|n| {
        n.life
            .resolution
            .as_ref()
            .is_some_and(|r| r.reason == Reason::Cleared)
    }));
}

// spec[verify notification.browser.private]
#[tokio::test]
async fn ordering_and_poll_failure_never_hide_an_open_terminal_request() {
    let state = DaemonState::new(Default::default(), None, None);
    let task = adopted(&state, "wrapper").await;
    let mut poll = Poll::default();
    let a = one("a", "pick", false, json!({"sessionId":"wrapper"}));
    let b = one(
        "b",
        "handoff",
        true,
        json!({"taskId":task.id,"sessionId":"wrapper"}),
    );
    let c = one("c", "handoff", false, json!({"taskId":task.id}));
    observe(&state, &mut poll, &[a.clone(), c.clone()], 1);
    let first = tasks(&state).await;
    observe(&state, &mut poll, &[c.clone(), a.clone()], 2);
    assert_eq!(tasks(&state).await, first);
    observe(&state, &mut poll, &[c, a, b], 3);
    let list = tasks(&state).await;
    let displayed = &list[0]["facets"]["vapor.browser"];
    assert_eq!(displayed["shared"], true);
    assert_eq!(displayed["kind"], "handoff");
    assert_eq!(displayed["request_id"], "b".repeat(64));
    assert_eq!(displayed["count"], 3);
    assert_eq!(rows(&state, false).len(), 1);

    let ask = TaskAttention {
        kind: AttentionKind::Question,
        message: "Which branch?".into(),
        since_secs: 4,
    };
    status(&state, Some(ask.clone()));
    poll.update(&state, &state.browser_targets(), None, 5);
    let list = tasks(&state).await;
    assert_eq!(list[0]["attention"], json!(&ask));
    assert!(list[0]["facets"]["vapor.browser"].is_null());
    let active = rows(&state, false);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].content.need, Some(Need::Question));
}

// spec[verify notification.browser.private]
#[tokio::test]
async fn both_identifiers_must_agree_and_an_open_request_cannot_move_to_a_new_session() {
    let state = DaemonState::new(Default::default(), None, None);
    let task = adopted(&state, "wrapper").await;
    let mut poll = Poll::default();
    let active = state.browser_targets();
    let by_task = one("b", "handoff", false, json!({"taskId":task.id}));
    let by_session = one("c", "pick", false, json!({"sessionId":"wrapper"}));
    let wrong_task = one(
        "d",
        "pick",
        false,
        json!({"sessionId":"wrapper","taskId":"other"}),
    );
    let wrong_session = one(
        "e",
        "pick",
        false,
        json!({"sessionId":"other","taskId":task.id}),
    );
    observe(&state, &mut poll, &[wrong_session, wrong_task], 1);
    assert!(tasks(&state).await[0]["attention"].is_null());

    let request = [by_task, by_session];
    observe(&state, &mut poll, &request, 2);
    assert_eq!(
        tasks(&state).await[0]["facets"]["vapor.browser"]["count"],
        2
    );
    let rotated = state
        .adopt_session(AdoptSessionRequest {
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: task.session_id.clone().unwrap(),
            account_id: AccountId("codex:work".into()),
            provider: ProviderKind::Codex,
            cwd: "/w".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    assert_eq!(rotated.id, task.id);
    assert_eq!(rotated.provider, ProviderKind::Codex);
    observe(&state, &mut poll, &request, 3);
    assert_eq!(
        tasks(&state).await[0]["facets"]["vapor.browser"]["since_secs"],
        2
    );

    let mut replacement = rotated;
    replacement.session_id = Some(SessionId("different".into()));
    replacement.created_at_secs += 1;
    state.hold_tasks().upsert(replacement.clone());
    assert!(tasks(&state).await[0]["attention"].is_null());
    poll.update(&state, &active, Some(reply(&request)), 4);
    assert!(rows(&state, false).is_empty());
    observe(&state, &mut poll, &request, 5);
    assert!(tasks(&state).await[0]["attention"].is_null());

    let mut foreign = task.clone();
    foreign.host_id = Some(HostId("elsewhere".into()));
    state.hold_tasks().upsert(foreign);
    assert!(state.browser_targets().is_empty());
    observe(&state, &mut poll, &request, 6);
    assert!(tasks(&state).await[0]["attention"].is_null());

    for state_tag in [TaskState::Failed, TaskState::Exited] {
        let mut ended = task.clone();
        ended.state = state_tag;
        state.hold_tasks().upsert(ended);
        assert!(state.browser_targets().is_empty());
        observe(&state, &mut poll, &request, 7);
        assert!(tasks(&state).await[0]["attention"].is_null());
    }
}

// spec[verify notification.browser.private]
#[tokio::test]
async fn a_daemon_stamp_does_not_make_a_remote_or_unidentified_wrapper_local() {
    let state = DaemonState::new(Default::default(), None, None);
    let mut poll = Poll::default();
    let request = [one("a", "handoff", true, json!({"sessionId":"wrapper"}))];
    let mut missing_pid = adoption("wrapper", Some(state.host_id().clone()));
    missing_pid.pid = 0;
    for req in [
        adoption("wrapper", Some(HostId("elsewhere".into()))),
        adoption("wrapper", None),
        missing_pid,
    ] {
        let remote = state.adopt_session(req).await.unwrap();
        assert_eq!(remote.host_id.as_ref(), Some(state.host_id()));
        assert!(remote.pid.is_none());
        observe(&state, &mut poll, &request, 1);
        assert!(state.browser_targets().is_empty());
        assert!(tasks(&state).await[0]["facets"]["vapor.browser"].is_null());
        assert!(rows(&state, false).is_empty());
    }
}

fn handoff(state: &DaemonState) {
    state.emit_event(PoolEvent::HandoffCommitted(HandoffReceipt {
        session_id: SessionId("wrapper".into()),
        swap_epoch: SwapEpoch(1),
        from_account: AccountId("claude:work".into()),
        to_account: AccountId("codex:work".into()),
        to_provider: ProviderKind::Codex,
        committed_at_secs: 2,
        reason: None,
    }));
}

// spec[verify notification.system.single]
#[tokio::test]
async fn a_committed_handoff_keeps_one_notification_and_the_first_observation() {
    let state = DaemonState::new(Default::default(), None, None);
    let task = adopted(&state, "wrapper").await;
    let mut poll = Poll::default();
    let request = [one("a", "handoff", true, json!({"sessionId":"wrapper"}))];
    observe(&state, &mut poll, &request, 1);
    let first = rows(&state, false)[0].id.clone();
    handoff(&state);
    assert_eq!(state.get_task(&task.id).unwrap().pid, None);
    let active = state.browser_targets();
    assert!(active.is_empty());
    assert!(tasks(&state).await[0]["facets"]["vapor.browser"].is_null());
    poll.update(&state, &active, None, 2);
    let mut req = adoption("wrapper", Some(state.host_id().clone()));
    req.provider = ProviderKind::Codex;
    req.account_id = AccountId("codex:work".into());
    let resumed = state.adopt_session(req).await.unwrap();
    assert_eq!(resumed.id, task.id);
    assert_eq!(resumed.pid, task.pid);
    // An idle poll that sampled the gap finishes after registration.
    poll.update(&state, &active, None, 3);
    observe(&state, &mut poll, &request, 4);
    assert_eq!(
        tasks(&state).await[0]["facets"]["vapor.browser"]["since_secs"],
        1
    );
    let open = rows(&state, false);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, first);
    assert_eq!(rows(&state, true).len(), 1);
}

// spec[verify notification.count.same-everywhere+3]
#[tokio::test]
async fn an_interrupted_switch_cannot_leave_a_browser_notification_open() {
    let state = DaemonState::new(Default::default(), None, None);
    let task = adopted(&state, "wrapper").await;
    let mut poll = Poll::default();
    let request = [one("a", "handoff", true, json!({"sessionId":"wrapper"}))];
    observe(&state, &mut poll, &request, 1);
    handoff(&state);
    assert_eq!(rows(&state, false).len(), 1);
    {
        let mut waiting = state.inner.runtime.browser.waiting.write().unwrap();
        waiting
            .iter_mut()
            .find(|p| p.target.id == task.id)
            .unwrap()
            .switching_until = Some(std::time::Instant::now());
    }
    poll.update(&state, &[], None, 2);
    assert!(rows(&state, false).is_empty());
}

// spec[verify notification.count.same-everywhere+3]
#[tokio::test]
async fn dismissing_a_switching_session_ends_the_notification_without_waiting_for_registration() {
    let state = DaemonState::new(Default::default(), None, None);
    let task = adopted(&state, "wrapper").await;
    let mut poll = Poll::default();
    let request = [one("a", "handoff", true, json!({"sessionId":"wrapper"}))];
    observe(&state, &mut poll, &request, 1);
    handoff(&state);
    state.hold_tasks().remove(&task.id);
    poll.update(&state, &[], None, 2);
    assert!(rows(&state, false).is_empty());
}

// spec[verify notification.browser.private]
#[tokio::test]
async fn a_remote_registration_invalidates_the_pending_pause_even_during_a_handoff() {
    for dispatched in [false, true] {
        let state = DaemonState::new(Default::default(), None, None);
        let mut task = adopted(&state, "wrapper").await;
        if dispatched {
            task.origin = vapor_proto::TaskOrigin::Dispatch;
            state.hold_tasks().upsert(task.clone());
        }
        let mut poll = Poll::default();
        let request = [one("a", "handoff", true, json!({"sessionId":"wrapper"}))];
        observe(&state, &mut poll, &request, 1);
        let active = state.browser_targets();
        handoff(&state);
        let remote = adoption("wrapper", Some(HostId("elsewhere".into())));
        let other = if dispatched {
            state
                .attach_task(
                    &task.id,
                    AttachTaskRequest {
                        pid: remote.pid,
                        host_id: remote.host_id,
                        session_id: remote.session_id,
                        account_id: remote.account_id,
                        rex_block: None,
                        native_session_id: None,
                    },
                )
                .await
                .unwrap()
                .unwrap()
        } else {
            state.adopt_session(remote).await.unwrap()
        };
        assert!(other.pid.is_none());
        assert!(state.browser_targets().is_empty());
        assert!(tasks(&state).await[0]["facets"]["vapor.browser"].is_null());
        assert!(rows(&state, false).is_empty());
        poll.update(&state, &active, Some(reply(&request)), 3);
        assert!(rows(&state, false).is_empty());
        let mut replacement = adoption("wrapper", Some(state.host_id().clone()));
        replacement.pid += 1;
        state.adopt_session(replacement).await.unwrap();
        observe(&state, &mut poll, &request, 4);
        assert!(tasks(&state).await[0]["attention"].is_null());
    }
}

// spec[verify notification.count.same-everywhere+3]
#[tokio::test]
async fn a_failed_write_is_retried_when_the_browser_snapshot_does_not_change() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(Default::default(), Some(dir.path().join("pool.json")), None);
    adopted(&state, "wrapper").await;
    let db = state.vapor_store().unwrap();
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(dir.path().join("vapor.db")).unwrap();
    let mut poll = Poll::default();
    let request = [one("a", "handoff", true, json!({"sessionId":"wrapper"}))];
    raw.execute_batch(
        "CREATE TRIGGER refuse_open BEFORE INSERT ON notifications
        BEGIN SELECT RAISE(ABORT, 'synthetic open failure'); END",
    )
    .unwrap();
    observe(&state, &mut poll, &request, 1);
    assert_eq!(db.needs_you_count().unwrap(), 0);
    raw.execute_batch("DROP TRIGGER refuse_open").unwrap();
    observe(&state, &mut poll, &request, 2);
    assert_eq!(db.needs_you_count().unwrap(), 1);
    assert_eq!(rows(&state, true).len(), 1);
}

// spec[verify notification.count.same-everywhere+3]
#[tokio::test]
async fn a_failed_clearance_is_retried_after_the_session_disappears() {
    let dir = tempfile::tempdir().unwrap();
    let state = DaemonState::new(Default::default(), Some(dir.path().join("pool.json")), None);
    let task = adopted(&state, "wrapper").await;
    let db = state.vapor_store().unwrap();
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(dir.path().join("vapor.db")).unwrap();
    let mut poll = Poll::default();
    let request = [one("a", "handoff", true, json!({"sessionId":"wrapper"}))];
    observe(&state, &mut poll, &request, 1);
    assert_eq!(db.needs_you_count().unwrap(), 1);
    raw.execute_batch(
        "CREATE TRIGGER refuse_clear BEFORE UPDATE ON notifications
        BEGIN SELECT RAISE(ABORT, 'synthetic clearance failure'); END",
    )
    .unwrap();
    state.hold_tasks().remove(&task.id);
    poll.update(&state, &[], None, 3);
    assert_eq!(db.needs_you_count().unwrap(), 1);
    raw.execute_batch("DROP TRIGGER refuse_clear").unwrap();
    poll.update(&state, &[], None, 4);
    assert_eq!(db.needs_you_count().unwrap(), 0);
    assert_eq!(rows(&state, true).len(), 1);
}

// spec[verify session.turn.pause-notification+3]
#[tokio::test]
async fn a_dropped_connection_clears_browser_actions_and_a_dismissal_cannot_revive_them() {
    let state = DaemonState::new(Default::default(), None, None);
    let task = adopted(&state, "wrapper").await;
    let mut poll = Poll::default();
    let pending = [one("e", "handoff", true, json!({"sessionId":"wrapper"}))];
    observe(&state, &mut poll, &pending, 1);
    assert_eq!(rows(&state, false).len(), 1);
    let active = state.browser_targets();
    poll.update(&state, &active, None, 2);
    assert!(tasks(&state).await[0]["facets"]["vapor.browser"].is_null());
    assert!(rows(&state, false).is_empty());
    observe(&state, &mut poll, &pending, 3);
    assert_eq!(rows(&state, false).len(), 1);

    let mut rx = state.subscribe();
    state.hold_tasks().remove(&task.id);
    poll.update(&state, &active, Some(reply(&pending)), 4);
    assert!(rx.try_recv().is_err());
    assert!(rows(&state, false).is_empty());
    assert!(tasks(&state).await.as_array().unwrap().is_empty());
}

#[test]
fn refuse_malformed_or_ambiguous_browser_records() {
    let item = one("a", "handoff", true, json!({"sessionId":"wrapper"}));
    let valid = |data: &[Value]| {
        decode(&serde_json::to_vec(&json!({"ok":true,"data":data})).unwrap()).is_some()
    };
    assert!(valid(&[]));
    assert!(valid(std::slice::from_ref(&item)));
    assert!(!valid(&[item.clone(), item.clone()]));
    assert!(!valid(&[one(
        "b",
        "pick",
        true,
        json!({"sessionId":"wrapper"})
    )]));
    for (key, value) in [
        ("link", json!({})),
        ("link", json!({"taskId":""})),
        ("link", json!({"sessionId":"w","taskId":"t\n"})),
        ("link", json!({"taskId":"w","url":"page"})),
        ("link", json!({"sessionId":"w".repeat(257)})),
        ("requestId", json!("q".repeat(64))),
        ("requestId", json!("A".repeat(64))),
        ("kind", json!("other")),
        ("message", json!("unknown")),
    ] {
        let mut malformed = item.clone();
        malformed[key] = value;
        assert!(!valid(&[malformed]));
    }
    for bytes in [
        br#"{"ok":false,"data":[]}"#.as_slice(),
        br#"{"ok":true,"ok":true,"data":[]}"#,
        br#"{"ok":true,"data":[null]}"#,
    ] {
        assert!(decode(bytes).is_none());
    }
}

proptest::proptest! {
    #[test]
    fn every_accepted_link_is_specific_and_every_request_id_is_a_digest(
        task in proptest::option::of(".{0,48}"),
        wrapper in proptest::option::of(".{0,48}"),
        candidate in "[0-9a-fX]{63,65}|[0-9a-f]{64}",
        random in proptest::collection::vec(proptest::prelude::any::<u8>(),0..512),
    ){
        let _=decode(&random);
        let mut link=json!({});
        if let Some(task)=&task { link["taskId"]=json!(task); }
        if let Some(wrapper)=&wrapper { link["sessionId"]=json!(wrapper); }
        let raw=serde_json::to_vec(&json!({"ok":true,"data":[{"kind":"handoff","requestId":candidate,"shared":false,"link":link}]})).unwrap();
        let expected=(task.is_some()||wrapper.is_some()) && [task,wrapper].iter().flatten().all(|s|!s.is_empty()&&s.bytes().all(|b|(0x21..=0x7e).contains(&b))) && candidate.len()==64&&!candidate.contains('X');
        proptest::prop_assert_eq!(decode(&raw).is_some(),expected);
    }
}

#[test]
fn only_the_local_default_can_publish_requests() {
    for allowed in ["http://127.0.0.1:7846", "http://localhost:7846/"] {
        assert!(endpoint_allowed(allowed));
    }
    for refused in [
        "https://remote.test:7846",
        "http://127.0.0.1:7846@other.test",
        "http://localhost:7846/session",
        "http://localhost:7777",
        "http://127.0.0.1:7846?limit=1",
    ] {
        assert!(!endpoint_allowed(refused));
    }
    assert!(
        DaemonState::new(Default::default(), None, None)
            .start_browser_needs()
            .is_none()
    );
}

#[tokio::test]
async fn a_query_reads_only_fixed_metadata_and_refuses_redirects_and_large_responses() {
    use std::net::Ipv4Addr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let body =
        json!({"ok":true,"data":[one("f","handoff",false,json!({"sessionId":"s"}))]}).to_string();
    for (status, payload, valid) in [
        (200, body.clone(), true),
        (307, body.clone(), false),
        (200, body + &" ".repeat(super::MAX_BODY), false),
    ] {
        let respond = async {
            let (mut client, _) = tokio::time::timeout(super::PERIOD, listener.accept())
                .await
                .expect("Browser query connected")
                .unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(br#"{"sessionNeeds":{}}"#) {
                let read = client.read_buf(&mut bytes).await.unwrap();
                assert!(read > 0 && bytes.len() <= 1024);
            }
            let wire = std::str::from_utf8(&bytes).unwrap();
            assert!(wire.starts_with("POST /rpc HTTP/1.1\r\n"));
            assert!(wire.contains(&format!("host: 127.0.0.1:{port}\r\n")));
            assert!(!wire.contains("authorization"));
            assert_eq!(
                wire.split_once("\r\n\r\n").unwrap().1,
                r#"{"sessionNeeds":{}}"#
            );
            let reply = format!(
                "HTTP/1.1 {status} Response\r\nLocation: /other\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            );
            client.write_all(reply.as_bytes()).await.unwrap();
        };
        let (answer, completed) =
            tokio::join!(query(port), tokio::time::timeout(super::PERIOD, respond));
        completed.expect("Browser fixture sent a complete response");
        assert_eq!(answer.is_some(), valid);
    }
}
