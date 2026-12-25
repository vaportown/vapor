// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::home::actions::tests::{daemon, opens, with_logins};
use crate::home::needs;
use crate::rex_link::tests::{Asked, FakeRex, STARTED, groups, until, willing};
use serde_json::json;
use vapor_proto::home::{HomeReply, Reply, Rex};
use vapor_proto::{NATIVE_SESSION_FACET, SessionId, TaskState};

/// Adds a session whose wrapper `began` then, said one thing, and vanished later.
fn lose(state: &DaemonState, id: &str, block: &str, began: u64) {
    lose_during(state, id, block, began, TaskState::Working);
}

fn lose_during(state: &DaemonState, id: &str, block: &str, began: u64, before: TaskState) {
    let session = SessionId::new(1234, began);
    let task = json!({
        "id": id, "prompt": "Fix the build", "title": id, "provider": "codex", "cwd": "/",
        "project": "/", "rex_session": "s-1", "rex_block": block, "pid": 1234,
        "session_id": session, "account_id": "codex:a", "state": "working", "headline": "",
        "created_at_secs": 1, "updated_at_secs": began + 1, "host_id": state.host_id(),
        "origin": "dispatch",
        "facets": {NATIVE_SESSION_FACET: {
            "provider": "codex", "id": format!("conversation {id}"), "account_id": "codex:a",
        }},
    });
    let mut tasks = state.hold_tasks();
    let mut task: TaskRecord = serde_json::from_value(task).unwrap();
    task.state = before;
    if before == TaskState::Waiting {
        task.attention = Some(vapor_proto::TaskAttention {
            kind: vapor_proto::AttentionKind::Question,
            message: "Which folder?".into(),
            since_secs: began + 1,
        });
    }
    tasks.upsert(task);
    tasks.session_lost(&session, began + 3600).unwrap();
}

/// Loses two sessions with the Rex before this one.
fn lose_two(state: &DaemonState) {
    lose(state, "one", "b-1", STARTED - 3600);
    lose(state, "two", "b-2", STARTED - 1);
}

fn change(state: &DaemonState, id: &str, change: impl FnOnce(&mut TaskRecord)) {
    let mut task = state.get_task(id).unwrap();
    change(&mut task);
    state.hold_tasks().upsert(task);
}

/// A Rex that opens every pane, each with a block of its own.
fn serve(fake: &FakeRex) -> Asked {
    fake.serve(groups(), |ask| {
        let mut reply = willing(ask)?;
        if ask["run"] == "open" {
            reply["done"]["block"] = json!(format!("b-{}", ask["key"].as_str().unwrap()));
        }
        Some(reply)
    })
}

/// Every item in the queue, in words.
fn shown(state: &DaemonState) -> Vec<String> {
    let words = |need: needs::Need| {
        let Reply::One { answers } = need.reply else {
            panic!("{need:?}")
        };
        let answers: Vec<_> = answers.into_iter().map(|answer| answer.label).collect();
        format!("{} {}", need.text, answers.join(", "))
    };
    needs::read(state).into_iter().map(words).collect()
}

async fn press(state: &DaemonState, item: &needs::Need, action: &str) -> crate::home::Reply {
    let given = Given::One(action.into());
    needs::answer(state, item.id.clone(), item.seen.clone(), given).await
}

/// Waits until no session has a mark and the answer to the item is carried out.
async fn settled(state: &DaemonState) {
    let mut wake = state.home_signal().subscribe();
    while !all_marked(state, &Item::default()).is_empty() {
        wake.changed().await.unwrap();
    }
    drop(state.ended_with_rex().lock().await);
}

#[test]
fn a_session_that_began_before_this_rex_ended_with_the_last_one() {
    assert_eq!(end(99, 101, 100, 101), End::WithRex);
    // Rex was back within the second in which the session began.
    assert_eq!(end(100, 101, 100, 101), End::WithRex);
    // The link takes a moment to say that Rex is gone.
    assert_eq!(end(101, 500, 100, 499 + ENDING), End::Unsure);
    assert_eq!(end(101, 500, 100, 500 + ENDING), End::Alone);
}

