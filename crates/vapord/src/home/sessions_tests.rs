// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::http::Peer;
use axum::{Extension, extract::ConnectInfo};
use serde_json::{Value, json};
use vapor_core::RoutingPolicy;
use vapor_proto::home::Effort;
use vapor_proto::{
    AccountId, AttentionKind, HandoffReceipt, PoolEvent, ProviderKind, SessionActivity, SessionId,
    SwapEpoch, TaskAttention, missions,
};
use vapor_search::history::{ChapterText, DigestCommit, DigestSource, DigestState, DigestText};

/// A session that works in a terminal outside Rex.
pub(crate) fn task(id: &str) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        prompt: "Fix the upload test".into(),
        title: id.into(),
        provider: ProviderKind::Claude,
        cwd: "/work/api".into(),
        project: "api".into(),
        rex_session: String::new(),
        rex_window: None,
        rex_block: None,
        account_id: None,
        session_id: None,
        pid: None,
        state: TaskState::Working,
        headline: String::new(),
        created_at_secs: 10,
        updated_at_secs: 20,
        host_id: None,
        tier: None,
        model: None,
        attention: None,
        origin: Default::default(),
        facets: Default::default(),
    }
}

pub(crate) fn shown(id: &str) -> Session {
    session(&task(id), &Panes::of(None))
}

// [sessions.chapters] The preview can summarize a closed OpenCode session.
#[test]
fn opencode_closing_a_pane_leaves_room_for_its_last_answer() {
    let mut task = task("open");
    task.account_id = Some(AccountId("opencode".into()));
    task.state = TaskState::Exited;
    task.headline = crate::tasks::CLOSED_IN_REX.into();
    let closed = session(&task, &Panes::of(None));
    assert_eq!(closed.state, SessionState::Closed);
    assert!(closed.summary.is_empty());
    task.headline = "Could not finish".into();
    assert_eq!(said(&task), "Could not finish");
}

// [sessions.open] [prompt.choice]
#[test]
fn a_connection_is_never_a_login_or_a_source_of_chapters_in_session_results() {
    use vapor_proto::connection::{CONNECTION_FACET, SPACE_FACET};
    let mut task = task("review");
    let token = "connection/work/revision";
    let space = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    task.account_id = Some(AccountId(token.into()));
    task.facets.insert(CONNECTION_FACET.into(), json!({
        "id": "work", "source": "claude-api", "model":"code", "payer": "Team", "revision": "revision"
    }));
    task.facets.insert(SPACE_FACET.into(), json!(space));
    task.facets.insert(
        NATIVE_SESSION_FACET.into(),
        json!({
            "id": "11111111-2222-4333-8444-555555555555", "provider": "claude", "account_id": token
        }),
    );
    assert!(conversation(&task).is_none());
    let shown = session(&task, &Panes::of(None));
    assert!(shown.login.is_none());
    let result = serde_json::to_string(&shown).unwrap();
    for private in [token, space, "revision", "Team"] {
        assert!(!result.contains(private));
    }
}

fn daemon() -> DaemonState {
    DaemonState::new(RoutingPolicy::default(), None, None)
}

fn put(state: &DaemonState, task: &TaskRecord) {
    state.hold_tasks().upsert(task.clone());
}

// ---- Places and states ----

fn layout() -> Layout {
    let group = |id: &str| Group {
        id: id.into(),
        name: id.to_uppercase(),
        ours: false,
    };
    let pane = |block: &str, group: &str, tab: &str| Pane {
        block: block.into(),
        group: group.into(),
        tab: tab.into(),
        order: 0,
        named: None,
    };
    Layout {
        groups: ["web", "api", "notes"].map(group).into(),
        panes: vec![pane("b1", "api", "t1"), pane("b3", "web", "t2")],
    }
}

fn in_block(id: &str, block: &str) -> TaskRecord {
    let mut task = task(id);
    task.rex_block = Some(block.into());
    task
}

// [sessions.open] Idle does not prove a client has an empty prompt.
#[test]
fn archive_from_detail_requires_a_terminal_report() {
    let state = daemon();
    let mut row = in_block("quiet", "b1");
    row.state = TaskState::Idle;
    row.session_id = Some(SessionId("wrapper".into()));
    row.pid = Some(std::process::id());
    row.host_id = Some(state.host_id().clone());
    assert!(
        state
            .approval_controls()
            .archive_prompt(&state, &row)
            .is_err()
    );
    row.account_id = Some(AccountId(crate::home::models::OPENCODE.into()));
    assert_eq!(state.home_kept().archive_revision(&row), None);
}

// [sessions.open] [sessions.reopen] [screen.person-only]
#[tokio::test]
async fn archive_from_detail_requires_the_idle_wrapper_shown_and_keeps_history() {
    use crate::session_approval::{input::test_prompt, register_test_wrapper, test_prompt_request};
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use std::sync::atomic::AtomicBool;
    use tower::ServiceExt;

    #[derive(Default)]
    struct Rex {
        missing: AtomicBool,
        closed: AtomicBool,
    }
    impl crate::rex_client::RexClient for Rex {
        fn block_exists(&self, block: &str) -> Result<Option<bool>, String> {
            assert_eq!(block, "b1");
            Ok(Some(
                !self.missing.load(Ordering::SeqCst) && !self.closed.load(Ordering::SeqCst),
            ))
        }
        fn block_root_pid(&self, _: &str, block: &str) -> Result<Option<u32>, String> {
            assert_eq!(block, "b1");
            Ok((!self.missing.load(Ordering::SeqCst)).then(std::process::id))
        }
        fn close_block(&self, _: &str, block: &str) -> Result<(), String> {
            assert_eq!(block, "b1");
            assert!(!self.closed.swap(true, Ordering::SeqCst));
            Ok(())
        }
    }

    let rex = Arc::new(Rex::default());
    let dir = tempfile::tempdir().unwrap();
    let state = daemon()
        .with_home_dir(dir.path().into())
        .with_rex_client(rex.clone());
    let state = actions::tests::with_logins(state).await;
    state.set_local_token("person".into());
    let mut row = in_block("watcher", "b1");
    let now = DaemonState::now_secs();
    let lease = vapor_proto::Lease {
        token: vapor_proto::LeaseToken(1),
        session_id: SessionId("wrapper".into()),
        host_id: state.host_id().clone(),
        account_id: AccountId("claude:a".into()),
        provider: row.provider,
        tier: vapor_proto::ModelTier::Standard,
        acquired_at_secs: now,
        expires_at_secs: now + 120,
    };
    state
        .ledger()
        .write()
        .await
        .restore_leases(vec![lease.clone()], now);
    row.session_id = Some(lease.session_id.clone());
    row.host_id = Some(lease.host_id.clone());
    row.account_id = Some(lease.account_id.clone());
    row.pid = Some(std::process::id());
    row.state = TaskState::Idle;
    row.updated_at_secs = now;
    put(&state, &row);
    let shown = || json!(open(&state, None).1[0]);
    let first = shown();
    let seen = first["archive_revision"]
        .as_u64()
        .expect("Archive for an idle session");
    let app = crate::http::router(state.clone());
    let post = async |who: &str, seen: u64| {
        let request = Request::post(vapor_proto::home::ACT)
            .header("authorization", format!("Bearer {who}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"do":"archive_pane","session":"watcher","seen":seen}).to_string(),
            ))
            .unwrap();
        let reply = app.clone().oneshot(request).await.unwrap();
        let status = reply.status();
        let body = to_bytes(reply.into_body(), 4096).await.unwrap();
        (
            status,
            serde_json::from_slice::<Value>(&body).unwrap_or_default(),
        )
    };
    let (_, agent) = state.tokens().issue("wrapper", "fixture").unwrap().unwrap();
    assert_ne!(post(&agent, seen).await.0, StatusCode::OK);
    row.updated_at_secs += 1;
    put(&state, &row);
    assert_eq!(shown()["updated"], first["updated"]);
    assert_eq!(post("person", seen).await.1["why"], "changed");
    let seen = shown()["archive_revision"].as_u64().unwrap();
    row.session_id = Some(SessionId("another".into()));
    put(&state, &row);
    assert_eq!(shown()["updated"], first["updated"]);
    assert_eq!(post("person", seen).await.1["why"], "changed");
    row.session_id = Some(SessionId("wrapper".into()));
    row.state = TaskState::Working;
    put(&state, &row);
    assert!(shown()["archive_revision"].is_null());
    assert_eq!(post("person", seen).await.1["why"], "changed");
    row.state = TaskState::Idle;
    use vapor_proto::home::TurnEnd;
    for end in [TurnEnd::Checking, TurnEnd::Input] {
        row.headline = end.label().into();
        put(&state, &row);
        assert!(shown()["archive_revision"].is_null());
        assert_eq!(post("person", seen).await.1["why"], "changed");
    }
    row.headline.clear();
    put(&state, &row);
    register_test_wrapper(&state, &lease.session_id);
    test_prompt(&state, &lease, 1, true).await;
    let confirm = async |poll, idle| {
        let mut check = test_prompt_request(&state, &lease.session_id);
        let response = post("person", seen);
        tokio::pin!(response);
        tokio::select! {
            early = &mut response => return early.1,
            request = check.changed() => request.unwrap(),
        }
        test_prompt(&state, &lease, poll, idle).await;
        response.await.1
    };
    // The terminal can acquire a draft while the close is in flight.
    assert_eq!(confirm(2, false).await["why"], "changed");
    test_prompt(&state, &lease, 3, true).await;
    // [sessions.live] A watch or a second editor can appear without a new task revision.
    watch_two_pull_requests(&state);
    assert_eq!(confirm(4, true).await["why"], "changed");
    assert!(shown()["archive_revision"].is_null());
    let db = state.vapor_store().unwrap();
    for id in ["first", "second"] {
        let saved = vapor_store::landings::LandingSave {
            id,
            phase: "merged",
            head_sha: None,
            merge_sha: None,
            state_json: "{}",
            next_poll: None,
        };
        assert!(db.landing_save(&saved, 21).unwrap());
    }
    let looks = &state.home_signal().looks;
    let _screen = looks.open(None, "screen".into());
    let mut view = crate::home::recent::View {
        tiles: vec![row.id.clone()],
        detail: true,
        drafts: vec![row.id.clone()],
        ..Default::default()
    };
    looks.update(None, view.clone(), None);
    assert_eq!(post("person", seen).await.1["why"], "changed");
    view.drafts.clear();
    looks.update(None, view, None);
    let working = async |beside| {
        crate::home::sight(
            axum::extract::State(state.clone()),
            axum::extract::Path("wrapper".into()),
            axum::Json(vapor_proto::home::Sight { beside, runs: None }),
        )
        .await
    };
    assert_eq!(working(1).await, StatusCode::NO_CONTENT);
    assert_eq!(post("person", seen).await.1["why"], "changed");
    assert_eq!(working(0).await, StatusCode::NO_CONTENT);
    assert_eq!(shown()["archive_revision"], seen);
    // The first layout may not have arrived. A different Rex server can own this block.
    rex.missing.store(true, Ordering::SeqCst);
    assert_eq!(confirm(5, true).await["result"], "refused");
    assert_eq!(state.get_task("watcher").unwrap().state, TaskState::Idle);
    assert!(!rex.closed.load(Ordering::SeqCst));
    rex.missing.store(false, Ordering::SeqCst);
    // [queue.changed] A hook can ask while the wrapper reports an idle prompt.
    // The session revision and the last idle poll are both unchanged.
    state
        .register_wrapper(&lease.session_id, Some(&lease.host_id), std::process::id())
        .await
        .unwrap();
    let ask = || {
        let mut request = Request::post(vapor_notify::question::ASK)
            .header("authorization", format!("Bearer {agent}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"prompt":"Which target?", "labels":["Desktop","Phone"], "many":false})
                    .to_string(),
            ))
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(Peer::Process(std::process::id())));
        app.clone().oneshot(request)
    };
    let question = async || {
        let mut wake = state.home_signal().subscribe();
        loop {
            wake.borrow_and_update();
            let needs = crate::home::needs::read(&state);
            if needs.iter().any(|n| n.id.starts_with("native-")) {
                assert!(read(&state, &needs).1[0].archive_revision.is_none());
                return;
            }
            wake.changed().await.unwrap();
        }
    };
    let mut hook = Box::pin(ask());
    tokio::select! {
        reply = &mut hook => panic!("question returned early: {reply:?}"),
        _ = question() => {}
    }
    let refused = confirm(6, true).await;
    assert_eq!(refused["why"], "changed", "{refused}");
    assert!(!rex.closed.load(Ordering::SeqCst));
    drop(hook);
    // [sessions.open] Once the close starts, a new hook cannot enter the queue.
    let pane = state.reserve_finish(&row).unwrap();
    tokio::select! {
        reply = ask() => assert_eq!(reply.unwrap().status(), StatusCode::CONFLICT),
        _ = question() => panic!("asked after the close reservation"),
    }
    drop(pane);
    let result = confirm(7, true).await;
    assert_eq!(result["result"], "done", "{result}");
    assert!(rex.closed.load(Ordering::SeqCst));
    let (_, live, _, _, recent) = open(&state, None);
    assert!(live.is_empty());
    assert_eq!(recent, 1);
    assert_eq!(search(&state, "").0[0].state, SessionState::Closed);
    assert_eq!(post("person", seen).await.1["result"], "refused");
    // Undo in Rex can bring a closed pane back before the wrapper exits.
    rex.closed.store(false, Ordering::SeqCst);
    state.note_panes(None, &layout());
    let (_, live, _, _, recent) = open(&state, Some(&layout()));
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, "watcher");
    assert_eq!(recent, 0);
}

