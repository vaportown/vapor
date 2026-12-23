// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::rex_link::tests::{FakeRex, groups, until, willing};
use std::fs;
use std::path::PathBuf;
use vapor_proto::PoolEvent;
use vapor_proto::home::Rex;
use vapor_providers::claude::conversation_path;

/// A daemon with this Rex, and a login of two clients.
pub(crate) async fn daemon(fake: &FakeRex) -> DaemonState {
    let state = fake.daemon();
    for provider in ["claude", "codex"] {
        let folder = state.effective_home_dir().join("logins").join(provider);
        let login = json!({
            "id": format!("{provider}:a"), "label": "a", "provider": provider,
            "config_dir": folder, "readiness": "ready", "active_sessions": 0,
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

pub(crate) fn opens(asked: &[Value]) -> Vec<&Value> {
    asked.iter().filter(|ask| ask["run"] == "open").collect()
}

#[tokio::test]
async fn a_start_opens_one_pane_however_often_its_key_comes() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let db = state.vapor_store().unwrap();
    let rex = fake.serve(groups(), move |ask| {
        if ask["run"] == "open" {
            // A start that is cut off here has to stay in the list.
            let id = ask["key"].as_str().unwrap();
            assert!(db.get_task(id).unwrap().is_some());
        }
        willing(ask)
    });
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
    assert_eq!(open["group"], "made-Sessions");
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

#[tokio::test]
async fn a_start_goes_on_when_nobody_waits_for_it() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let mut events = state.subscribe();
    tokio::select! {
        biased;
        _ = begin(&state, session("key", "Fix the build")) => panic!("it didn't wait for Rex"),
        () = std::future::ready(()) => {}
    }
    loop {
        if let PoolEvent::TaskUpdated(task) = events.recv().await.unwrap()
            && task.rex_block.as_deref() == Some("b-new")
        {
            break;
        }
    }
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
async fn a_failed_reopen_keeps_the_record_and_checkpoint_for_retry() {
    use vapor_providers::rex_recovery::{Recovery, reference};

    let dir = tempfile::tempdir().unwrap();
    let fake = FakeRex::new();
    let pool = Some(dir.path().join("pool.json"));
    let state = fake.give(DaemonState::new(Default::default(), pool, None));
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let mut task = working(&state);
    task.state = TaskState::Failed;
    task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
    let conversation = "11111111-2222-4333-8444-555555555555";
    let native = task.facets.get_mut(NATIVE_SESSION_FACET).unwrap();
    native["id"] = json!(conversation);
    native["account_id"] = json!(task.account_id);
    state.hold_tasks().upsert(task.clone());
    state.persist_tasks().await.unwrap();

    let files = Recovery::new(&state.effective_home_dir());
    files.configure(Some(true)).unwrap();
    let run: Checkpoint = serde_json::from_value(json!({
        "generation": files.settings().unwrap().generation, "host": state.host_id(),
        "session": task.session_id, "block": task.rex_block, "wrapper": task.pid,
        "wrapper_birth": "1", "child": i32::MAX, "child_birth": "1", "saved": 1,
        "cwd": task.cwd, "cwd_key": "", "account": task.account_id, "provider": task.provider,
        "profile_key": "", "conversation": conversation, "relative_file": "", "working": true,
        "options": {"mode": "plan", "permissions": "off", "native_review": false,
            "launch_questions": false, "retries": true, "followup": true, "primer": true},
    }))
    .unwrap();
    files.save(&run).unwrap();
    assert_eq!(state.saved_run(&task).await.as_ref(), Some(&run));
    let key = reference(&run.session);
    let db = state.vapor_store().unwrap();
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(dir.path().join("vapor.db")).unwrap();
    raw.execute_batch(
        "CREATE TRIGGER refuse_reopen BEFORE INSERT ON core_tasks
         BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END",
    )
    .unwrap();
    let no = reopen(&state, "one", &key, None).await.unwrap_err();
    assert!(no.1.contains("couldn't save"), "{}", no.1);
    assert!(opens(&rex.lock().unwrap()).is_empty());
    assert_eq!(state.get_task("one").as_ref(), Some(&task));
    assert_eq!(db.get_task("one").unwrap().as_ref(), Some(&task));
    assert_eq!(files.get(&key).as_ref(), Some(&run));

    raw.execute_batch("DROP TRIGGER refuse_reopen").unwrap();
    reopen(&state, "one", &key, None).await.unwrap();
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
    assert_eq!(files.get(&key), None);
    let saved = db.get_task("one").unwrap().unwrap();
    assert_eq!(saved.facets[RESUME_FACET]["options"], json!(run.options));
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
    let home = state.effective_home_dir();
    assert!(mission_receipts::claim(&home, "one", 1234));
    // Nothing waits for real when the clock stands still.
    tokio::time::pause();
    let no = reopen(&state, "one", "key-2", None).await.unwrap_err();
    assert!(no.1.starts_with("This session is still closing."), "{no:?}");
    assert_eq!(ended(&state.get_task("one").unwrap()), Some(Ended::Closed));
    assert!(rex.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_session_that_just_closed_waits_for_its_program_to_end() {
    let home = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
    let mut task = working(&state);
    let since = Instant::now();
    // A session that runs keeps nobody waiting.
    assert_eq!(leaves(&state, "one").await, None);
    task.facets.insert(ENDED.into(), json!(Ended::Closed));
    state.hold_tasks().upsert(task);
    let (block, shell) = ("b-2".into(), None);
    let pane = Some(Old { block, shell });
    assert_eq!(leaves(&state, "one").await, pane);
    assert_eq!(since.elapsed(), Duration::ZERO);

    let file = home.path().join(".local/state/vapor/starts/one");
    let wrapper = fs::File::open(file).unwrap();
    wrapper.lock().unwrap();
    let ends = async {
        tokio::time::sleep(Duration::from_secs(3)).await;
        wrapper.unlock().unwrap();
    };
    tokio::join!(leaves(&state, "one"), ends);
    let waited = since.elapsed();
    assert!(
        waited < CLOSING && waited >= Duration::from_secs(3),
        "{waited:?}"
    );
}

#[tokio::test]
async fn a_session_takes_its_pane_back_from_an_empty_shell() {
    for (ours, folder, makes_room) in [
        (true, "/", true),
        (true, "/tmp", false),
        (false, "/", false),
    ] {
        let fake = FakeRex::new();
        let state = daemon(&fake).await;
        let mut task = working(&state);
        task.state = TaskState::Failed;
        task.facets.insert(LOST_FACET.into(), json!({"at": 1}));
        if ours {
            task.facets.insert(ONE_CLIENT.into(), true.into());
        }
        state.hold_tasks().upsert(task);
        let rex = fake.serve(groups(), move |ask| {
            let shell = json!({"shell": u32::MAX, "folder": folder, "text": "$ ", "ready": true});
            if ask["run"] == "look" {
                return Some(json!({ "done": shell }));
            }
            willing(ask)
        });
        until(&state, Rex::Connected).await;
        reopen(&state, "one", "key-2", None).await.unwrap();
        let asked = rex.lock().unwrap().clone();
        let mut old = json!({"group": "s-1", "block": "b-2"});
        if makes_room {
            old["shell"] = u32::MAX.into();
            old["text"] = "$ ".into();
        }
        assert_eq!(opens(&asked)[0]["instead"], old);
    }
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

#[tokio::test]
async fn a_start_that_rex_never_answered_goes_on_with_the_next_connection() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), |ask| {
        (ask["run"] == "group").then(|| willing(ask).unwrap())
    });
    until(&state, Rex::Connected).await;
    let new = |key: &str| session(key, "Fix the build");
    begin(&state, new("one")).await.unwrap();
    assert_eq!(state.get_task("one").unwrap().rex_block, None);
    // Rex has forgotten the key of this one.
    let mut old = record(&state, "old".into(), new("old")).unwrap();
    old.updated_at_secs = 1;
    state.hold_tasks().upsert(old);

    until(&state, Rex::Connecting).await;
    let mut events = state.subscribe();
    let rex = fake.serve(groups(), willing);
    let task = |id: &str| state.get_task(id).unwrap();
    while task("one").rex_block.is_none() || ended(&task("old")).is_none() {
        events.recv().await.unwrap();
    }
    let asked = rex.lock().unwrap().clone();
    let [open] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(open["key"], "one");
    let home = state.effective_home_dir();
    assert!(!mission_receipts::claim(&home, "old", 1), "it starts late");
}

#[tokio::test]
async fn a_timeout_waiting_for_the_lock_cannot_stop_a_new_opening() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let mut task = record(&state, "key".into(), session("key", "Fix the build")).unwrap();
    state.hold_tasks().upsert(task.clone());
    let turn = state.session_turn().lock().await;
    let opening = task.facets.get(OPENING).cloned();
    let timer = settle_timeout(&state, "key", opening.as_ref());
    tokio::pin!(timer);
    tokio::select! {
        biased;
        () = &mut timer => panic!("the timer skipped the lock"),
        () = std::future::ready(()) => {}
    }
    let home = state.effective_home_dir();
    assert!(mission_receipts::allow(&home, "key", "next").unwrap());
    task.facets.insert(OPENING.into(), json!("next"));
    state.hold_tasks().upsert(task.clone());
    drop(turn);
    timer.await;
    assert_eq!(state.get_task("key"), Some(task));
    assert!(mission_receipts::try_claim(&home, "key", "next", 1).unwrap());
}

#[tokio::test]
async fn a_start_ran_when_its_client_registered_or_its_wrapper_runs() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let home = state.effective_home_dir();
    assert!(mission_receipts::claim(&home, "runs", 1));
    fs::write(home.join(".local/state/vapor/starts/gone"), "1").unwrap();
    for (id, registered, ran) in [
        ("registered", true, true),
        ("runs", false, true),
        ("gone", false, false),
        ("late", false, false),
    ] {
        let mut task = record(&state, id.into(), session(id, "Fix the build")).unwrap();
        task.rex_block = Some("b-2".into());
        task.session_id = registered.then(|| vapor_proto::SessionId(id.into()));
        state.hold_tasks().upsert(task);
        let settled = settle(&state, id).await;
        assert_eq!(settled == Settled::Started(id.into()), ran, "{id}");
        let task = state.get_task(id).unwrap();
        assert_eq!(ended(&task).is_none(), ran, "{id}");
    }
    assert!(!mission_receipts::claim(&home, "late", 1), "it starts late");
}

#[tokio::test]
async fn a_start_that_nobody_registers_fails_by_itself() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let _rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let mut events = state.subscribe();
    begin(&state, session("key", "Fix the build"))
        .await
        .unwrap();
    // Nothing waits for real when the clock stands still.
    tokio::time::pause();
    while ended(&state.get_task("key").unwrap()).is_none() {
        events.recv().await.unwrap();
    }
    tokio::time::resume();
    let task = state.get_task("key").unwrap();
    assert_eq!(task.headline, "It never started.");
    // The same request can try again.
    begin(&state, session("key", "Fix the build"))
        .await
        .unwrap();
    assert_eq!(ended(&state.get_task("key").unwrap()), None);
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

#[tokio::test]
async fn a_conversation_never_runs_in_two_sessions() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let running = working(&state);
    let mut old = running.clone();
    old.id = "old".into();
    old.state = TaskState::Exited;
    old.updated_at_secs = 9;
    let mut far = old.clone();
    far.id = "far".into();
    far.host_id = Some(HostId("elsewhere".into()));
    for task in [old, far] {
        state.hold_tasks().upsert(task);
    }
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let one = || Ok("one".to_owned());
    assert_eq!(reopen(&state, "old", "key-2", None).await, one());
    for id in ["one", "old", "conversation"] {
        assert_eq!(resume(&state, id).await, one().map(Some), "{id}");
    }
    assert_eq!(resume(&state, "far").await, Ok(None));
    open(&state, "old".into(), Some("b-1".into()))
        .await
        .unwrap();
    let asked = rex.lock().unwrap().clone();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(
        (&asked[0]["run"], &asked[0]["block"]),
        (&json!("focus"), &json!("b-2"))
    );
}

const CONVERSATION: &str = "0f8e6c1a-1111-4222-8333-444455556666";

/// Writes a Claude conversation that ran without Vapor. Returns its folder, and the place
/// where the login `claude:a` looks for it.
fn conversation(state: &DaemonState) -> (String, PathBuf) {
    let home = state.effective_home_dir();
    let folder = home.join("api");
    fs::create_dir(&folder).unwrap();
    let folder = folder.to_string_lossy().into_owned();
    let file = conversation_path(&home.join(".claude"), &folder, CONVERSATION);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let line = json!({"type": "user", "cwd": folder, "sessionId": CONVERSATION});
    fs::write(file, format!("{line}\n")).unwrap();
    let login = home.join("logins/claude");
    let copy = conversation_path(&login, &folder, CONVERSATION);
    (folder, copy)
}

#[tokio::test]
async fn a_conversation_from_outside_becomes_one_session() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let (folder, copy) = conversation(&state);
    let rex = fake.serve(groups(), willing);
    until(&state, Rex::Connected).await;
    let nobody = "0f8e6c1a-9999-4222-8333-444455556666";
    assert_eq!(resume(&state, nobody).await, Ok(None));
    let (one, two) = tokio::join!(resume(&state, CONVERSATION), resume(&state, CONVERSATION));
    let id = one.unwrap().unwrap();
    assert_eq!(two.unwrap(), Some(id.clone()));

    let task = state.get_task(&id).unwrap();
    assert_eq!(task.cwd, folder);
    assert_eq!(task.title, "Resume Claude conversation 0f8e6c1a");
    let resumed = json!({"id": CONVERSATION, "account_id": "claude:a"});
    assert_eq!(task.facets[RESUME_FACET], resumed);
    assert!(runs_conversation(&task, CONVERSATION));
    assert!(copy.is_file());
    let asked = rex.lock().unwrap().clone();
    let [pane] = opens(&asked)[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(pane["folder"], *folder);
}

#[tokio::test]
async fn a_conversation_that_rex_refused_leaves_nothing_behind() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    let (_, copy) = conversation(&state);
    let mut tries = 0;
    let _rex = fake.serve(groups(), move |ask| {
        tries += usize::from(ask["run"] == "open");
        match ask["run"].as_str() {
            Some("open") if tries == 1 => Some(json!({"no": "code=bad_request"})),
            Some("open") => None,
            _ => willing(ask),
        }
    });
    until(&state, Rex::Connected).await;
    let no = resume(&state, CONVERSATION).await.unwrap_err();
    assert_eq!(no.0, Refusal::Rex);
    assert!(!copy.exists());
    assert!(state.list_tasks().is_empty());

    // Rex goes away the next time. Its pane may be open, and then it needs the files.
    let id = resume(&state, CONVERSATION).await.unwrap().unwrap();
    let task = state.get_task(&id).unwrap();
    assert_eq!((task.state, task.rex_block), (TaskState::Launching, None));
    assert!(copy.is_file());
}