// [sessions.reopen]
#[tokio::test]
async fn one_item_counts_the_sessions_that_ended_with_rex_and_leaves_with_the_last() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose_two(&state);
    look(&state).await;
    assert!(shown(&state).is_empty(), "Rex isn't back");

    let _rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    let words = "2 sessions ended with Rex, 2 of them in the middle of work. Reopen them, Dismiss";
    assert_eq!(shown(&state), [words]);
    let item = needs::read(&state).remove(0);
    look(&state).await;
    assert_eq!(needs::read(&state), [item]);

    actions::reopen(&state, "one", "by hand", None)
        .await
        .unwrap();
    look(&state).await;
    let words = "1 session ended with Rex in the middle of work. Reopen it, Dismiss";
    assert_eq!(shown(&state), [words]);

    // Another session goes on with the conversation of the last one.
    let mut other = state.get_task("two").unwrap();
    other.facets.remove(LOST_FACET);
    other.id = "three".into();
    other.state = TaskState::Working;
    state.hold_tasks().upsert(other);
    look(&state).await;
    assert!(shown(&state).is_empty());
}

// [sessions.reopen]
#[tokio::test]
async fn reopening_keeps_interrupted_turns_and_questions_visible_without_sending_anything() {
    use vapor_proto::{PoolEvent, RESUME_FACET, SessionActivity};

    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose(&state, "one", "b-1", STARTED - 30);
    lose_during(&state, "two", "b-2", STARTED - 20, TaskState::Waiting);
    lose_during(&state, "three", "b-3", STARTED - 10, TaskState::Idle);
    let _rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    assert_eq!(
        shown(&state),
        ["3 sessions ended with Rex, 2 of them in the middle of work. Reopen them, Dismiss"]
    );
    let item = needs::read(&state).remove(0);
    press(&state, &item, REOPEN).await.unwrap();
    settled(&state).await;
    let marked = || {
        let rows = crate::home::sessions::read(&state, &[]).1;
        let mut ids: Vec<_> = rows
            .into_iter()
            .filter(|s| s.cut_off)
            .map(|s| s.id)
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(marked(), ["one", "two"]);
    for id in ["one", "two", "three"] {
        let task = state.get_task(id).unwrap();
        assert!(task.facets[RESUME_FACET].get("prompt").is_none());
    }
    let request = vapor_proto::AttachTaskRequest {
        session_id: SessionId::new(4567, STARTED + 10),
        pid: 4567,
        host_id: Some(state.host_id().clone()),
        account_id: vapor_proto::AccountId("codex:a".into()),
        native_session_id: Some("conversation two".into()),
        rex_block: Some("b-2".into()),
    };
    assert!(state.get_task("two").unwrap().facets.contains_key(RETRY));
    state
        .hold_tasks()
        .attach("two", &request, Some(state.host_id()), None, STARTED + 10)
        .unwrap();
    assert!(!state.get_task("two").unwrap().facets.contains_key(RETRY));
    let report = |activity, detail| {
        let status = PoolEvent::SessionStatus {
            session_id: request.session_id.clone(),
            activity,
            attention: None,
            detail,
        };
        state.hold_tasks().apply_pool_event(&status, STARTED + 11);
    };
    report(SessionActivity::Idle, None);
    assert_eq!(marked(), ["one", "two"]);
    report(
        SessionActivity::Working,
        Some(vapor_proto::AWAITING_CLIENT.into()),
    );
    assert_eq!(marked(), ["one", "two"]);
    report(SessionActivity::Working, None);
    report(SessionActivity::Idle, None);
    assert_eq!(marked(), ["one"]);
    assert!(actions::open(&state, "one".into(), None).await.is_err());
    assert_eq!(marked(), ["one"], "a missing pane was never seen");
    change(&state, "one", |task| task.rex_block = Some("b-1".into()));
    // Rex acknowledges focus but doesn't confirm a switch from Home to Work.
    let open_from = |block: &str| actions::open(&state, "one".into(), Some(block.into()));
    assert!(open_from("b-3").await.is_err());
    assert_eq!(marked(), ["one"], "the app stayed in the other group");
    assert_eq!(open_from("b-2").await.unwrap(), HomeReply::Done);
    assert!(marked().is_empty());
    let saved = state
        .vapor_store()
        .unwrap()
        .get_task("one")
        .unwrap()
        .unwrap();
    assert!(!crate::tasks::cut_off(&saved));
}

#[tokio::test]
async fn an_answer_opens_each_session_once() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose_two(&state);
    let rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    let item = needs::read(&state).remove(0);

    // The recovery opens each run with this key. For one session it is faster than the person,
    // and for the other one it is late.
    let key = |id| reference(&state.get_task(id).unwrap().session_id.unwrap());
    let (one, two) = (key("one"), key("two"));
    let recover = async |id, key| actions::reopen(&state, id, key, None).await.unwrap();
    recover("one", &one).await;
    assert_eq!(press(&state, &item, REOPEN).await, Ok(HomeReply::Done));
    let again = press(&state, &item, REOPEN).await;
    assert_eq!(again.unwrap_err().1, "Already answered.");
    settled(&state).await;
    recover("two", &two).await;

    let asked = rex.lock().unwrap().clone();
    let opened: Vec<_> = opens(&asked).iter().map(|open| &open["key"]).collect();
    assert_eq!(opened, [&json!(one), &json!(two)]);
    for id in ["one", "two"] {
        let task = state.get_task(id).unwrap();
        assert_eq!(actions::ended(&task), None);
    }
    look(&state).await;
    assert!(shown(&state).is_empty());
}