#[test]
fn a_session_stands_where_rex_shows_its_pane() {
    let layout = layout();
    let tab = |group: &str, tab: &str, order| Place::Rex {
        group: group.into(),
        tab: tab.into(),
        order,
    };
    for (layout, block, place) in [
        (Some(&layout), Some("b1"), tab("api", "t1", 0)),
        // Another Rex server shows it, or it runs in a terminal without Rex.
        (Some(&layout), Some("b9"), Place::Elsewhere),
        (Some(&layout), None, Place::Elsewhere),
        (None, None, Place::Elsewhere),
        // Rex hasn't reported anything so far.
        (None, Some("b1"), tab(SOMEWHERE, "b1", u32::MAX)),
    ] {
        let mut task = task("a");
        task.rex_block = block.map(Into::into);
        assert_eq!(Panes::of(layout).place(&task), place, "{block:?}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_session_shows_its_login_and_the_branch_in_its_folder() {
    let (state, folder) = (daemon(), tempfile::tempdir().unwrap());
    let head = folder.path().join(".git/HEAD");
    std::fs::create_dir(folder.path().join(".git")).unwrap();
    // Reading a pipe waits until somebody writes, as a drive does that is slow to answer.
    let pipe = std::process::Command::new("mkfifo").arg(&head).status();
    assert!(pipe.unwrap().success());
    let mut task = task("a");
    task.cwd = folder.path().to_str().unwrap().into();
    task.account_id = Some(AccountId("claude:work".into()));
    put(&state, &task);
    let mut changes = state.home_signal().subscribe();
    let shown = || open(&state, None).1.remove(0);
    for _ in 0..3 {
        let session = shown();
        assert_eq!(session.login.as_deref(), Some("claude:work"));
        assert_eq!(session.branch, None);
    }
    std::fs::write(&head, "ref: refs/heads/fix-upload\n").unwrap();
    changes.changed().await.unwrap();
    assert_eq!(shown().branch.as_deref(), Some("fix-upload"));

    // The session switches, and then reports something.
    std::fs::remove_file(&head).unwrap();
    std::fs::write(&head, "ref: refs/heads/main\n").unwrap();
    assert_eq!(shown().branch.as_deref(), Some("fix-upload"));
    assert!(!changes.has_changed().unwrap());
    note(&state, &task);
    assert_eq!(shown().branch.as_deref(), Some("fix-upload"));
    changes.changed().await.unwrap();
    assert_eq!(shown().branch.as_deref(), Some("main"));
}

#[test]
fn only_groups_with_a_session_are_listed_in_rexs_order() {
    let state = daemon();
    put(&state, &in_block("a", "b1"));
    put(&state, &in_block("b", "b3"));
    let names = |layout: Option<&Layout>| -> Vec<_> {
        let (groups, ..) = open(&state, layout);
        groups.into_iter().map(|group| group.name).collect()
    };
    assert_eq!(names(Some(&layout())), ["WEB", "API"]);
    assert_eq!(names(None), ["Rex"]);
}

#[test]
fn what_a_session_does_decides_where_it_counts() {
    use {AttentionKind as Asks, SessionState as Is, TaskState as Was};
    for (was, asks, is) in [
        (Was::Launching, None, Is::Working),
        (Was::Working, None, Is::Working),
        (Was::Idle, None, Is::Done),
        (Was::Waiting, None, Is::NeedsYou),
        (Was::Working, Some(Asks::Permission), Is::NeedsYou),
        (Was::Idle, Some(Asks::Question), Is::NeedsYou),
        (Was::Working, Some(Asks::Limit), WAITS),
        (Was::Exited, Some(Asks::Permission), Is::Closed),
        (Was::Failed, None, Is::Closed),
    ] {
        let mut task = task("a");
        task.state = was;
        task.attention = asks.map(|kind| TaskAttention {
            kind,
            message: String::new(),
            since_secs: 1,
        });
        assert_eq!(state_of(&task), is, "{was:?}, {asks:?}");
    }
    let mut kept = task("a");
    kept.attention = Some(TaskAttention {
        kind: Asks::Limit,
        message: format!("Usage limit reached. {}", vapor_proto::KEPT_BY_TEXT),
        since_secs: 1,
    });
    assert_eq!(state_of(&kept), Is::NeedsYou);
    // Rex can bring a closed pane back for a minute, and its program runs on until then.
    let mut closed = task("a");
    closed.facets.insert("vapor.ended".into(), json!("closed"));
    assert_eq!(state_of(&closed), Is::Closed);
    let state = daemon();
    put(&state, &closed);
    assert!(open(&state, None).1.is_empty());
}

#[test]
fn a_session_says_only_what_its_mark_does_not() {
    let state = daemon();
    let mut task = task("a");
    let switches = "Switching harness: Codex usage limit reached";
    for (headline, says) in [
        ("Working", ""),
        ("Reading files", ""),
        ("Compacting the conversation", ""),
        ("Ready", ""),
        ("Running on claude:one", ""),
        (switches, "Looking for a login with room"),
        ("Allow Bash: cargo test", "Allow Bash: cargo test"),
        ("", ""),
    ] {
        task.headline = headline.into();
        put(&state, &task);
        assert_eq!(open(&state, None).1[0].summary, says);
    }
}

#[test]
fn switching_session_maps_to_working_even_when_prior_chapters_exist() {
    use vapor_proto::home::{Changing, Live, Now};

    let book = Book::new();
    let mut row = task("a");
    row.session_id = Some(SessionId("wrapper".into()));
    row.account_id = Some(AccountId("claude:one".into()));
    row.state = TaskState::Working;
    row.headline = vapor_proto::SWITCHING_LOGIN.into();
    row.updated_at_secs = 1_000;
    let id = book.talk(&mut row, 1);

    let live_for = |sessions: &[Session], clock| {
        let mut lines = crate::home::live::Lines::default();
        lines.look(&crate::home::recent::View {
            rows: vec!["a".into()],
            count: 1,
            ..Default::default()
        });
        lines.sessions(sessions);
        let mut changes = crate::home::live::Changes::default();
        lines.read(
            "a",
            crate::home::live::Facts {
                change: changes.read(&book.state, "a"),
                ..Default::default()
            },
        );
        lines.news(tokio::time::Instant::now(), clock)
    };

    // Before any chapters exist, `said(task)` surfaces `SWITCHING_LOGIN`, the session
    // maps to `Working`, and the live row reports `Changing::Switching`.
    let (_, sessions, ..) = open(&book.state, None);
    assert_eq!(sessions[0].state, SessionState::Working);
    assert_eq!(sessions[0].summary, vapor_proto::SWITCHING_LOGIN);
    assert_eq!(
        live_for(&sessions, 1_000),
        [Now {
            id: "a".into(),
            live: vec![Live::Changing(Changing::Switching)],
        }]
    );

    // Once prior chapters exist, `Story::fill` populates `summary` from the latest turn,
    // while `SessionState::Working` and `Live::Changing(Changing::Switching)` stay visible.
    book.write(&id, 1, "Find the race", None);
    for headline in [
        vapor_proto::SWITCHING_LOGIN,
        "Switching harness: Claude usage limit reached",
    ] {
        row.headline = headline.into();
        put(&book.state, &row);
        let (_, sessions, ..) = open(&book.state, None);
        assert_eq!(sessions[0].state, SessionState::Working, "{headline}");
        assert_eq!(sessions[0].summary, "Turn 1 ended.", "{headline}");
        assert_eq!(
            live_for(&sessions, 1_000),
            [Now {
                id: "a".into(),
                live: vec![Live::Changing(Changing::Switching)],
            }],
            "{headline}"
        );
    }
}

/// A wrapper can be newer than its daemon.
#[test]
fn a_status_that_the_daemon_does_not_know_is_work() {
    let state = daemon();
    let mut task = task("a");
    task.session_id = Some(SessionId("wrapper".into()));
    task.state = TaskState::Idle;
    put(&state, &task);
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId("wrapper".into()),
        activity: SessionActivity::Working,
        attention: None,
        detail: Some("Sleeping".into()),
    });
    let session = &open(&state, None).1[0];
    assert_eq!(session.state, SessionState::Working);
    assert_eq!(session.summary, "Sleeping");
}

#[test]
fn a_session_in_the_queue_waits_for_the_person() {
    use vapor_proto::home::{NeedKind as Asks, SessionState as Is};
    let after = |kind, was| {
        let need = |session: &str, since| Need {
            id: session.into(),
            kind,
            from: String::new(),
            client: None,
            session: Some(session.into()),
            mission: None,
            text: String::new(),
            detail: None,
            held: None,
            care: false,
            unchecked: false,
            failed: false,
            reply: vapor_proto::home::Reply::Text,
            since,
            until: None,
            seen: String::new(),
        };
        let mut sessions = [shown("a")];
        sessions[0].state = was;
        sessions[0].archive_revision = (was == Is::Done).then_some(1);
        wait_for_answers(&[need("b", 90), need("a", 50), need("a", 5)], &mut sessions);
        if sessions[0].state == Is::NeedsYou {
            assert_eq!(sessions[0].archive_revision, None);
        }
        (sessions[0].state, sessions[0].updated)
    };
    // It ran `vapor ask`, and its own record only says that it works since 20.
    assert_eq!(after(Asks::Question, Is::Working), (Is::NeedsYou, 50));
    assert_eq!(after(Asks::CheckSession, Is::Working), (Is::NeedsYou, 50));
    assert_eq!(after(Asks::SignIn, Is::Working), (Is::NeedsYou, 50));
    assert_eq!(after(Asks::Question, Is::Done), (Is::NeedsYou, 50));
    // [sessions.open] A session prompt also displaces the idle Archive action.
    assert_eq!(after(Asks::CheckSession, Is::Done), (Is::NeedsYou, 50));
    // Finished work can wait.
    assert_eq!(after(Asks::Review, Is::Done), (Is::Done, 20));
    assert_eq!(after(Asks::Usage, WAITS), (WAITS, 20));
}

