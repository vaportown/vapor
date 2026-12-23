// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::rex_link::tests::{FakeRex, groups, until, willing};
use serde_json::Value;
use vapor_proto::home::Rex;

/// A daemon with this Rex, and a login of two clients.
async fn daemon(fake: &FakeRex) -> DaemonState {
    let state = fake.daemon();
    for provider in ["claude", "codex"] {
        let login = json!({
            "id": format!("{provider}:a"), "label": "a", "provider": provider,
            "config_dir": "/logins/a", "readiness": "ready", "active_sessions": 0,
            "active_frontier_sessions": 0, "supports_images": true,
        });
        let login = serde_json::from_value(login).unwrap();
        state.upsert_account(login).await.unwrap();
    }
    state
}

fn session(key: &str, prompt: &str) -> NewSession {
    NewSession {
        key: key.into(),
        prompt: prompt.into(),
        title: None,
        family: Family::Fable,
        effort: Some(Effort::High),
        folder: "/".into(),
        mission: None,
    }
}

fn opens(asked: &[Value]) -> Vec<&Value> {
    asked.iter().filter(|ask| ask["run"] == "open").collect()
}

#[tokio::test]
async fn a_start_opens_one_pane_however_often_its_key_comes() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let new = || session("a/key", "Fix the build. The key is in the vault.");
    let (one, two) = tokio::join!(begin(&state, new()), begin(&state, new()));
    let id = one.unwrap();
    assert_eq!(two.unwrap(), id);
    assert_eq!(begin(&state, new()).await.unwrap(), id);

    let task = state.get_task(&id).unwrap();
    assert_eq!(task.state, TaskState::Launching);
    assert_eq!(task.provider, ProviderKind::Claude);
    assert_eq!(task.prompt, "Fix the build. The key is in the vault.");
    assert_eq!(task.rex_block.as_deref(), Some("b-new"));
    let started = Started::of(&task).unwrap();
    assert_eq!(
        (started.family, started.effort),
        (Family::Fable, Some(Effort::High))
    );
    let stored = state.vapor_store().unwrap().get_task(&id).unwrap();
    assert_eq!(stored.unwrap().rex_block, task.rex_block);

    let asked = rex.lock().unwrap().clone();
    let [open] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(open["group"], "made-Vapor");
    assert_eq!(open["folder"], "/");
    let command: Vec<_> = open["command"].as_array().unwrap().iter().collect();
    // Every user of this Mac can read the arguments of a process.
    assert!(!open["command"].to_string().contains("build"), "{open}");
    assert_eq!(command[command.len() - 3..], ["claude", "--task", &*id]);
}

#[tokio::test]
async fn a_start_that_rex_refused_can_change_before_the_next_try() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut tries = 0;
    let rex = fake.serve(groups(), move |ask| {
        tries += usize::from(ask["run"] == "open");
        match ask["run"].as_str() {
            Some("open") if tries == 1 => Some(serde_json::json!({"no": "code=bad_request"})),
            _ => willing(ask),
        }
    });
    until(&state, Rex::Connected).await;
    let no = begin(&state, session("key", "Fix the bild"))
        .await
        .unwrap_err();
    assert_eq!(no.0, Refusal::Rex);
    assert_eq!(state.get_task("key").unwrap().state, TaskState::Failed);

    let codex = NewSession {
        family: Family::Terra,
        ..session("key", "Fix the build")
    };
    assert_eq!(begin(&state, codex).await.unwrap(), "key");
    let task = state.get_task("key").unwrap();
    assert_eq!(task.state, TaskState::Launching);
    assert_eq!(task.prompt, "Fix the build");
    assert_eq!(task.provider, ProviderKind::Codex);
    assert_eq!(opens(&rex.lock().unwrap()).len(), 2);
}