#[tokio::test]
async fn a_dismissed_item_stays_away() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose_two(&state);
    let rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    let item = needs::read(&state).remove(0);
    assert_eq!(press(&state, &item, DISMISS).await, Ok(HomeReply::Done));
    settled(&state).await;
    look(&state).await;
    assert!(shown(&state).is_empty());
    assert!(opens(&rex.lock().unwrap()).is_empty());
    // The list of closed sessions keeps it.
    let task = state.get_task("one").unwrap();
    assert_eq!(actions::ended(&task), Some(actions::Ended::Lost));
}

#[tokio::test]
async fn a_session_that_comes_back_by_itself_is_not_offered() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose_two(&state);
    change(&state, "one", |task| {
        let member = json!({"mission_id": "m", "role": "worker"});
        task.facets
            .insert(vapor_proto::missions::FACET.into(), member);
    });
    let _rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    let words = "1 session ended with Rex in the middle of work. Reopen it, Dismiss";
    assert_eq!(shown(&state), [words]);

    let files = Recovery::new(&state.effective_home_dir());
    files.configure(Some(false)).unwrap();
    look(&state).await;
    assert!(shown(&state).is_empty());
}

#[tokio::test]
async fn a_session_that_the_person_closed_is_not_offered() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose_two(&state);
    // Its pane was closed, and then Rex ended before the client did.
    change(&state, "one", |task| {
        let closed = json!(actions::Ended::Closed);
        task.facets.insert(actions::ENDED.into(), closed);
    });
    let _rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    let words = "1 session ended with Rex in the middle of work. Reopen it, Dismiss";
    assert_eq!(shown(&state), [words]);

    // The person closes the shell that Rex put in the place of the other one.
    let before = rex_link::layout(&state).unwrap();
    let mut now = (*before).clone();
    now.panes.retain(|pane| pane.block != "b-2");
    // One that is missing after a restart wasn't closed by anybody.
    state.note_panes(None, &now);
    look(&state).await;
    assert_eq!(shown(&state), [words]);
    state.note_panes(Some(&before), &now);
    look(&state).await;
    assert!(shown(&state).is_empty());
}

#[tokio::test]
async fn a_session_that_ended_alone_is_not_offered() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose(&state, "one", "b-1", STARTED + 1);
    let _rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    assert!(shown(&state).is_empty());
    // The next restart of Rex doesn't bring it up either.
    assert!(all_marked(&state, &Item::default()).is_empty());
}

