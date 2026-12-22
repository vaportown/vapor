// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::rex_link::tests::{FakeRex, groups, until, willing};
use serde_json::Value;
use vapor_proto::home::Rex;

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
    let state = fake.daemon();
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
    let state = fake.daemon();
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
    let state = fake.daemon();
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
    let state = fake.daemon();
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
    let state = fake.daemon();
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