#[test]
fn the_time_moves_only_when_the_state_does() {
    let state = daemon();
    let report = |doing: TaskState, at: Secs| {
        let mut task = task("a");
        (task.state, task.updated_at_secs) = (doing, at);
        put(&state, &task);
        note(&state, &task);
        open(&state, None).1[0].updated
    };
    assert_eq!(report(TaskState::Working, 100), 100);
    assert_eq!(report(TaskState::Working, 160), 100);
    assert_eq!(report(TaskState::Idle, 200), 200);
    assert_eq!(report(TaskState::Idle, 900), 200);
    assert_eq!(report(TaskState::Working, 950), 950);
}

/// After a restart of the daemon, so also after every update, each wrapper registers again.
#[tokio::test]
async fn a_restart_of_the_daemon_does_not_make_a_resting_session_new() {
    // What the last daemon wrote down is all that this one knows.
    let book = Book::new();
    let (state, pid) = (&book.state, std::process::id());
    let login = AccountId("claude:one".into());
    let saved = |id: &str, origin: TaskOrigin, number: u32| {
        let mut task = task(id);
        (task.state, task.headline, task.origin) = (TaskState::Idle, "Ready".into(), origin);
        (task.pid, task.account_id) = (Some(pid), Some(login.clone()));
        task.host_id = Some(state.host_id().clone());
        task.session_id = Some(SessionId(id.into()));
        let facet = json!({"provider": "claude", "id": native(number), "account_id": login});
        task.facets.insert(NATIVE_SESSION_FACET.into(), facet);
        put(state, &task);
    };
    saved("one", TaskOrigin::Terminal, 1);
    saved("two", TaskOrigin::Dispatch, 2);
    let adopted = vapor_proto::AdoptSessionRequest {
        pid,
        host_id: Some(state.host_id().clone()),
        session_id: SessionId("one".into()),
        account_id: login.clone(),
        provider: ProviderKind::Claude,
        cwd: "/work/api".into(),
        rex_session: None,
        rex_block: None,
        native_session_id: Some(native(1)),
    };
    state.adopt_session(adopted).await.unwrap();
    let attached = vapor_proto::AttachTaskRequest {
        pid,
        host_id: Some(state.host_id().clone()),
        session_id: SessionId("two".into()),
        account_id: login.clone(),
        rex_block: None,
        native_session_id: Some(native(2)),
    };
    state.attach_task("two", attached).await.unwrap().unwrap();

    let shown = open(state, None).1.into_iter();
    let mut shown: Vec<_> = shown.map(|s| (s.id, s.state, s.updated)).collect();
    shown.sort_by(|a, b| a.0.cmp(&b.0));
    let rests = |id: &str| (id.to_owned(), SessionState::Done, 20);
    assert_eq!(shown, [rests("one"), rests("two")]);
}

/// A lease runs out while the computer sleeps, and the wrapper takes a new one for the same login.
/// The next update of Vapor starts the daemon again.
#[tokio::test]
async fn a_night_does_not_make_a_resting_session_new_at_the_next_restart() {
    let book = Book::new();
    let (state, login) = (&book.state, AccountId("claude:one".into()));
    let account = json!({
        "id": login, "provider": "claude", "label": "One", "readiness": "ready",
        "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
        "usage": {"observed_at_secs": DaemonState::now_secs(), "groups": [],
            "earned_reset_available": false},
    });
    let account = serde_json::from_value(account).unwrap();
    state.upsert_account(account).await.unwrap();
    let mut rests = task("one");
    (rests.state, rests.headline) = (TaskState::Idle, "Ready".into());
    (rests.account_id, rests.pid) = (Some(login.clone()), Some(std::process::id()));
    rests.host_id = Some(state.host_id().clone());
    rests.session_id = Some(SessionId("one".into()));
    put(state, &rests);
    assert_eq!(open(state, None).1[0].updated, 20);

    let morning = vapor_proto::AcquireLeaseRequest {
        session_id: SessionId("one".into()),
        host_id: state.host_id().clone(),
        provider: ProviderKind::Claude,
        tier: vapor_proto::ModelTier::Standard,
        exclude_accounts: Vec::new(),
        allow_model_fallback: false,
        allow_cross_provider: false,
        has_queued_images: false,
        ttl_secs: 300,
    };
    let lease = state.acquire_lease(morning).await.unwrap().unwrap();
    assert_eq!(lease.account_id, login);
    // Automatic summaries need proof that this task holds the new lease.
    assert!(state.get_task("one").unwrap().updated_at_secs >= lease.acquired_at_secs);
    // This daemon knows since when the session rests.
    assert_eq!(open(state, None).1[0].updated, 20);

    state.persist_tasks().await.unwrap();
    let next = state.restarted();
    next.reload_tasks();
    let shown = &open(&next, None).1[0];
    assert_eq!((shown.state, shown.updated), (SessionState::Done, 20));
    assert!(next.get_task("one").unwrap().updated_at_secs >= lease.acquired_at_secs);
}

#[tokio::test]
async fn a_changed_status_line_keeps_the_start_of_the_current_state_on_disk() {
    use vapor_proto::SessionActivity;
    let book = Book::new();
    let state = &book.state;
    let mut row = task("one");
    row.session_id = Some(SessionId("one".into()));
    put(state, &row);
    let report = |activity, text: &str, at| {
        let event = PoolEvent::SessionStatus {
            session_id: SessionId("one".into()),
            activity,
            attention: None,
            detail: Some(text.into()),
        };
        state.hold_tasks().apply_pool_event(&event, at).unwrap();
    };
    report(SessionActivity::Working, "Checking", 40);
    report(SessionActivity::Idle, "Checked", 60);
    report(SessionActivity::Idle, "Ready", 80);
    report(SessionActivity::Idle, "Ready for work", 100);
    state.persist_tasks().await.unwrap();
    let next = state.restarted();
    next.reload_tasks();
    assert_eq!(open(&next, None).1[0].updated, 60);
    assert_eq!(next.get_task("one").unwrap().updated_at_secs, 100);
}

// [prompt.newest]
#[test]
fn a_registration_shows_what_ran_without_changing_the_request() {
    use vapor_proto::dispatch::Launched;
    let mut task = task("one");
    let wanted = Started::new(Family::Opus, Some(Effort::Max));
    task.facets.insert(Started::FACET.into(), json!(wanted));
    let mut store = crate::tasks::TaskStore::new();
    store.upsert(task);
    let request = vapor_proto::AttachTaskRequest {
        pid: 1,
        host_id: None,
        session_id: SessionId("first".into()),
        account_id: AccountId("claude:b".into()),
        rex_block: None,
        native_session_id: None,
    };
    let ran = Launched {
        client: Client::Claude,
        model: "claude-opus-5-6".into(),
        effort: Some(Effort::High),
        changed: true,
    };
    store
        .attach_registered("one", &request, None, None, 30, Some(&ran))
        .unwrap();
    // The wrapper learns its conversation later. A second launch report must keep it.
    let mut native = request.clone();
    native.native_session_id = Some("conversation".into());
    let attached = store
        .attach_registered("one", &native, None, None, 31, None)
        .unwrap();
    let retried = store
        .attach_registered("one", &request, None, None, 32, Some(&ran))
        .unwrap();
    assert_eq!(
        retried.facets[vapor_proto::NATIVE_SESSION_FACET]["id"],
        "conversation"
    );
    assert_eq!(Started::of(&attached), Some(wanted));
    let row = session(&attached, &Panes::of(None));
    assert_eq!(row.effort, Some(Effort::High));
    assert_eq!(row.login.as_deref(), Some("claude:b"));
    assert_eq!(row.launch, Some(ran));
}

// [sessions.options]
#[test]
fn persistent_is_visible_before_the_first_launch_report() {
    let mut row = task("one");
    row.provider = ProviderKind::Codex;
    let wanted = Started::new(Family::Astra, Some(Effort::Persistent));
    row.facets.insert(Started::FACET.into(), json!(wanted));
    assert_eq!(
        session(&row, &Panes::of(None)).effort,
        Some(Effort::Persistent)
    );
}

// [sessions.options]
#[test]
fn a_resumed_session_does_not_show_a_level_the_client_did_not_get() {
    use vapor_proto::dispatch::Launched;
    let mut row = task("one");
    row.facets.insert(
        Started::FACET.into(),
        json!({"family":"opus", "effort":"xhigh"}),
    );
    row.facets.insert(
        Launched::FACET.into(),
        json!(Launched {
            client: Client::Claude,
            model: String::new(),
            effort: None,
            changed: true,
        }),
    );
    let shown = session(&row, &Panes::of(None));
    assert_eq!((shown.family, shown.effort), (None, None));
}

#[test]
fn a_session_says_that_it_started_with_ultra() {
    use vapor_proto::dispatch::Launched;
    let (opus, astra) = (Family::Opus, Family::Astra);
    let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
    let shows = |provider, family, level, got: Option<(Effort, bool)>| {
        let mut task = task("one");
        task.provider = provider;
        let wanted = Started::new(family, Some(level));
        task.facets.insert(Started::FACET.into(), json!(wanted));
        if let Some((effort, changed)) = got {
            let ran = Launched {
                client: vapor_providers::model_cache::client(provider),
                model: String::new(),
                effort: Some(effort),
                changed,
            };
            task.facets.insert(Launched::FACET.into(), json!(ran));
        }
        session(&task, &Panes::of(None)).ultra
    };
    let (max, ultra) = (Effort::Max, Effort::Ultra);
    assert!(shows(claude, opus, ultra, None));
    assert!(shows(claude, opus, ultra, Some((max, false))));
    assert!(!shows(claude, opus, max, Some((max, false))));
    // Its login offers less, and the report doesn't say whether that has Ultra.
    let less = Some((Effort::High, true));
    assert!(!shows(claude, opus, ultra, less));

    assert!(shows(codex, astra, ultra, None));
    assert!(shows(codex, astra, ultra, Some((ultra, false))));
    assert!(!shows(codex, astra, ultra, less));
    // It carried on in another client since.
    assert!(!shows(codex, opus, ultra, None));
}

/// Its choice has every change of the person, whichever client the session began in.
#[test]
fn a_session_away_from_home_says_whether_it_runs_with_ultra() {
    use vapor_proto::dispatch::Launched;
    let shows = |ultra| {
        let mut task = task("one");
        let choice = Started {
            ultra,
            ..Started::new(Family::Sol, Some(Effort::Max))
        };
        let ran = Launched {
            client: Client::Claude,
            model: "claude-opus-5-6".into(),
            effort: Some(Effort::Max),
            changed: true,
        };
        task.facets.insert(Started::FACET.into(), choice.kept_up());
        task.facets.insert(Launched::FACET.into(), json!(ran));
        session(&task, &Panes::of(None)).ultra
    };
    assert_eq!(
        [Some(true), Some(false), None].map(shows),
        [true, false, false]
    );
}

#[test]
fn a_session_names_the_model_it_runs() {
    let runs = |provider, model: &str, choice: Value| {
        let mut task = task("a");
        task.provider = provider;
        task.model = Some(model.into());
        task.facets.insert("vapor.choice".into(), choice);
        let session = session(&task, &Panes::of(None));
        (session.client, session.family, session.effort)
    };
    let choice = |family, effort| serde_json::to_value(Started::new(family, effort)).unwrap();
    let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
    assert_eq!(
        runs(claude, "claude-opus-5-6", Value::Null),
        (Client::Claude, Some(Family::Opus), None)
    );
    assert_eq!(
        runs(claude, "", choice(Family::Sonnet, Some(Effort::High))),
        (Client::Claude, Some(Family::Sonnet), Some(Effort::High))
    );
    // The record of an OpenCode session names the client that Vapor wraps it as.
    assert_eq!(
        runs(claude, "", choice(Family::DeepSeek, None)),
        (Client::OpenCode, Some(Family::DeepSeek), None)
    );
    // It ran out of usage on Claude and carried on with Codex.
    assert_eq!(
        runs(codex, "", choice(Family::Opus, Some(Effort::High))),
        (Client::Codex, None, None)
    );
}