#[tokio::test]
async fn the_item_outlives_the_daemon() {
    let data = tempfile::tempdir().unwrap();
    let start = async |fake: &FakeRex| {
        let pool = Some(data.path().join("pool.json"));
        let state = DaemonState::load_or_new(Default::default(), pool, None).unwrap();
        with_logins(fake.give(state)).await
    };
    let fake = FakeRex::new();
    let state = start(&fake).await;
    lose_two(&state);
    state.persist_tasks().await.unwrap();
    let _rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    let item = needs::read(&state).remove(0);
    drop(state);

    let fake = FakeRex::new();
    let state = start(&fake).await;
    look(&state).await;
    assert_eq!(needs::read(&state), std::slice::from_ref(&item));
    let rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    assert_eq!(needs::read(&state), std::slice::from_ref(&item));
    assert_eq!(press(&state, &item, REOPEN).await, Ok(HomeReply::Done));
    settled(&state).await;
    assert_eq!(opens(&rex.lock().unwrap()).len(), 2);
    look(&state).await;
    assert!(shown(&state).is_empty());
}

#[tokio::test]
async fn the_item_stays_when_rex_cant_open_the_sessions() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose_two(&state);
    claude_login::tell(&state, KEY, content(2));
    fake.say("no Rex server is running at /rex.sock, and autostart is disabled");
    until(&state, Rex::NotRunning).await;
    let item = needs::read(&state).remove(0);
    let no = press(&state, &item, REOPEN).await.unwrap_err();
    assert_eq!(no.1, "Rex isn't running. Open Rex, then try again.");
    look(&state).await;
    assert_eq!(needs::read(&state), [item]);
}

// [sessions.reopen] A refusal leaves the session available for another try.
#[tokio::test]
async fn a_session_that_rex_refuses_to_open_stays_in_the_item() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose_two(&state);
    let mut refused = Some(reference(
        &state.get_task("two").unwrap().session_id.unwrap(),
    ));
    let (asked, mut opened) = tokio::sync::watch::channel(0);
    let _rex = fake.serve(groups(), move |ask| {
        let mut reply = willing(ask)?;
        if ask["run"] == "open" {
            asked.send_modify(|opened| *opened += 1);
            if ask["key"].as_str() == refused.as_deref() {
                refused = None;
                // The group has as many tabs as Rex takes.
                return Some(json!({"no": "too many windows code=conflict status=409"}));
            }
            reply["done"]["block"] = json!(format!("b-{}", ask["key"].as_str().unwrap()));
        }
        Some(reply)
    });
    until(&state, Rex::Connected).await;
    look(&state).await;
    let item = needs::read(&state).remove(0);
    assert_eq!(press(&state, &item, REOPEN).await, Ok(HomeReply::Done));
    // The answer holds the lock until it is carried out.
    opened.wait_for(|opened| *opened == 2).await.unwrap();
    drop(state.ended_with_rex().lock().await);

    look(&state).await;
    let item = needs::read(&state).remove(0);
    assert!(item.text.starts_with("1 session ended with Rex.\n"));
    assert!(
        item.text
            .lines()
            .nth(1)
            .is_some_and(|why| why.contains("Rex"))
    );
    assert_eq!(press(&state, &item, REOPEN).await, Ok(HomeReply::Done));
    opened.wait_for(|opened| *opened == 3).await.unwrap();
    drop(state.ended_with_rex().lock().await);
    look(&state).await;
    assert!(shown(&state).is_empty());
    assert_eq!(actions::ended(&state.get_task("two").unwrap()), None);
}

// [sessions.reopen] A worktree or drive may be gone.
#[tokio::test]
async fn a_session_whose_folder_is_gone_says_so_and_stays_as_it_was() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose_two(&state);
    change(&state, "one", |task| task.cwd = "/no/such/folder".into());
    let before = state.get_task("one");
    let rex = serve(&fake);
    until(&state, Rex::Connected).await;
    let opened = actions::reopen(&state, "one", "by hand", None).await;
    let words = "There is no folder /no/such/folder.";
    assert_eq!(opened.map_err(|no| no.1), Err(words.to_owned()));
    assert!(opens(&rex.lock().unwrap()).is_empty());
    assert_eq!(state.get_task("one"), before);
}

