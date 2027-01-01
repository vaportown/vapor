// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::home::sessions::tests::{shown, task};
use crate::home::usage::{screen, tests::login};
use serde_json::json;
use vapor_proto::home::Role;
use vapor_proto::missions;
use vapor_proto::{ProviderKind, TaskState};

// [usage.login] The leader of a mission worker is already a session. Its
// helpers may appear in both their own file and their parent's file.
#[test]
fn working_agents_count_each_live_role_once_and_follow_the_login() {
    let state = DaemonState::new(Default::default(), None, None);
    let now = 1_000_000;
    let mut row = login("codex:a", 5_000, 3_600);
    row.active_sessions = 6;
    let mut sessions = Vec::new();
    for (name, status) in [
        ("solo", TaskState::Working),
        ("worker", TaskState::Working),
        ("idle", TaskState::Idle),
        ("waiting", TaskState::Waiting),
        ("ended", TaskState::Exited),
        ("question", TaskState::Working),
    ] {
        let mut task = task(name);
        task.state = status;
        task.account_id = Some(row.id.clone());
        task.provider = ProviderKind::Codex;
        task.facets.insert(
            NATIVE_SESSION_FACET.into(),
            json!({
                "provider":"codex","id":name,"account_id":"codex:a"
            }),
        );
        if name == "worker" {
            task.facets
                .insert(missions::FACET.into(), missions::facet("one", Role::Worker));
        }
        let mut session = shown(name);
        session.login = Some(row.id.0.clone());
        session.state = if name == "question" {
            SessionState::NeedsYou
        } else {
            sessions::state_of(&task)
        };
        sessions.push(session);
        state.hold_tasks().upsert(task);
    }
    let seen = |root, id, age: Secs, running| {
        (
            &row.id,
            root,
            Agent {
                id,
                at_ms: (now - age) * 1_000,
                running,
            },
            true,
        )
    };
    let files = [
        seen("solo", 1, 5, true),
        seen("solo", 1, 1, true),
        seen("worker", 2, 2, true),
        seen("worker", 3, 1, false),
        seen("worker", 3, 1, true),
        seen("solo", 4, 1_000, true),
        seen("question", 7, 1, true),
        seen("ended", 5, 1, true),
        seen("old", 6, 1, true),
    ];
    observe(&state, now, std::slice::from_ref(&row), files);
    let count = |at| {
        let usage = screen(&state, at, Some(vec![row.clone()]), &sessions).0;
        assert_eq!(usage.logins[0].sessions, 6);
        usage.logins[0].agents
    };
    // A helper can keep going while its lead waits for an answer.
    assert_eq!(count(now), Some(5));
    let desk = manager_agent(&state, &row.id);
    assert_eq!(count(now), Some(6));
    drop(desk);
    assert_eq!(count(now), Some(5));
    let mut worker = state.get_task("worker").unwrap();
    worker.facets.get_mut(NATIVE_SESSION_FACET).unwrap()["id"] = json!("new");
    state.hold_tasks().upsert(worker);
    assert_eq!(count(now), Some(4), "the old worker's helper stayed behind");
    assert_eq!(count(now + 180), Some(2), "the scan stopped");
}

// [usage.login] The new login inherits a copy of the transcript but no
// running helpers from the previous wrapper. Registration can arrive first.
#[test]
fn copied_helper_starts_wait_for_activity_on_the_new_login() {
    assert_helpers_after_registration("codex:second", 1);
}

// [usage.login] The same login and conversation can reopen in another
// wrapper before the daemon notices that the original process has exited.
#[test]
fn a_replacement_pid_leaves_the_old_wrappers_helpers_behind() {
    assert_helpers_after_registration("codex:first", 2);
}

fn assert_helpers_after_registration(account: &str, pid: u32) {
    use vapor_proto::{AdoptSessionRequest, SessionId};
    let state = DaemonState::new(Default::default(), None, None);
    let now = 1_000_000;
    let host = Some(state.host_id().clone());
    let mut request = AdoptSessionRequest {
        session_id: SessionId("wrapper".into()),
        account_id: AccountId("codex:first".into()),
        native_session_id: Some("conversation".into()),
        provider: ProviderKind::Codex,
        pid: 1,
        host_id: host.clone(),
        cwd: "/test".into(),
        rex_session: None,
        rex_block: None,
    };
    let login = AccountId(account.into());
    let mut tasks = state.hold_tasks();
    tasks.adopt(&request, host.clone(), None, now - 300);
    request.account_id = login.clone();
    request.pid = pid;
    tasks.adopt(&request, host.clone(), None, now - 60);
    // A retry by that wrapper must keep the helper it actually started.
    let task = tasks.adopt(&request, host, None, now);
    drop(tasks);
    let mut counts = Counts::new();
    let mut helpers = Helpers::from([(
        login.clone(),
        BTreeMap::from([("conversation".into(), vec![now - 120, now - 30])]),
    )]);
    add_helpers(&mut counts, &mut helpers, &task, now);
    assert_eq!(counts.get(&login.0), Some(&1));
}

// [usage.forecast] A failed helper scan is a gap, not a measured zero.
// It must not break the series for another login.
#[test]
fn a_missing_helper_breaks_only_its_logins_sample() {
    let state = DaemonState::new(Default::default(), None, None);
    let a = login("codex:a", 5_000, 3_600);
    let b = login("codex:b", 5_000, 3_600);
    let mut lead = task("solo");
    lead.account_id = Some(a.id.clone());
    lead.facets
        .insert(NATIVE_SESSION_FACET.into(), json!({"id":"root"}));
    state.hold_tasks().upsert(lead);
    let logins = [a, b];
    let start = 1_000_000;
    for minute in 0..MINUTES as u64 {
        let now = start + minute * 60;
        let helper = Agent {
            id: 1,
            at_ms: now * 1000,
            running: true,
        };
        observe(
            &state,
            now,
            &logins,
            [(&logins[0].id, "root", helper, minute != 90)],
        );
    }
    let activity = lock(&state.usage_notes().agents);
    assert!(!activity.minutes.contains_key(&logins[0].id));
    assert!(activity.minutes.contains_key(&logins[1].id));
}

// [usage.forecast] A missing minute, a clock that moves backwards or a new
// login must never be read as time when no agents worked.
#[test]
fn working_agents_need_a_complete_sample_even_without_an_open_screen() {
    let state = DaemonState::new(Default::default(), None, None);
    let now = 1_000_000;
    let row = login("codex:a", 5_000, 3_600);
    let new = login("codex:b", 5_000, 3_600);
    let mut lead = task("solo");
    lead.account_id = Some(row.id.clone());
    state.hold_tasks().upsert(lead);
    let minutes = |at| lock(&state.usage_notes().agents).history(at);
    let scan = |minute: Secs| {
        let at = now + minute * 60;
        for when in [at, at + 10] {
            observe(&state, when, std::slice::from_ref(&row), []);
        }
    };
    for minute in 0..120 {
        scan(minute);
    }
    let desk = manager_agent(&state, &row.id);
    for minute in 120..179 {
        scan(minute);
    }
    assert!(minutes(now + 179 * 60).is_empty());
    let at = now + 179 * 60;
    observe(&state, at, &[row.clone(), new], []);
    drop(desk);
    assert_eq!(
        minutes(at),
        BTreeMap::from([(
            row.id.clone(),
            AgentMinutes {
                last_hour: 120,
                previous_two: 120
            }
        )])
    );
    assert!(minutes(at + 180).is_empty());
    scan(181);
    assert!(minutes(at + 120).is_empty());
    scan(1);
    assert!(minutes(now + 60).is_empty());
}