#[test]
fn a_session_started_by_hand_in_opencode_says_so() {
    for (model, family) in [
        ("gemma:2b", Some(Family::Local)),
        ("moonshotai/kimi-k3", Some(Family::Kimi)),
        ("z-ai/glm-5.4", Some(Family::Glm)),
        ("qwen/qwen4-coder", None),
        ("vendor/local-coder", None),
    ] {
        let mut task = task("a");
        task.account_id = Some(AccountId("opencode".into()));
        let options = json!({"model": model, "permissions": "off"});
        let facet = vapor_providers::session_options::FACET;
        task.facets.insert(facet.into(), options);
        let session = session(&task, &Panes::of(None));
        assert_eq!(
            (session.client, session.family),
            (Client::OpenCode, family),
            "{model}"
        );
    }
}

// ---- Chapters ----

/// The ID that a client gives a conversation.
fn native(number: u32) -> String {
    format!("{number:08}-1111-1111-1111-111111111111")
}

/// A daemon whose conversations have summaries.
struct Book {
    state: DaemonState,
    index: SearchIndex,
    _dir: tempfile::TempDir,
}

impl Book {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pool = dir.path().join("pool.json");
        let state = DaemonState::new(RoutingPolicy::default(), Some(pool), None);
        let path = history::path(&state.database_path().unwrap());
        Self {
            index: SearchIndex::open_history(&path, true).unwrap(),
            state,
            _dir: dir,
        }
    }

    /// Adds a session and returns the ID of its conversation.
    fn talk(&self, task: &mut TaskRecord, number: u32) -> String {
        let facet = json!({"provider": "claude", "id": native(number)});
        task.facets.insert(NATIVE_SESSION_FACET.into(), facet);
        put(&self.state, task);
        conversation(task).unwrap()
    }

    /// Registers a session the way its wrapper does, and returns the ID of its conversation.
    async fn register(
        &self,
        task: &mut TaskRecord,
        (client, login): (ProviderKind, &str),
        number: u32,
    ) -> String {
        let facet = json!({"provider": client, "id": native(number), "account_id": login});
        task.facets.insert(NATIVE_SESSION_FACET.into(), facet);
        (task.provider, task.account_id) = (client, Some(AccountId(login.into())));
        task.host_id = Some(self.state.host_id().clone());
        task.pid = Some(std::process::id());
        put(&self.state, task);
        self.state.persist_tasks().await.unwrap();
        let wrapper = Some(Extension(ConnectInfo(Peer::Process(std::process::id()))));
        crate::prompt_history::registration(&self.state, task, wrapper).await;
        conversation(task).unwrap()
    }

    /// The wrapper of the session "a" reports that it goes on with another login.
    fn switch(&self, number: u32, from: &str, (client, login): (ProviderKind, &str)) {
        let event = PoolEvent::HandoffCommitted(HandoffReceipt {
            session_id: SessionId("wrapper".into()),
            swap_epoch: SwapEpoch(1),
            from_account: AccountId(from.into()),
            to_account: AccountId(login.into()),
            to_provider: client,
            committed_at_secs: 3,
            reason: None,
        });
        let id = format!("report/wrapper/{number}");
        self.state.record_report(&event, Some("a"), &id).unwrap();
    }

    /// Writes the summary of a conversation's next turn, which started that many seconds in.
    /// `ends` gives the chapter before this turn its last title, and starts a new one.
    fn write(&self, conversation: &str, turn: u64, title: &str, ends: Option<&str>) {
        self.write_at(conversation, turn, turn, title, ends);
    }

    fn write_at(&self, conversation: &str, turn: u64, at: Secs, title: &str, ends: Option<&str>) {
        let host = &self.state.host_id().0;
        let exchange = |turn: u64| format!("e_{turn:024x}");
        let source = DigestSource {
            session_id: conversation.into(),
            exchange_id: exchange(turn),
            source_revision: format!("{turn:064x}"),
            turn,
            previous_exchange_id: (turn > 1).then(|| exchange(turn - 1)),
            member_exchange_ids: vec![exchange(turn)],
            local_status: None,
            started_at_secs: at,
            project: None,
        };
        let DigestState::Ready {
            generation,
            expected_previous_revision,
            ..
        } = self.index.prepare_digest(host, &source).unwrap()
        else {
            panic!("turn {turn} isn't the next one");
        };
        let text = |title: &str| ChapterText {
            title: title.into(),
            summary: format!("{title}, in full."),
        };
        let digest = DigestText {
            short_turn: format!("Turn {turn} ended."),
            chapter: text(title),
            finalized: ends.map(text),
        };
        let done = self
            .index
            .commit_digest(
                host,
                &source,
                generation,
                expected_previous_revision,
                digest,
            )
            .unwrap();
        assert!(matches!(done, DigestCommit::Applied { .. }));
    }

    fn chapters(&self) -> Vec<(String, u32, String)> {
        let (_, _, chapters, ..) = open(&self.state, None);
        let named = chapters.into_iter().map(|c| (c.session, c.number, c.title));
        let mut chapters: Vec<_> = named.collect();
        chapters.sort();
        chapters
    }
}

#[test]
fn a_chapter_is_read_from_the_database_once() {
    let book = Book::new();
    let first = book.talk(&mut task("a"), 1);
    let second = book.talk(&mut task("b"), 2);
    book.write(&first, 1, "Find the race", None);
    book.write(&second, 1, "Name the page", None);
    let reads = || lock(&book.state.home_kept().shelf).reads;
    for _ in 0..10 {
        assert_eq!(book.chapters().len(), 2);
    }
    assert_eq!(reads(), 2);
    // Only the conversation that changed is read again.
    book.write(&first, 2, "Fix the race", None);
    for _ in 0..10 {
        assert_eq!(book.chapters()[0].2, "Fix the race");
    }
    assert_eq!(reads(), 3);
}

#[tokio::test]
async fn a_session_keeps_its_chapters_when_it_moves_to_another_client() {
    let claude = (ProviderKind::Claude, "claude:one");
    let codex = (ProviderKind::Codex, "codex:one");
    let book = Book::new();
    let state = &book.state;
    let mut task = task("a");
    task.session_id = Some(SessionId("wrapper".into()));
    let first = book.register(&mut task, claude, 1).await;
    book.write(&first, 1, "Find the race", None);
    book.write(&first, 2, "Fix it", Some("Found the race"));
    let shown = || {
        let (_, sessions, ..) = open(state, None);
        (book.chapters(), sessions[0].summary.clone())
    };
    let chapter = |number, title: &str| ("a".to_owned(), number, title.to_owned());
    let of_claude = [chapter(1, "Found the race"), chapter(2, "Fix it")];
    assert_eq!(shown(), (of_claude.to_vec(), "Turn 2 ended.".into()));

    // Until the next client starts, the session has no conversation.
    task.facets.remove(NATIVE_SESSION_FACET);
    put(state, &task);
    assert_eq!(book.chapters(), of_claude);

    book.switch(1, "claude:one", codex);
    let second = book.register(&mut task, codex, 2).await;
    assert_eq!(shown(), (of_claude.to_vec(), "Turn 2 ended.".into()));
    for turn in 1..=4 {
        book.write_at(&second, turn, 10 + turn, "Release it", None);
    }
    let mut all = of_claude.to_vec();
    all.push(chapter(3, "Release it"));
    assert_eq!(shown(), (all.clone(), "Turn 4 ended.".into()));
    // An older conversation must not win because its summary arrived last.
    book.write_at(&first, 3, 3, "A delayed fix", None);
    assert_eq!(
        better_title(state, None, "a"),
        Some(("a".into(), "Release it".into()))
    );

    // Back at the first client, it goes on with the first conversation.
    book.switch(2, "codex:one", claude);
    let back = book.register(&mut task, claude, 1).await;
    assert_eq!(back, first);
    book.write_at(&first, 4, 20, "Test it", Some("Fix it"));
    assert_eq!(
        better_title(state, None, "a"),
        Some(("a".into(), "Test it".into()))
    );
    all.push(chapter(4, "Test it"));
    assert_eq!(shown(), (all, "Turn 4 ended.".into()));

    // The search finds what the other client did, also after the session was closed.
    let found = |words: &str, open_too: bool| -> Vec<_> {
        let (sessions, chapters) = matching(state, words, open_too);
        let ids = sessions.into_iter().map(|session| session.id);
        ids.zip([chapters.len()]).collect()
    };
    let the_session = [("a".to_owned(), 4)];
    assert_eq!(found("release", true), the_session);
    task.state = TaskState::Exited;
    put(state, &task);
    state.persist_tasks().await.unwrap();
    // A daemon that has just started reads it all from the database.
    lock(&state.home_kept().past).clear();
    assert_eq!(found("release", false), the_session);
    assert_eq!(chapters_of(state, &[task]).len(), 4);
}

#[test]
fn a_chapter_shows_what_was_written_last() {
    let book = Book::new();
    let mut task = task("a");
    task.headline = "Reads the queue code.".into();
    let id = book.talk(&mut task, 1);
    assert_eq!(
        open(&book.state, None).1[0].summary,
        "Reads the queue code."
    );

    book.write(&id, 1, "Find the race", None);
    book.write(&id, 2, "Fix the race", None);
    book.write(&id, 3, "Release it", Some("Fixed the race"));
    let (_, sessions, chapters, ..) = open(&book.state, None);
    assert_eq!(sessions[0].summary, "Turn 3 ended.");
    let chapter = |number, title: &str, at| Chapter {
        session: "a".into(),
        number,
        title: title.into(),
        summary: format!("{title}, in full."),
        at,
    };
    assert_eq!(
        chapters,
        [chapter(1, "Fixed the race", 2), chapter(2, "Release it", 3)]
    );
}

#[test]
fn withdrawn_text_is_gone_at_the_next_read() {
    let book = Book::new();
    let id = book.talk(&mut task("a"), 1);
    book.write(&id, 1, "Private", None);
    assert_eq!(book.chapters().len(), 1);
    let host = &book.state.host_id().0;
    book.index.history_forget(host, &id).unwrap();
    let (_, sessions, chapters, ..) = open(&book.state, None);
    assert!(chapters.is_empty());
    assert_eq!(sessions[0].summary, "");
}

// ---- Closed sessions ----

// [sessions.reopen]
#[test]
fn closed_shortens_old_headlines_and_shows_an_interruption_only_once() {
    let book = Book::new();
    let mut old = task("old");
    let summary = || matching(&book.state, "", false).0.remove(0).summary;
    for (state, headline, expected) in [
        (TaskState::Exited, "Exited with status 0", ""),
        (
            TaskState::Failed,
            "Exited with status 130",
            "Ended with an error",
        ),
        (
            TaskState::Failed,
            "Exited with status unknown",
            "Exited with status unknown",
        ),
        (
            TaskState::Failed,
            "Interrupted: resume with `vapor sessions resume old`",
            "Cut off",
        ),
    ] {
        old.state = state;
        old.headline = headline.into();
        put(&book.state, &old);
        assert_eq!(summary(), expected);
    }
    old.rex_block = Some("block".into());
    old.facets
        .insert(vapor_proto::LOST_FACET.into(), json!({"working": true}));
    for headline in [old.headline.clone(), "Cut off".into()] {
        old.headline = headline;
        put(&book.state, &old);
        let (rows, _) = matching(&book.state, "", false);
        assert!(rows[0].cut_off);
        assert!(rows[0].summary.is_empty());
    }
    let id = book.talk(&mut old, 1);
    book.write(&id, 1, "Find the race", None);
    assert_eq!(summary(), "Turn 1 ended.");
}