// [sessions.reopen] Rex opened the panes, and then no client registered: Rex or the Mac went
// down once more, or the wrapper couldn't start.
#[tokio::test]
async fn a_session_whose_new_pane_never_starts_is_offered_again() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose_two(&state);
    let rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    let item = needs::read(&state).remove(0);
    let mut wake = state.home_signal().subscribe();
    assert_eq!(press(&state, &item, REOPEN).await, Ok(HomeReply::Done));
    settled(&state).await;
    let ended = || ["one", "two"].map(|id| actions::ended(&state.get_task(id).unwrap()));
    assert_eq!(ended(), [None, None]);

    // Nobody waits two real minutes for a wrapper here.
    tokio::time::pause();
    while ended().contains(&None) {
        wake.changed().await.unwrap();
    }
    tokio::time::resume();
    look(&state).await;
    let words = shown(&state);
    assert_eq!(words.len(), 1, "nobody hears of the two sessions");
    assert!(words[0].starts_with("2 sessions ended with Rex"));
    assert!(words[0].contains("It never started."));

    // Rex brings the pane of a key that it knows, and in these nothing starts any more.
    let item = needs::read(&state).remove(0);
    assert_eq!(press(&state, &item, REOPEN).await, Ok(HomeReply::Done));
    settled(&state).await;
    let asked = rex.lock().unwrap().clone();
    let keys = opens(&asked).into_iter().map(|open| open["key"].as_str());
    assert_eq!(keys.collect::<BTreeSet<_>>().len(), 4);
}

// [sessions.reopen] The wrapper in the new pane gives up before its client starts, for example
// because its registration is refused or takes too long.
#[tokio::test]
async fn a_session_whose_wrapper_gives_up_is_offered_again() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose(&state, "one", "b-1", STARTED - 1);
    let _rex = serve(&fake);
    until(&state, Rex::Connected).await;
    look(&state).await;
    let item = needs::read(&state).remove(0);
    assert_eq!(press(&state, &item, REOPEN).await, Ok(HomeReply::Done));
    settled(&state).await;
    assert!(actions::ended(&state.get_task("one").unwrap()).is_none());

    state.task_launch_failed("one".into()).await.unwrap();
    let restored = state.get_task("one").unwrap();
    assert_eq!(actions::lost_pane(&restored), Some("b-1"));
    assert!(!restored.facets.contains_key(RETRY));
    look(&state).await;
    let words = shown(&state);
    assert_eq!(words.len(), 1, "nobody hears that it didn't open");
    assert!(words[0].contains("It couldn't start."));
    assert!(words[0].contains("Reopen it"));
}

// [sessions.reopen] The daemon restarts before the reply and cannot find the wrapper.
#[tokio::test]
async fn a_missing_wrapper_while_finishing_a_start_brings_the_item_back() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    lose(&state, "one", "b-1", STARTED - 1);
    let rex = serve(&fake);
    until(&state, Rex::Connected).await;
    actions::reopen(&state, "one", "first", None).await.unwrap();
    change(&state, "one", |task| task.rex_block = None);
    std::fs::remove_file(state.effective_home_dir().join("vapor")).unwrap();
    let mut wake = state.home_signal().subscribe();
    actions::finish_starts(&state);
    while actions::ended(&state.get_task("one").unwrap()).is_none() {
        wake.changed().await.unwrap();
    }
    look(&state).await;
    assert!(shown(&state)[0].contains("It never started."));
    assert_eq!(opens(&rex.lock().unwrap()).len(), 1);
}

// [sessions.reopen] The person reads the reason where they asked for the session.
#[tokio::test]
async fn a_refusal_doesnt_call_a_session_ended_with_rex_that_ended_alone() {
    let fake = FakeRex::new();
    let state = daemon(&fake).await;
    // Something ended its wrapper long ago, and Rex went on.
    lose(&state, "one", "b-1", STARTED + 1);
    let _rex = fake.serve(groups(), |ask| {
        if ask["run"] == "open" {
            return Some(json!({"no": "too many windows code=conflict status=409"}));
        }
        willing(ask)
    });
    until(&state, Rex::Connected).await;
    look(&state).await;
    assert!(shown(&state).is_empty());
    let no = actions::reopen(&state, "one", "by hand", None).await;
    assert!(no.unwrap_err().1.contains("tabs"));
    look(&state).await;
    assert_eq!(shown(&state), Vec::<String>::new());
}