#[tokio::test]
async fn a_start_that_cant_work_leaves_nothing_behind() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let nowhere = NewSession {
        folder: "/no/such/folder".into(),
        ..session("one", "Fix the build")
    };
    let relative = NewSession {
        folder: "src".into(),
        ..session("two", "Fix the build")
    };
    for (new, words) in [
        (nowhere, "There is no folder /no/such/folder."),
        (relative, "There is no folder src."),
        (session("three", " \n"), "Type a prompt first."),
    ] {
        let id = new.key.clone();
        let no = begin(&state, new).await.unwrap_err();
        assert_eq!(no, No::new(Refusal::Failed, words));
        assert_eq!(state.get_task(&id), None);
    }
    assert!(rex.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_mission_opens_its_sessions_in_a_group_of_their_own() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let new = NewSession {
        title: Some("Keep the build green".into()),
        mission: Some(("mission-1".into(), Role::Chat)),
        ..session("mission-1-chat", "You are the chat of a mission.")
    };
    // `short_name` reads the mission's ID and the name from the session's ID.
    assert_eq!(begin(&state, new).await.unwrap(), "mission-1-chat");
    let task = state.get_task("mission-1-chat").unwrap();
    assert_eq!(mission_of(&task), Some(("mission-1", Role::Chat)));
    assert_eq!(task.title, "Keep the build green");
    let asked = rex.lock().unwrap().clone();
    assert_eq!(opens(&asked)[0]["group"], "made-Missions");
}

#[tokio::test]
async fn the_screen_hears_the_new_session() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let choice = Choice {
        target: vapor_proto::home::Target::Model(Family::Fable),
        effort: None,
        folder: Some("/".into()),
    };
    let reply = start(
        &state,
        "key".into(),
        "Look around".into(),
        Family::Fable,
        choice,
    )
    .await;
    let started = HomeReply::Started { id: "key".into() };
    assert_eq!(reply.unwrap(), started);
}

#[tokio::test]
async fn a_start_without_a_login_leaves_its_key_free() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let no = begin(&state, session("key", "Fix the build")).await;
    assert_eq!(no.unwrap_err().0, Refusal::SignedOut);
    assert_eq!(state.get_task("key"), None);
    assert!(rex.lock().unwrap().is_empty());
}

/// A session with a conversation, in the pane `b-2` of the group `Work`.
fn working(state: &DaemonState) -> TaskRecord {
    let task: TaskRecord = serde_json::from_value(json!({
        "id": "one", "prompt": "Fix the build", "title": "Fix the build", "provider": "codex",
        "cwd": "/", "project": "/", "rex_session": "s-1", "rex_block": "b-2", "pid": 1234,
        "session_id": "vapor-1", "account_id": "codex:b", "state": "working", "headline": "",
        "created_at_secs": 1, "updated_at_secs": 1, "host_id": state.host_id(),
        "origin": "dispatch",
        "facets": {NATIVE_SESSION_FACET: {
            "provider": "codex", "id": "conversation", "account_id": "codex:a",
        }},
    }))
    .unwrap();
    state.hold_tasks().upsert(task.clone());
    task
}

#[tokio::test]
async fn opening_a_session_jumps_to_its_pane() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    working(&state);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let reply = open(&state, "one".into(), Some("b-1".into())).await;
    assert_eq!(reply.unwrap(), HomeReply::Done);
    let asked = rex.lock().unwrap().clone();
    assert_eq!(
        (&asked[0]["run"], &asked[0]["block"]),
        (&json!("focus"), &json!("b-2"))
    );
    assert_eq!(asked.len(), 1);
    let no = open(&state, "two".into(), None).await.unwrap_err();
    assert_eq!(no, unknown());
}

#[tokio::test]
async fn a_session_outside_rex_says_so() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let task = working(&state);
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let home = state.effective_home_dir();
    assert!(mission_receipts::claim(&home, "one", 1234));
    // Nothing waits for real when the clock stands still.
    tokio::time::pause();
    for block in [None, Some("b-9".to_owned())] {
        let mut task = task.clone();
        task.rex_block = block;
        state.hold_tasks().upsert(task);
        let no = open(&state, "one".into(), None).await.unwrap_err();
        assert_eq!(no, outside());
        // Its client goes on, so Vapor must not call it closed.
        assert_eq!(close(&state, "one").await, Err(outside()));
        assert_eq!(ended(&state.get_task("one").unwrap()), None);
    }
}