// [sessions.reopen] Only interrupted work or a pending request gets a mark.
#[test]
fn second_look_a_finished_session_does_not_read_cut_off_after_a_restart_of_rex() {
    let book = Book::new();
    for (id, state, number) in [
        ("busy", TaskState::Working, 1),
        ("idle", TaskState::Idle, 2),
        ("waiting", TaskState::Waiting, 3),
    ] {
        let mut own = task(id);
        let session = SessionId(id.into());
        own.state = state;
        own.rex_block = Some(id.into());
        own.session_id = Some(session.clone());
        own.account_id = Some(AccountId("claude:a".into()));
        put(&book.state, &own);
        let mut tasks = book.state.hold_tasks();
        let conversation = native(number);
        let lost = tasks.lost_with_recovery(&session, 30, Some(&conversation));
        assert_eq!(lost.unwrap().state, TaskState::Failed);
    }
    let (mut rows, _) = matching(&book.state, "", false);
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    let rows: Vec<_> = rows
        .iter()
        .map(|r| (&*r.id, r.cut_off, &*r.summary))
        .collect();
    assert_eq!(
        rows,
        [
            ("busy", true, ""),
            ("idle", false, ""),
            ("waiting", true, "")
        ]
    );
}

#[test]
fn the_chapters_of_a_closed_session_can_be_read() {
    let book = Book::new();
    let mut worker = task("worker");
    worker.state = TaskState::Exited;
    let id = book.talk(&mut worker, 1);
    book.write(&id, 1, "Find the race", None);
    assert!(book.chapters().is_empty());

    // The first one has no conversation so far.
    let chapters = chapters_of(&book.state, &[task("new"), worker]);
    let of: Vec<_> = chapters.iter().map(|c| (&*c.session, &*c.title)).collect();
    assert_eq!(of, [("worker", "Find the race")]);
}

#[test]
fn search_can_read_an_old_conversation_without_offering_to_reopen_it() {
    let book = Book::new();
    let mut old = task("pager");
    old.state = TaskState::Exited;
    old.prompt.clear();
    let id = book.talk(&mut old, 1);
    book.write(&id, 1, "Rebuild index", None);

    assert_eq!(search(&book.state, "rebuild").0[0].id, old.id);
    assert!(matching(&book.state, "", false).0.is_empty());
    assert_eq!(open_at(&book.state, None, old.updated_at_secs).4, 0);
}

#[test]
fn closed_sessions_are_found_by_title_and_chapter() {
    let book = Book::new();
    let add = |id: &str, title: &str, talk: u32, at: Secs, doing: TaskState| {
        let mut task = task(id);
        (task.title, task.updated_at_secs, task.state) = (title.into(), at, doing);
        book.talk(&mut task, talk)
    };
    let gone = TaskState::Exited;
    add("uploads", "Make uploads resumable", 1, 100, gone);
    add("uploads before", "Make uploads resumable", 1, 50, gone);
    let pager = add("pager", "Tune the pager", 2, 200, gone);
    book.write(&pager, 1, "Locking", None);
    // Its conversation carries on in another session.
    add("moved", "Name the page", 3, 300, gone);
    add("moved here", "Name the page", 3, 10, TaskState::Idle);
    // A session without a conversation can still give its request back.
    let mut lost = task("lost");
    lost.state = gone;
    put(&book.state, &lost);
    // A mission lists its workers. Its chat may be all that leads to an archived one.
    for (id, role) in [("worker", Role::Worker), ("chat", Role::Chat)] {
        let mut task = task(id);
        (task.state, task.updated_at_secs) = (gone, 90);
        let mission = missions::facet("one", role);
        task.facets.insert(missions::FACET.into(), mission);
        put(&book.state, &task);
    }

    let find = |words: &str| -> Vec<_> {
        let (sessions, _) = matching(&book.state, words, false);
        sessions.into_iter().map(|session| session.id).collect()
    };
    assert_eq!(find(""), ["pager", "uploads", "chat", "lost"]);
    assert_eq!(find("chat"), ["chat"]);
    assert_eq!(find("worker"), [""; 0]);
    assert_eq!(find("RESUM"), ["uploads"]);
    assert_eq!(find("full lock"), ["pager"]);
    assert_eq!(find("full uploads"), [""; 0]);
    // The first letters of two words find a title too.
    assert_eq!(find("tp"), ["pager"]);
    let (sessions, chapters) = matching(&book.state, "pager", false);
    assert_eq!(sessions[0].place, Place::Nowhere);
    assert_eq!(chapters[0].title, "Locking");

    // The command line searches the open ones too, also before they have a conversation.
    let mut new = task("new");
    new.title = "Rename the pager".into();
    put(&book.state, &new);
    let all = |words: &str| -> Vec<_> {
        let (sessions, _) = search(&book.state, words);
        sessions.into_iter().map(|session| session.id).collect()
    };
    assert_eq!(all("page"), ["new", "moved here", "pager"]);
    assert_eq!(all("resum"), ["uploads"]);
}

// [sessions.count]
#[test]
fn the_snapshot_counts_a_week_of_closed_sessions_without_their_contents() {
    let state = daemon();
    let now = 2 * WEEK;
    for (id, age) in [
        ("yesterday", 86400),
        ("old", WEEK),
        ("last", WEEK - 1),
        ("worker", 1),
        ("empty", 1),
    ] {
        let mut row = task(id);
        row.state = TaskState::Exited;
        row.updated_at_secs = now - age;
        if id == "empty" {
            row.prompt = " \n".into();
        }
        if id == "worker" {
            row.facets.insert(
                missions::FACET.into(),
                missions::facet("mission", Role::Worker),
            );
        }
        put(&state, &row);
    }
    let (_, rows, chapters, _, count) = open_at(&state, None, now);
    assert_eq!(count, 2);
    assert!(rows.is_empty() && chapters.is_empty());
    assert_eq!(open_at(&state, None, now + WEEK).4, 0);
}

#[test]
fn a_change_among_the_closed_sessions_gives_them_another_number() {
    let state = daemon();
    let number = |state: &DaemonState| open(state, None).3;
    let report = |id: &str, doing: TaskState, title: &str, at: Secs| {
        let mut task = task(id);
        (task.state, task.title, task.updated_at_secs) = (doing, title.into(), at);
        put(&state, &task);
        number(&state)
    };
    let (works, gone) = (TaskState::Working, TaskState::Exited);
    // What the open ones do changes nothing.
    let none = report("a", works, "a", 20);
    assert_eq!(report("a", TaskState::Idle, "Find the race", 30), none);
    let mut seen = vec![none];
    for (id, doing, title, at) in [
        ("a", gone, "Find the race", 40),
        ("b", gone, "Name the page", 40),
        ("b", gone, "Name the new page", 40),
        ("b", gone, "Name the new page", 50),
    ] {
        let now = report(id, doing, title, at);
        assert!(!seen.contains(&now), "{id}, {title}, {at}");
        seen.push(now);
    }
    // One of them is opened again, and then ends as before.
    assert_ne!(report("a", works, "Find the race", 60), seen[4]);
    assert_eq!(report("a", gone, "Find the race", 40), seen[4]);

    // The next daemon can't know what a screen asked this one.
    let next = daemon();
    let tasks = state.with_tasks(|tasks| tasks.records().cloned().collect::<Vec<_>>());
    for task in tasks.unwrap() {
        put(&next, &task);
    }
    assert_ne!(number(&next), seen[4]);
}

#[tokio::test]
async fn a_change_in_what_is_written_about_closed_sessions_gives_them_another_number() {
    let book = Book::new();
    let number = || open(&book.state, None).3;
    book.talk(&mut task("open"), 1);
    let mut closed = task("closed");
    closed.state = TaskState::Exited;
    let id = book.talk(&mut closed, 2);
    let first = number();
    // The chapters of an open one are in the feed themselves.
    summarized(&book.state, "open").await;
    assert_eq!(number(), first);
    summarized(&book.state, "closed").await;
    let second = number();
    assert_ne!(second, first);
    withdraw(&book.state, id, None).await.unwrap();
    assert!(![first, second].contains(&number()));
}

#[test]
fn a_search_returns_the_best_fifty() {
    let book = Book::new();
    for number in 0..80 {
        let mut task = task(&format!("session {number}"));
        (task.state, task.updated_at_secs) = (TaskState::Exited, number.into());
        // The oldest one matches best.
        task.title = if number == 0 {
            "Lock it".into()
        } else {
            "Unlock it".into()
        };
        book.talk(&mut task, number);
    }
    let find = |words| -> Vec<_> {
        let (sessions, _) = matching(&book.state, words, false);
        sessions
            .into_iter()
            .map(|session| session.updated)
            .collect()
    };
    let newest: Vec<_> = (30..80).rev().collect();
    assert_eq!(newest.len(), CLOSED);
    assert_eq!(find(""), newest);
    let best: Vec<_> = [0].into_iter().chain((31..80).rev()).collect();
    assert_eq!(find("lock"), best);
}

// ---- Titles ----

// [sessions.chapters]
#[tokio::test]
async fn a_retry_after_publication_recovers_the_title_without_another_summary() {
    let book = Book::new();
    let id = book.talk(&mut task("a"), 1);
    let state = &book.state;
    book.write(&id, 1, "Upload race", None);
    summarized(state, "a").await;
    // The daemon stopped after saving the new chapter and before naming the session.
    book.write(&id, 2, "Mobile rollout", Some("Fixed the upload race"));
    *lock(&state.home_kept().shelf) = Shelf::default();
    for _ in 0..10 {
        assert_eq!(summarized_turns(state, "a", &id).await, Some(2));
        assert_eq!(state.get_task("a").unwrap().title, "Mobile rollout");
    }
    assert_eq!(lock(&state.home_kept().shelf).reads, 1);
    book.write(&id, 3, "Rollout progress", None);
    assert_eq!(summarized_turns(state, "a", &id).await, Some(3));
    assert_eq!(state.get_task("a").unwrap().title, "Mobile rollout");
    assert_eq!(lock(&state.home_kept().shelf).reads, 2);
}

// [sessions.chapters]
#[tokio::test]
async fn a_session_takes_one_title_per_chapter() {
    let book = Book::new();
    let id = book.talk(&mut task("a"), 1);
    let title = async || {
        summarized(&book.state, "a").await;
        book.state.get_task("a").unwrap().title
    };
    assert_eq!(title().await, "a");
    book.write(&id, 1, "Summary unavailable", None);
    assert_eq!(title().await, "a");
    book.write(&id, 2, "Find the race", None);
    assert_eq!(title().await, "Find the race");
    // Follow-ups revise the chapter in search, without renaming the session.
    book.write(&id, 3, "Fix the race", None);
    assert_eq!(title().await, "Find the race");
    assert_eq!(book.chapters()[0].2, "Fix the race");
    book.write(&id, 4, "Release it", Some("Fixed the upload race"));
    assert_eq!(title().await, "Release it");
    assert_eq!(open(&book.state, None).1[0].title, "Release it");
    assert_eq!(search(&book.state, "upload race").0[0].title, "Release it");
    book.write(&id, 5, "Draft release notes", None);
    assert_eq!(title().await, "Release it");
    book.write(&id, 6, "Test the installer", Some("Released"));
    assert_eq!(title().await, "Test the installer");
    assert_eq!(title().await, "Test the installer");
    assert_eq!(lock(&book.state.home_kept().shelf).reads, 6);
    withdraw(&book.state, id, None).await.unwrap();
    assert_eq!(title().await, "a");
}

// [sessions.chapters]
#[tokio::test]
async fn a_chapter_that_matches_the_prompt_also_keeps_its_title() {
    let book = Book::new();
    let mut row = task("a");
    row.title = base_title(&row);
    let id = book.talk(&mut row, 1);
    book.write(&id, 1, &row.title, None);
    summarized(&book.state, "a").await;
    for from in [TitleFrom::Request(&id), TitleFrom::Client(None)] {
        assert!(
            !book
                .state
                .retitle_from("a", &row.title, "Late echo".into(), Some(from))
                .await
        );
    }
    book.write(&id, 2, "The tests pass", None);
    summarized(&book.state, "a").await;
    assert_eq!(book.state.get_task("a").unwrap().title, row.title);
    withdraw(&book.state, id.clone(), None).await.unwrap();
    let from = TitleFrom::Client(Some(&id));
    assert!(
        !book
            .state
            .retitle_from("a", &row.title, "Late echo".into(), Some(from))
            .await
    );
}

// [sessions.chapters]
#[test]
fn the_opening_request_names_the_work_before_the_first_reply() {
    let mut row = task("a");
    row.origin = TaskOrigin::Dispatch;
    row.prompt = "i wanna look into the best way to speed up image uploads on mobile".into();
    assert_eq!(base_title(&row), "Speed up image uploads on mobile");
    row.prompt = "Could you please compare the upload queues? Then run the tests.".into();
    assert_eq!(base_title(&row), "Compare the upload queues");
    row.prompt = "Please check the retry with DB_PASS=hunter2".into();
    let name = base_title(&row);
    assert!(name.starts_with("Check the retry"), "{name}");
    assert!(!name.contains("hunter2"));
    row.prompt =
        "/tmp/rex-clipboard-aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee.png I need to fix image scaling"
            .into();
    assert_eq!(base_title(&row), "Fix image scaling");
}

// [sessions.chapters]
#[tokio::test]
async fn forgetting_a_chapter_also_forgets_its_rex_label() {
    use crate::state::rex_panes::{LABEL, given_labels};
    let book = Book::new();
    let id = book.talk(&mut in_block("a", "b1"), 1);
    book.write(&id, 1, "Private review", None);
    summarized(&book.state, "a").await;
    let mut record = book.state.get_task("a").unwrap();
    assert_eq!(record.title, "Private review");
    assert!(
        !json!(given_labels(&record))
            .to_string()
            .contains("Private review")
    );
    // Also remove the spelling kept by an older daemon.
    record
        .facets
        .insert(LABEL.into(), json!(["Private review"]));
    put(&book.state, &record);
    withdraw(&book.state, id, None).await.unwrap();
    let restored = book.state.get_task("a").unwrap();
    assert_eq!(restored.title, "a");
    assert!(!json!(restored).to_string().contains("Private review"));
}

#[test]
fn a_name_from_a_person_or_a_mission_stays() {
    let book = Book::new();
    let mut task = in_block("a", "b1");
    let id = book.talk(&mut task, 1);
    book.write(&id, 1, "Find the race", None);
    let mut layout = layout();
    let better = |layout: &Layout| better_title(&book.state, Some(layout), "a");
    let found = Some(("a".to_owned(), "Find the race".to_owned()));
    assert_eq!(better(&layout), found);
    // An empty label is no name.
    layout.panes[0].named = Some(" ".into());
    assert_eq!(better(&layout), found);
    layout.panes[0].named = Some("My upload fix".into());
    assert_eq!(better(&layout), None);
    assert_eq!(Panes::of(Some(&layout)).title(&task), "My upload fix");

    layout.panes[0].named = None;
    // Its earlier tab had a name.
    let mut again = task.clone();
    again.facets.insert(NAMED.into(), true.into());
    put(&book.state, &again);
    assert_eq!(better(&layout), None);

    let mission = missions::facet("one", Role::Worker);
    task.facets.insert(missions::FACET.into(), mission);
    put(&book.state, &task);
    assert_eq!(better(&layout), None);
}

// [sessions.chapters]
#[tokio::test]
async fn a_rex_label_seen_before_the_pane_connected_is_not_a_persons_choice() {
    use crate::state::rex_panes::{LABEL, given_labels};
    let book = Book::new();
    let mut task = in_block("a", "b1");
    task.title = "Upload photos".into();
    task.facets.insert(LABEL.into(), json!(given_labels(&task)));
    let id = book.talk(&mut task, 1);
    // Rex reported the opening before the session had its block ID. That snapshot
    // could not attribute the label to Vapor yet. No later layout change is due.
    let mut early = layout();
    early.panes[0].named = Some(task.title.clone());
    book.write(&id, 1, "Image queue", None);
    let title = chapter_title(&book.state, Some(&early), "a").expect("Vapor gave that label");
    let from = TitleFrom::Chapter {
        source: &title.source,
        first: title.first,
    };
    assert!(
        book.state
            .retitle_from("a", &title.old, title.new, Some(from))
            .await
    );
    let current = book.state.get_task("a").unwrap();
    assert_eq!(Panes::of(Some(&early)).title(&current), "Image queue");
    book.state.note_panes(Some(&early), &Layout::default());
    let closed = book.state.get_task("a").unwrap();
    assert_eq!(closed.title, "Image queue");
    assert!(!closed.facets.contains_key(NAMED));
}

#[tokio::test]
async fn a_title_that_changed_meanwhile_stays() {
    let state = daemon();
    put(&state, &task("a"));
    assert!(!state.retitle("a", "An older title", "New".into()).await);
    assert!(!state.retitle("gone", "a", "New".into()).await);
    assert_eq!(state.get_task("a").unwrap().title, "a");
    assert!(state.retitle("a", "a", "New".into()).await);
    let task = state.get_task("a").unwrap();
    assert_eq!((task.title.as_str(), task.updated_at_secs), ("New", 20));
}

// ---- The answer about summaries ----

#[tokio::test]
async fn a_no_to_summaries_is_an_answer_and_a_yes_has_a_daily_limit() {
    let state = daemon();
    assert_eq!(summary_choice(&state), Ok(None));
    assert_eq!(set_summaries(&state, false).await, Ok(HomeReply::Done));
    assert_eq!(summary_choice(&state), Ok(Some(false)));

    assert_eq!(set_summaries(&state, true).await, Ok(HomeReply::Done));
    assert_eq!(summary_choice(&state), Ok(Some(true)));
    let db = state.vapor_store().unwrap();
    let stored = db.auto_summary_status(&state.host_id().0, 0).unwrap();
    assert_eq!(stored.source, "all");
    assert_eq!(stored.daily_microfuel, u64::from(SUMMARY_FUEL) * 1_000_000);
}

#[tokio::test]
async fn a_second_yes_keeps_the_limits_a_person_chose() {
    let state = daemon();
    let db = state.vapor_store().unwrap();
    let host = &state.host_id().0;
    let own = db.set_auto_summary(host, "claude", 50, 5, 1).unwrap();
    assert_eq!(set_summaries(&state, true).await, Ok(HomeReply::Done));
    let now = db.auto_summary_status(host, 1).unwrap();
    assert_eq!(now.revision(), own.revision());
    assert_eq!(
        (now.source.as_str(), now.daily_microfuel),
        ("claude", 50_000_000)
    );
}

// [sessions.live] [sessions.search]
#[tokio::test]
async fn a_turn_review_changes_only_the_idle_prompt_and_never_creates_a_request() {
    use vapor_proto::home::TurnEnd;
    let book = Book::new();
    let state = &book.state;
    let mut row = task("one");
    row.session_id = Some(SessionId("one".into()));
    put(state, &row);
    let report = |activity, end: Option<TurnEnd>, at| {
        let event = PoolEvent::SessionStatus {
            session_id: SessionId("one".into()),
            activity,
            attention: None,
            detail: end.map(|end| end.label().into()),
        };
        state.hold_tasks().apply_pool_event(&event, at);
        let s = &open(state, None).1[0];
        assert!(state.get_task("one").unwrap().attention.is_none());
        (s.state, s.turn_end)
    };
    let (checking, input) = (Some(TurnEnd::Checking), Some(TurnEnd::Input));
    let idle = SessionActivity::Idle;
    assert_eq!(report(idle, checking, 30), (SessionState::Done, checking));
    assert_eq!(report(idle, input, 40), (SessionState::Done, input));
    assert_eq!(report(idle, None, 50), (SessionState::Done, None));
    assert_eq!(report(idle, checking, 60), (SessionState::Done, checking));
    assert_eq!(
        report(SessionActivity::Working, None, 70),
        (SessionState::Working, None)
    );
}