#[tokio::test]
async fn a_closed_session_comes_back_with_its_conversation() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    task.state = TaskState::Failed;
    task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
    state.hold_tasks().upsert(task);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let go = || Some("Go on.".to_owned());
    for _ in 0..2 {
        let id = reopen(&state, "one", "key-2", go()).await.unwrap();
        assert_eq!(id, "one");
    }
    let task = state.get_task("one").unwrap();
    assert_eq!(ended(&task), None);
    assert_eq!(task.state, TaskState::Launching);
    assert_eq!((task.pid, task.session_id), (None, None));
    assert_eq!(task.rex_block.as_deref(), Some("b-new"));
    // The login that has the conversation, and not the one that ran last.
    let resume = json!({"id": "conversation", "account_id": "codex:a", "prompt": "Go on."});
    assert_eq!(task.facets[RESUME_FACET], resume);

    let asked = rex.lock().unwrap().clone();
    let [pane] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(pane["key"], "key-2");
    // Its client had ended, so the new one takes the place of the old pane.
    assert_eq!(pane["instead"], json!({"group": "s-1", "block": "b-2"}));
    assert!(
        pane["command"]
            .to_string()
            .contains("\"codex\",\"--task\",\"one\"")
    );

    // After the same request ran and ended, it opens nothing again.
    let mut task = state.get_task("one").unwrap();
    task.state = TaskState::Exited;
    state.hold_tasks().upsert(task);
    reopen(&state, "one", "key-2", go()).await.unwrap();
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

#[tokio::test]
async fn a_session_whose_program_still_runs_isnt_opened_twice() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = working(&state);
    task.facets.insert(ENDED.into(), json!(Ended::Closed));
    state.hold_tasks().upsert(task);
    let rex = fake.serve(json!([groups()[1]]), willing);
    until(&state, Rex::Connected).await;
    // Rex keeps the program of a closed pane for a minute.
    assert!(mission_receipts::claim(
        &state.effective_home_dir(),
        "one",
        1234
    ));
    let no = reopen(&state, "one", "key-2", None).await.unwrap_err();
    assert!(no.1.starts_with("This session is still closing."), "{no:?}");
    assert_eq!(ended(&state.get_task("one").unwrap()), Some(Ended::Closed));
    assert!(rex.lock().unwrap().is_empty());
}

#[tokio::test]
async fn closing_a_session_is_final() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    working(&state);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    close(&state, "one").await.unwrap();
    assert_eq!(ended(&state.get_task("one").unwrap()), Some(Ended::Closed));
    let asked = rex.lock().unwrap().clone();
    let first = &asked[0];
    assert_eq!(
        (&first["run"], &first["block"]),
        (&json!("close"), &json!("b-2"))
    );
    // The person's own groups stay, also when they are empty.
    assert_eq!(first["tidy"], false);
    let home = state.effective_home_dir();
    assert!(
        !mission_receipts::claim(&home, "one", 1),
        "a late pane started a client"
    );
}

#[tokio::test]
async fn an_uncertain_start_is_settled_before_the_next_one() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), |ask| {
        (ask["run"] == "group").then(|| willing(ask).unwrap())
    });
    until(&state, Rex::Connected).await;
    assert_eq!(settle(&state, "key").await, Settled::Never);
    begin(&state, session("key", "Fix the build"))
        .await
        .unwrap();
    assert_eq!(state.get_task("key").unwrap().rex_block, None);
    let home = state.effective_home_dir();
    assert_eq!(settle(&state, "key").await, Settled::Never);
    assert!(
        !mission_receipts::claim(&home, "key", 1),
        "it started after a no"
    );
    assert!(ended(&state.get_task("key").unwrap()).is_some());

    // Rex may have opened a pane for the lost request, and its wrapper has given up. The same
    // key in Rex would bring that pane back.
    until(&state, Rex::Connecting).await;
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    begin(&state, session("key", "Fix the build"))
        .await
        .unwrap();
    let asked = rex.lock().unwrap().clone();
    assert_ne!(opens(&asked)[0]["key"], "key");
    let task = state.get_task("key").unwrap();
    assert_eq!(task.rex_block.as_deref(), Some("b-new"));
    assert!(mission_receipts::claim(&home, "key", 1));
}

#[test]
fn the_list_knows_why_a_session_ended() {
    let state = DaemonState::new(Default::default(), None, None);
    let mut task = working(&state);
    assert_eq!(ended(&task), None);
    task.state = TaskState::Exited;
    assert_eq!(ended(&task), Some(Ended::Exited));
    task.headline = crate::tasks::CLOSED_IN_REX.into();
    assert_eq!(ended(&task), Some(Ended::Closed));
    task.state = TaskState::Failed;
    task.facets.insert(LOST_FACET.into(), json!({}));
    assert_eq!(ended(&task), Some(Ended::Lost));
    task.facets.insert(ENDED.into(), json!("group_closed"));
    assert_eq!(ended(&task), Some(Ended::GroupClosed));
}