// [field.project]
#[tokio::test]
async fn field_links_a_file_to_one_chapter_and_never_follows_a_rewrite() {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use vapor_proto::field::ROUTE;

    let book = Book::new();
    let state = &book.state;
    state.set_local_token("person".into());
    let folder = book._dir.path().join("app");
    let other = book._dir.path().join("other/app");
    for path in [&folder, &other] {
        std::fs::create_dir_all(path.join(".git")).unwrap();
    }
    let mut writer = task("writer");
    writer.cwd = folder.display().to_string();
    writer.session_id = Some(SessionId("one".into()));
    writer.host_id = Some(state.host_id().clone());
    let talk = book.talk(&mut writer, 1);
    let (wrapper, agent) = state.tokens().issue("one", "report").unwrap().unwrap();
    let mut earlier = task("earlier");
    earlier.cwd = folder.display().to_string();
    earlier.state = TaskState::Exited;
    let before = book.talk(&mut earlier, 3);
    book.write_at(
        &before,
        1,
        90,
        "Change src/lexer.rs:42, skip src/lexer.rs.bak",
        None,
    );
    let mut elsewhere = task("elsewhere");
    elsewhere.cwd = other.display().to_string();
    let second = book.talk(&mut elsewhere, 2);
    book.write_at(&talk, 1, 101, "Server asks for a delay", None);
    book.write_at(&second, 1, 102, "Delay in another project", None);

    let app = crate::http::router(state.clone());
    let request = |who: &str, body: Value| {
        let req = Request::post(ROUTE)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {who}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let reply = app.clone().oneshot(req);
        async move {
            let r = reply.await.unwrap();
            let status = r.status();
            if matches!(status, StatusCode::OK | StatusCode::CONFLICT) {
                assert_eq!(r.headers()["content-type"], "application/json");
            }
            if status == StatusCode::OK {
                assert_eq!(r.headers()["cache-control"], "no-store");
            }
            let body = to_bytes(r.into_body(), 65536).await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&body).unwrap_or_default(),
            )
        }
    };
    let send = |who: &str, root: &Path, action: Value| {
        request(who, json!({"folder":root,"action":action}))
    };
    let read = json!({"read":{"words":"delay", "chapters":true, "since":101, "until":103}});
    assert_eq!(
        send("unknown", &folder, read.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&wrapper, &folder, read.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    // A session's request cannot name a second project, even one with the same folder name.
    let (status, seen) = send(&agent, &other, read.clone()).await;
    assert_eq!(status, StatusCode::OK, "{seen}");
    // [field.project] A session that changed directories must be able to tell
    // its board from another project's board, even on an empty read.
    let empty = json!({"read":{"topic":"no.notes"}});
    let (_, here) = send("person", &folder, empty.clone()).await;
    let (_, there) = send("person", &other, empty.clone()).await;
    assert_eq!(seen["project"]["source"], "session_start");
    assert_eq!(here["project"]["source"], "current_folder");
    let id = seen["project"]["id"].as_str().unwrap();
    assert_eq!(id.len(), 12);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(here["project"]["id"], id);
    assert_ne!(there["project"]["id"], id);
    let (_, unavailable) = send(&agent, &other.join("missing"), empty).await;
    assert_eq!(unavailable["project"], seen["project"]);
    assert!(!unavailable.to_string().contains(&writer.cwd));
    assert_eq!(seen["chapters"].as_array().unwrap().len(), 1);
    assert_eq!(seen["searched_chapters"], true);
    let filtered = json!({"read":{"words":"delay","chapters":true,"kind":"note"}});
    let (_, records) = send(&agent, &folder, filtered).await;
    assert!(records.get("searched_chapters").is_none());
    let chapter = &seen["chapters"][0];
    assert_eq!(chapter["session"], "writer");
    assert_eq!(chapter["number"], 1);
    assert!(!seen.to_string().contains(&writer.prompt));

    let (_, mention) = send(
        "person",
        &folder,
        json!({"read":{"file":"src/lexer.rs", "chapters":true}}),
    )
    .await;
    assert_eq!(mention["chapters"][0]["session"], "earlier");
    assert_eq!(mention["chapters"][0]["file_mention"], true);
    let (_, miss) = send(
        "person",
        &folder,
        json!({"read":{"file":"lexer.rs", "chapters":true}}),
    )
    .await;
    assert!(miss["chapters"].as_array().unwrap().is_empty());

    let note = json!({"write":{"kind":"note","topic":"retries","file":"src/parser.rs",
        "text":"Wait before trying again.","source":chapter["source"]}});
    // [field.project] Reads explain the session's starting project.
    // Writes refuse a different or missing project before changing either one.
    let reserve = json!({"reserve":{"topic":"retry","text":"Review parser",
        "files":["a","b"],"worker":"reader","key":"w1","source":chapter["source"]}});
    for wrong in [&other, &other.join("missing")] {
        for action in [note.clone(), reserve.clone()] {
            let (status, error) = send(&agent, wrong, action).await;
            assert_eq!(status, StatusCode::CONFLICT, "{error}");
            assert!(error["error"].as_str().unwrap().contains("project"));
        }
    }
    let inventory = json!({"status":{"notes":5}});
    for path in [&folder, &other] {
        let (_, board) = send("person", path, inventory.clone()).await;
        assert_eq!(board["entries"], json!([]));
    }
    let (status, written) = send(&agent, &folder, note.clone()).await;
    assert_eq!(status, StatusCode::OK, "{written}");
    assert_eq!(written["project"], seen["project"]);
    assert_eq!(written["entries"][0]["session"], "writer");
    assert_eq!(
        send("person", &other, note.clone()).await.0,
        StatusCode::CONFLICT
    );
    let file = json!({"read":{"file":"src/parser.rs","chapters":true}});
    let (_, board) = send("person", &folder, file.clone()).await;
    assert_eq!(board["chapters"][0], *chapter);
    assert_eq!(board["entries"], written["entries"]);
    let (_, unrelated) = send("person", &other, file.clone()).await;
    assert!(unrelated["entries"].as_array().unwrap().is_empty());
    assert!(unrelated["chapters"].as_array().unwrap().is_empty());
    let (_, hit) = send(
        "person",
        &folder,
        json!({"read":{"topic":"retries","words":"delay","chapters":true}}),
    )
    .await;
    assert_eq!(hit["chapters"][0], *chapter);
    assert!(hit["entries"].as_array().unwrap().is_empty());

    // The same conversation resumes in another session. An earlier conversation
    // moves this chapter down by one, until the earlier one is withdrawn.
    let mut resumed = task("resumed");
    resumed.cwd = writer.cwd.clone();
    resumed.updated_at_secs = 120;
    book.talk(&mut resumed, 1);
    lock(&state.home_kept().past).insert(resumed.id.clone(), vec![before.clone(), talk.clone()]);
    let topic = json!({"read":{"topic":"retries","chapters":true}});
    let (_, moved) = send("person", &folder, topic.clone()).await;
    assert_eq!(moved["chapters"][0]["source"], chapter["source"]);
    assert_eq!(moved["chapters"][0]["session"], "resumed");
    assert_eq!(moved["chapters"][0]["number"], 2);
    assert_eq!(moved["entries"][0]["session"], "writer");

    book.index
        .history_forget(&state.host_id().0, &before)
        .unwrap();
    let (_, renumbered) = send("person", &folder, topic).await;
    assert_eq!(renumbered["chapters"][0]["number"], 1);
    assert_eq!(renumbered["chapters"][0]["source"], chapter["source"]);

    // [field.project] Lose the reply while the chapter can be cited.
    assert_eq!(
        send(&agent, &folder, reserve.clone()).await.0,
        StatusCode::OK
    );
    let (status, conflict) = send("person", &folder, reserve.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["conflicts"][0]["kind"], "reserved");
    let n = &conflict["conflicts"][0]["id"];

    book.write_at(&talk, 2, 102, "Use a delay only on overload", None);
    let (_, changed) = send("person", &folder, file).await;
    assert_eq!(changed["entries"], written["entries"]);
    assert!(changed["chapters"].as_array().unwrap().is_empty());
    assert_eq!(
        send(&agent, &folder, note.clone()).await.0,
        StatusCode::CONFLICT
    );
    book.index
        .history_forget(&state.host_id().0, &talk)
        .unwrap();
    let (_, forgotten) = send(&agent, &folder, read.clone()).await;
    assert!(forgotten["chapters"].as_array().unwrap().is_empty());

    let mut forged = note;
    forged["write"]["session"] = json!("somebody");
    assert_eq!(
        send(&agent, &folder, forged).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (_, current) = send(&agent, &folder, inventory.clone()).await;
    let renew = json!({"renew":{"targets":[{"id":n,"revision":1}]}});
    assert_eq!(
        send(&agent, &other, renew.clone()).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(send(&agent, &folder, renew).await.0, StatusCode::OK);
    let late = json!({"done":n});
    let (status, conflict) = send(&agent, &folder, late).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["conflicts"][0]["kind"], "stale");
    let changes = json!({"status":{"notes":5,"after":current["status"]["cursor"]}});
    let (_, delta) = send(&agent, &folder, changes).await;
    assert_eq!(delta["entries"].as_array().unwrap().len(), 1);
    assert_eq!(delta["entries"][0]["revision"], 2);

    // [field.project] A retry can recover the original IDs and their current
    // revisions. A different request cannot use the withdrawn chapter.
    let (status, again) = send(&agent, &folder, reserve.clone()).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["replayed"], true);
    assert_eq!(again["entries"][0], delta["entries"][0]);
    assert_eq!(again["entries"][0]["worker"], "reader");
    assert_eq!(again["entries"][0]["session"], "writer");
    assert_eq!(again["entries"][1]["file"], "b");
    assert_eq!(again["entries"][1]["revision"], 1);
    let mut changed = reserve.clone();
    changed["reserve"]["files"] = json!(["free"]);
    assert_eq!(
        send(&agent, &folder, changed.clone()).await.0,
        StatusCode::CONFLICT
    );
    changed["reserve"]["key"] = json!("w2");
    let (status, error) = send(&agent, &folder, changed).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(error["error"].as_str().unwrap().contains("chapter"));
    // [field.project] A second session sees the same note in two views.
    // Its retry gets the file only after the original writer releases it.
    let mut reader = task("field-reader");
    reader.cwd = writer.cwd.clone();
    reader.session_id = Some(SessionId("two".into()));
    reader.host_id = writer.host_id.clone();
    book.talk(&mut reader, 4);
    let (_, peer) = state.tokens().issue("two", "report").unwrap().unwrap();
    assert_eq!(send(&peer, &folder, reserve).await.0, StatusCode::CONFLICT);
    for action in [
        json!({"status":{"notes":5}}),
        json!({"read":{"file":"src/parser.rs"}}),
    ] {
        let (status, board) = send(&peer, &folder, action).await;
        assert_eq!(status, StatusCode::OK, "{board}");
        assert!(
            board["entries"]
                .as_array()
                .unwrap()
                .contains(&written["entries"][0])
        );
    }
    let take = json!({"reserve":{"topic":"peer","text":"Review the change.","files":["a"]}});
    assert_eq!(
        send(&peer, &folder, take.clone()).await.0,
        StatusCode::CONFLICT
    );
    let finish = json!({"finish":{"targets":[{"id":n,"revision":2}]}});
    assert_eq!(send(&agent, &folder, finish).await.0, StatusCode::OK);
    assert_eq!(send(&peer, &folder, take).await.0, StatusCode::OK);
    let report = json!({"stats":{"days":1}});
    let (status, metrics) = send(&agent, &folder, report.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let (status, uncounted) = request(
        &agent,
        json!({"folder":folder,"action":inventory,"skip_stats":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!uncounted["entries"].as_array().unwrap().is_empty());
    let (status, after) = request(
        &agent,
        json!({"folder":folder,"action":report,"skip_stats":true}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after["stats"]["recording"], false);
    assert_eq!(after["stats"]["total"], metrics["stats"]["total"]);
    if metrics["stats"]["recording"] == true {
        assert_eq!(metrics["stats"]["total"]["files_renewed"], 1);
        assert_eq!(metrics["stats"]["total"]["replays"], 1);
        // [field.project] Count the compact JSON body, including the project
        // label, cursor, and the explanation sent alongside a stale release.
        for (operation, reply) in [("changes", &delta), ("done", &conflict)] {
            let row = metrics["stats"]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["caller"] == "session" && row["operation"] == operation)
                .unwrap();
            assert_eq!(row["calls"], 1);
            assert_eq!(
                row["response_bytes"],
                serde_json::to_vec(reply).unwrap().len()
            );
        }
        let total = &metrics["stats"]["total"];
        assert_eq!(total["repeat_peer_notes_30m"], 1);
        assert_eq!(total["files_after_peer_conflict_1h"], 1);
        assert_eq!(total["observed_handoffs"], 1);
        assert!(total["active_sessions_sum_60s"].as_u64() > total["activity_samples"].as_u64());
        assert!(!metrics["stats"].to_string().contains("field-reader"));
    }
    writer.state = TaskState::Exited;
    put(state, &writer);
    assert_eq!(send(&agent, &folder, read).await.0, StatusCode::FORBIDDEN);
}

// [field.project]
#[test]
fn field_uses_the_same_visible_conversations_as_session_search() {
    let book = Book::new();
    let mut older = task("previous");
    older.state = TaskState::Exited;
    let talk = book.talk(&mut older, 1);
    book.write(&talk, 1, "Upload failed", None);
    book.talk(&mut task("resumed"), 1);
    let mut worker = task("worker");
    worker.state = TaskState::Exited;
    worker
        .facets
        .insert(missions::FACET.into(), missions::facet("one", Role::Worker));
    let hidden = book.talk(&mut worker, 2);
    book.write(&hidden, 1, "Upload in a mission", None);

    let mut result = Vec::new();
    project_chapters(&book.state, None, |_| true, |(_, c)| result.push(c.session));
    assert_eq!(result, ["resumed"]);
    assert_eq!(search(&book.state, "Upload").0.len(), 1);
}

// [sessions.chapters]
#[test]
fn session_detail_omits_the_missing_first_summary() {
    let turn = DigestTurn {
        turn: 1,
        exchange_id: "e_000000000000000000000001".into(),
        source_revision: "1".repeat(64),
        revision: 1,
        previous_revision: 0,
        starts_chapter: true,
        started_at_secs: 1,
        short_turn: vapor_proto::chapters::INTERRUPTED_TURN.into(),
        chapter_title: Some("Summary unavailable".into()),
        chapter_so_far: "The first turn has no generated summary.".into(),
    };
    let story = Story(vec![Arc::new(Lane::of("conversation", vec![turn]))]);
    assert_eq!(story.newest(), "");
    assert_eq!(story.numbered("s").count(), 0);
    assert!(story.find(&Query::new("unavailable"), "Session").is_none());
}

// [screen.person-only]
#[tokio::test]
async fn views_belong_to_one_session_or_its_mission_chat_and_only_the_person_can_accept() {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use vapor_proto::{
        home::{ACT, Role},
        views::ROUTE,
    };

    let book = Book::new();
    let state = &book.state;
    state.set_local_token("person".into());
    let db = state.vapor_store().unwrap();
    let (mission, _) = db
        .create_mission(
            &vapor_store::missions::NewMission {
                key: "move".into(),
                title: "Move the guide".into(),
                brief: "Move the guide to the new folder.".into(),
                folder: "/work/api".into(),
                by: missions::Author::Person,
                auto_stop: None,
            },
            1,
        )
        .unwrap();
    for (id, role) in [("writer", Role::Chat), ("reader", Role::Worker)] {
        let mut writer = task(id);
        writer.session_id = Some(SessionId(id.into()));
        writer.host_id = Some(state.host_id().clone());
        writer
            .facets
            .insert(missions::FACET.into(), missions::facet(&mission.id, role));
        put(state, &writer);
    }
    state.persist_tasks().await.unwrap();
    let (wrapper, agent) = state.tokens().issue("writer", "report").unwrap().unwrap();
    let (_, worker) = state.tokens().issue("reader", "report2").unwrap().unwrap();
    let app = crate::http::router(state.clone());
    let send = |who: &str, path: &str, body: Value| {
        let req = Request::post(path)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {who}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let reply = app.clone().oneshot(req);
        async move {
            let r = reply.await.unwrap();
            let status = r.status();
            let bytes = to_bytes(r.into_body(), 65536).await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        }
    };
    let mut propose = json!({"mission":false,"submit":{"base":0,"publish":false,"document":{
    "version":1,"title":"Guide","layout":"choices","result":"Build 2","rows":[
        {"id":"logo","label":"Move logo","note":"Read the new path"}
    ]}}});
    for (who, code) in [
        ("unknown", StatusCode::UNAUTHORIZED),
        (&wrapper, StatusCode::FORBIDDEN),
    ] {
        assert_eq!(send(who, ROUTE, propose.clone()).await.0, code);
    }
    let (code, result) = send(&agent, ROUTE, propose.clone()).await;
    assert_eq!(code, StatusCode::OK, "{result}");
    assert_eq!(result["subject"]["session"], "writer");
    assert_eq!(result["revision"], 1);
    assert_eq!(result["proposed"], true);
    assert!(!result.to_string().contains("logo"));
    let mut other = propose.clone();
    other["subject"] = json!({"session":"writer"});
    assert_eq!(send(&worker, ROUTE, other).await.0, StatusCode::FORBIDDEN);
    let accept = json!({"do":"view","subject":{"session":"writer"},"edit":[1,"accept"]});
    assert_eq!(
        send(&agent, ACT, accept.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let (code, reply) = send("person", ACT, accept.clone()).await;
    assert_eq!(code, StatusCode::OK, "{reply}");
    assert_eq!(reply["item"]["active"]["document"]["title"], "Guide");
    assert_eq!(send("person", ACT, accept).await.1["result"], "refused");
    propose["mission"] = true.into();
    assert_eq!(
        send(&worker, ROUTE, propose.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    let (code, result) = send(&agent, ROUTE, propose.clone()).await;
    assert_eq!(code, StatusCode::OK, "{result}");
    assert_eq!(result["subject"]["mission"], mission.id);
    let cards = db.view_cards().unwrap();
    assert_eq!(cards.len(), 2);
    assert!(cards.iter().all(|c| c.rows[0].note.is_empty()));
    propose["mission"] = false.into();
    propose["submit"]["base"] = 2.into();
    propose["submit"]["publish"] = true.into();
    propose["submit"]["document"]["rows"][0]["note"] = "Hello\u{1b}".into();
    assert_eq!(
        send(&agent, ROUTE, propose.clone()).await.0,
        StatusCode::BAD_REQUEST
    );
    propose["submit"]["document"]["rows"][0]["note"] = "Updated path".into();
    assert_eq!(send(&agent, ROUTE, propose).await.1["revision"], 3);

    // The selected conversation can expose its accepted results. Mission
    // membership by itself never adds a second panel to a worker's snapshot.
    let phone = |id: &str| crate::home::snapshot::attached(state, id, 7);
    assert_eq!(
        phone("writer").unwrap()["panels"].as_array().unwrap().len(),
        1
    );
    let accept = json!({"do":"view","subject":{"mission":mission.id},"edit":[1,"accept"]});
    assert_eq!(send("person", ACT, accept).await.0, StatusCode::OK);
    let board = phone("writer").unwrap();
    let panels = board["panels"].as_array().unwrap();
    assert_eq!(panels.len(), 2);
    assert_eq!(panels[0]["scope"], "session");
    assert_eq!(panels[1]["scope"], "mission");
    assert!(phone("reader").is_none());
    db.set_mission(
        &state.host_id().0,
        &mission.id,
        vapor_proto::home::MissionAct::Archive,
        9,
    )
    .unwrap();
    let after = phone("writer").unwrap();
    assert_eq!(after["panels"], json!([panels[0]]));
}

// [sessions.chapters]
#[tokio::test]
async fn session_column_reports_the_main_checkout_and_the_sessions_own_pull_request() {
    let state = daemon();
    let folder = tempfile::tempdir().unwrap();
    let main = folder.path().join("orchard");
    let tree = folder.path().join("issue-47");
    let git = main.join(".git/worktrees/issue-47");
    let nested = tree.join("src");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(tree.join(".git"), format!("gitdir: {}\n", git.display())).unwrap();
    std::fs::write(git.join("gitdir"), format!("{}/.git\n", tree.display())).unwrap();
    std::fs::write(git.join("commondir"), "../..\n").unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/topic\n").unwrap();
    let mut row = task("a");
    row.cwd = nested.to_str().unwrap().to_owned();
    put(&state, &row);
    let mut changes = state.home_signal().subscribe();
    let shown = || serde_json::to_value(open(&state, None).1.remove(0)).unwrap();
    let _ = shown();
    changes.changed().await.unwrap();
    assert_eq!(shown()["repository"], "orchard");
    assert_eq!(shown()["branch"], "topic");
    for (repo, badge) in [("owner/api", "api"), ("../../other", "orchard")] {
        row.facets.insert(
            vapor_proto::LANDING_FACET.into(),
            serde_json::json!({"repo":repo}),
        );
        put(&state, &row);
        assert_eq!(shown()["repository"], badge);
        assert_eq!(
            shown()["branch"].as_str(),
            (badge == "orchard").then_some("topic")
        );
        assert_eq!(shown()["folder"], row.cwd);
    }
}

fn watch_two_pull_requests(state: &DaemonState) {
    let db = state.vapor_store().unwrap();
    for (id, pr, detail) in [("first", 7, ""), ("second", 8, "held by the hold label")] {
        let mut watch = vapor_core::landing::LandingState::new("demo/client", pr, id, false, 20);
        watch.detail = detail.to_owned();
        db.landing_register(
            &vapor_store::landings::NewLanding {
                id,
                host: &state.host_id().0,
                repo: "demo/client",
                pr,
                url: id,
                merge: false,
                merge_method: "squash",
                upgrade_merge: false,
                preserve_merge: false,
                phase: "checking",
                state_json: &serde_json::to_string(&watch).unwrap(),
                session: Some(("watcher", None)),
            },
            20,
        )
        .unwrap();
    }
}

// [sessions.live] [sessions.rex-untouched] [sessions.open]
#[test]
fn a_watch_changes_the_list_priority_without_moving_rex_tabs_or_reusing_their_titles() {
    use vapor_proto::home::TurnEnd;
    let state = daemon();
    let mut layout = layout();
    layout.panes[1].group = "api".into();
    layout.panes[1].order = 1;
    let mut watcher = in_block("watcher", "b1");
    watcher.state = TaskState::Idle;
    let mut idle = in_block("zulu", "b3");
    idle.state = TaskState::Idle;
    put(&state, &watcher);
    put(&state, &idle);
    let listed = |layout: &Layout| {
        let mut rows = open(&state, Some(layout)).1;
        rows.sort_by(|a, b| a.list_key().cmp(&b.list_key()));
        rows
    };
    assert_eq!(listed(&layout)[0].id, "watcher");
    watch_two_pull_requests(&state);
    let rows = listed(&layout);
    assert_eq!(rows[0].id, "zulu");
    assert!(matches!(rows[0].place, Place::Rex { order: 1, .. }));
    assert_eq!(rows[1].id, "watcher");
    assert!(matches!(rows[1].place, Place::Rex { order: 0, .. }));

    // A live pane can have the same block ID as a finished session.
    let mut done = in_block("earlier", "b3");
    done.state = TaskState::Exited;
    crate::home::finish::mark(&mut done, 20, [1; 32]);
    put(&state, &done);
    layout.panes[1].named = Some("[live] Other task".into());
    let rows = listed(&layout);
    assert!(rows[0].finished());
    assert_eq!(rows[0].id, "earlier");
    assert_eq!(rows[0].title, "earlier");
    assert_eq!(rows[1].title, "[live] Other task");

    // Archive keeps the close. A client exit alone can leave its tab visible.
    let panes = Panes::of(Some(&layout));
    done.facets.remove(crate::home::finish::FACET);
    assert_eq!(panes.title(&done), "earlier");
    done.facets.remove(actions::ENDED);
    assert_eq!(panes.title(&done), "[live] Other task");

    watcher.headline = TurnEnd::Input.label().into();
    put(&state, &watcher);
    let rows = listed(&layout);
    assert!(
        rows.iter()
            .all(|row| row.turn_end != Some(TurnEnd::Landing))
    );
}

// [sessions.live]
#[test]
fn a_landing_names_each_watch_and_yields_to_the_person() {
    use vapor_proto::home::TurnEnd;
    let state = daemon();
    let mut owner = task("watcher");
    owner.state = TaskState::Idle;
    put(&state, &owner);
    watch_two_pull_requests(&state);
    let db = state.vapor_store().unwrap();
    let row = || open(&state, None).1.remove(0);
    let view = row();
    assert_eq!(view.turn_end, Some(TurnEnd::Landing));
    assert!(
        view.summary.contains("demo/client#7") && view.summary.contains("#8 held"),
        "{}",
        view.summary
    );
    assert!(!view.finished());
    owner.headline = TurnEnd::Input.label().into();
    put(&state, &owner);
    assert_eq!(row().turn_end, Some(TurnEnd::Input));
    owner.state = TaskState::Working;
    put(&state, &owner);
    assert_eq!(row().turn_end, None);
    owner.state = TaskState::Idle;
    owner.headline.clear();
    put(&state, &owner);
    // The last recipient owns a pending withdrawal until the forge confirms it.
    db.landing_leave("first", "watcher", 21).unwrap();
    assert!(row().summary.contains("#7 cancelling"));
    let settle = |id, phase, at| {
        let saved = vapor_store::landings::LandingSave {
            id,
            phase,
            head_sha: None,
            merge_sha: None,
            state_json: "{}",
            next_poll: None,
        };
        assert!(db.landing_save(&saved, at).unwrap());
    };
    settle("first", "abandoned", 22);
    assert!(!row().summary.contains("#7"));
    assert!(row().summary.contains("#8 held"));
    settle("second", "merged", 23);
    assert_eq!(row().turn_end, None);
}
