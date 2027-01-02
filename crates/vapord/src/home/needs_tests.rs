// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::http::Peer;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::StatusCode;
use tower::ServiceExt;
use vapor_events::Trust;
use vapor_notify::menu::{self, Menu, Report, Took};
use vapor_notify::{Origin, Urgency};
use vapor_proto::home::{ACT, Client, HomeRequest, Role};
use vapor_proto::missions::Author;
use vapor_proto::{
    AccountId, AdoptSessionRequest, AttentionKind, PoolEvent, ProviderKind, SessionActivity,
    SessionId, TaskAttention,
};
use vapor_store::missions::NewMission;
use vapor_store::notifications::{Write, fresh_id};

pub(super) const INSTANCE: &str = "0123456789abcdef0123456789abcdef";
/// The parent of everything, which no session started.
pub(super) const OUTSIDE: Peer = Peer::Process(1);

pub(super) fn state() -> DaemonState {
    let state = DaemonState::new(Default::default(), None, None);
    state.set_local_token("person".into());
    state
}

/// This process.
pub(super) fn wrapper() -> Peer {
    Peer::Process(std::process::id())
}

/// Adds a session that this process wraps. Returns its record's ID.
async fn session(state: &DaemonState, name: &str) -> String {
    wrapped(state, name, std::process::id()).await
}

async fn wrapped(state: &DaemonState, name: &str, wrapper: u32) -> String {
    wrapped_on(state, name, wrapper, "codex:work").await
}

async fn wrapped_on(state: &DaemonState, name: &str, wrapper: u32, login: &str) -> String {
    let task = state.adopt_session(AdoptSessionRequest {
        pid: wrapper,
        host_id: Some(state.host_id().clone()),
        session_id: SessionId(name.into()),
        account_id: AccountId(login.into()),
        provider: ProviderKind::Codex,
        cwd: "/w".into(),
        rex_session: None,
        rex_block: None,
        native_session_id: None,
    });
    task.await.unwrap().id
}

/// What a wrapper of any release reports about the prompt on its screen.
fn prompts(state: &DaemonState, session: &str, words: Option<&str>) {
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId(session.into()),
        activity: match words {
            Some(_) => SessionActivity::NeedsYou,
            None => SessionActivity::Working,
        },
        attention: words.map(|words| TaskAttention {
            kind: AttentionKind::Permission,
            message: words.into(),
            since_secs: 1,
        }),
        detail: None,
    });
}

/// What a program declares with `vapor ask`.
pub(super) fn content(title: &str, session: Option<&str>, request: &str) -> Content {
    Content {
        need: Asks::Question,
        origin: Origin {
            how: How::Declared,
            signal: "agent".into(),
        },
        urgency: Urgency::Active,
        title: title.into(),
        body: None,
        detail: None,
        request: Some(serde_json::from_str(request).unwrap()),
        group: None,
        refs: Refs {
            session: session.map(str::to_owned),
            ..Refs::default()
        },
    }
}

/// Opens a record as `vapor ask` does.
pub(super) fn ask(
    state: &DaemonState,
    title: &str,
    session: Option<&str>,
    at: u64,
    request: &str,
) -> String {
    open(state, content(title, session, request), at)
}

pub(super) fn open(state: &DaemonState, content: Content, at: u64) -> String {
    let id = fresh_id().unwrap();
    let w = Write {
        host: &state.host_id().0,
        request_id: None,
        writer: "user",
        trust: Trust::Internal,
        now: Timestamp::from_millis(at),
    };
    let db = state.vapor_store().unwrap();
    let key = content.title.replace(' ', "-");
    db.open_notification(w, &id, &key, content)
        .unwrap()
        .unwrap();
    id
}

pub(super) const TEXT: &str = r#"{"answer": {"kind": "text"}, "answer_path": "mailbox",
    "actions": [{"id": "reply", "label": "Reply"}, {"id": "dismiss", "label": "Dismiss"}]}"#;
pub(super) const CHOICE: &str = r#"{"answer": {"kind": "choice", "options": ["Redis", "Postgres"]},
    "answer_path": "mailbox",
    "actions": [{"id": "choose", "label": "Choose"}, {"id": "dismiss", "label": "Dismiss"}]}"#;

pub(super) async fn post(
    state: &DaemonState,
    peer: Peer,
    token: &str,
    path: &str,
    body: &impl serde::Serialize,
) -> (StatusCode, Vec<u8>) {
    let mut request = axum::http::Request::post(path)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let app = crate::http::router(state.clone());
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, body.to_vec())
}

fn shows(menu: Option<(u64, &str)>, took: Option<(u64, bool)>) -> Report {
    Report {
        session_id: "s1".into(),
        instance: INSTANCE.into(),
        menu: menu.map(|(id, text)| Menu {
            id,
            text: text.into(),
            detail: Some("The release needs it.".into()),
            ..Menu::default()
        }),
        took: took.map(|(id, pressed)| Took { id, pressed }),
    }
}

/// Waits until the feed would show what `done` looks for.
pub(super) async fn until(state: &DaemonState, done: impl Fn(&[Need]) -> bool) -> Vec<Need> {
    let mut wake = state.home_signal().subscribe();
    loop {
        wake.borrow_and_update();
        let needs = read(state);
        if done(&needs) {
            return needs;
        }
        wake.changed().await.unwrap();
    }
}

fn labels(reply: &wire::Reply) -> Vec<&str> {
    match reply {
        wire::Reply::One { answers } | wire::Reply::Several { answers } => {
            answers.iter().map(|answer| answer.label.as_str()).collect()
        }
        wire::Reply::Text | wire::Reply::Pane => Vec::new(),
    }
}

// [queue.unsure] The session and its prompt can appear on separate screens.
#[tokio::test]
async fn session_summary_does_not_turn_a_dialog_into_a_question() {
    let state = state();
    session(&state, "s1").await;
    use vapor_proto::{CLIENT_CHOICES, CLIENT_DIALOG, CLIENT_QUESTION};
    for (message, hint) in [
        ("Open the session to review the choices.", CLIENT_CHOICES),
        ("Waiting for your answer", CLIENT_DIALOG),
        ("A question is waiting for you.", CLIENT_QUESTION),
        ("Check the session for a request", CLIENT_DIALOG),
        ("dialog open", CLIENT_DIALOG),
        (" Dialog Open ", CLIENT_DIALOG),
        ("input needed", CLIENT_QUESTION),
        ("permission prompt", CLIENT_CHOICES),
        (CLIENT_DIALOG, CLIENT_DIALOG),
        (CLIENT_QUESTION, CLIENT_QUESTION),
    ] {
        for kind in [AttentionKind::Permission, AttentionKind::Question] {
            client_prompt(&state, "s1", kind, message, 1);
            let home = crate::home::read(&state);
            let prompt = &home.needs[0];
            assert_eq!(prompt.kind, NeedKind::CheckSession);
            assert_eq!(prompt.reply, wire::Reply::Pane);
            assert_eq!(
                prompt.text,
                if kind == AttentionKind::Permission && hint == CLIENT_QUESTION {
                    CLIENT_DIALOG
                } else {
                    hint
                }
            );
            assert_eq!(home.sessions[0].summary, "");
            prompts(&state, "s1", None);
            let resumed = crate::home::read(&state);
            assert!(resumed.needs.is_empty());
            assert_eq!(resumed.sessions[0].summary, "");
        }
    }
}

// [queue.changed] A working report can omit the next activity.
#[tokio::test]
async fn session_summary_drops_the_previous_prompt_when_work_resumes() {
    let state = state();
    session(&state, "s1").await;
    prompts(&state, "s1", Some("Approve the build?"));
    assert_eq!(
        crate::home::read(&state).sessions[0].summary,
        "Approve the build?"
    );
    prompts(&state, "s1", None);
    let resumed = crate::home::read(&state);
    assert!(resumed.needs.is_empty());
    assert_eq!(resumed.sessions[0].summary, "");
}

// [queue.unsure] A wrapper can go away instead of renewing its permission menu.
#[tokio::test(start_paused = true)]
async fn an_expired_permission_menu_leaves_only_the_session_prompt() {
    let state = state();
    session(&state, "s1").await;
    let (token, _) = state.tokens().issue("s1", "report").unwrap().unwrap();
    prompts(&state, "s1", Some(vapor_proto::CLIENT_CHOICES));
    let generic = read(&state);
    let menu = shows(Some((1, "Run cargo test")), None);
    let (status, reply) = post(&state, wrapper(), &token, menu::PATH, &menu).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        serde_json::from_slice::<menu::Reply>(&reply)
            .unwrap()
            .answer
            .is_none()
    );
    assert_eq!(read(&state), generic);
}

// [queue.changed] Both Mac and Rex identify alerts by request and version.
#[tokio::test]
async fn a_permission_keeps_one_version_across_poll_renewals() {
    let state = state();
    session(&state, "s1").await;
    session(&state, "s2").await;
    let (token, _) = state.tokens().issue("s1", "report").unwrap().unwrap();
    let (other, _) = state.tokens().issue("s2", "report").unwrap().unwrap();
    prompts(&state, "s1", Some("Waiting for you to approve a command"));
    let mut previous = None;
    for (id, text) in [
        (1, "Run cargo test"),
        (1, "Run cargo test"),
        (2, "Run cargo build"),
    ] {
        let report = shows(Some((id, text)), None);
        let mut poll = Box::pin(post(&state, wrapper(), &token, menu::PATH, &report));
        let live = tokio::select! {
            _ = &mut poll => panic!("the menu ended before an answer"),
            items = until(&state, |ns| ns[0].reply != wire::Reply::Pane) => items,
        }
        .remove(0);
        assert_eq!(live.kind, NeedKind::Permission);
        if let Some(before) = previous {
            assert_eq!(live.seen == before, id == 1);
        }
        drop(poll);
        // A different wrapper can report before this one renews.
        let mut empty = shows(None, None);
        empty.session_id = "s2".into();
        assert_eq!(
            post(&state, wrapper(), &other, menu::PATH, &empty).await.0,
            StatusCode::OK
        );
        let away = read(&state).remove(0);
        assert_eq!(away.seen, live.seen);
        assert_eq!(away.id, live.id);
        assert!(away.seen.starts_with("permission-"));
        assert_eq!(away.kind, NeedKind::CheckSession);
        assert_eq!(away.reply, wire::Reply::Pane);
        assert_eq!(away.text, vapor_proto::CLIENT_DIALOG);
        assert!(away.detail.is_none());
        previous = Some(live.seen);
    }
    prompts(&state, "s1", None);
    prompts(&state, "s1", Some("Waiting for you to approve a command"));
    let next = read(&state).remove(0);
    assert_eq!(next.kind, NeedKind::Permission);
    assert!(!next.seen.starts_with("permission-"));
}

#[tokio::test]
async fn a_prompt_gets_its_answer_through_its_own_wrapper() {
    let state = state();
    let id = session(&state, "s1").await;
    let (token, _) = state.tokens().issue("s1", "report").unwrap().unwrap();
    prompts(&state, "s1", Some("git push needs approval"));

    // A wrapper from an earlier release says no more than this.
    let need = read(&state).remove(0);
    assert_eq!(need.reply, wire::Reply::Pane);
    assert_eq!(need.text, "git push needs approval");
    assert_eq!(need.session.as_deref(), Some(id.as_str()));
    let (need, seen) = (need.id, need.seen);
    let blind = answer(&state, need.clone(), seen, Given::One(ALLOW.into())).await;
    assert_eq!(blind.unwrap_err().0, Refusal::Changed);

    // [queue.unsure] Some wrappers use a permission report for any menu.
    prompts(&state, "s1", Some(vapor_proto::CLIENT_CHOICES));
    let generic = read(&state).remove(0);
    assert_eq!(generic.kind, NeedKind::CheckSession);
    assert_eq!(generic.reply, wire::Reply::Pane);
    assert_eq!(generic.text, vapor_proto::CLIENT_CHOICES);

    let shown = shows(Some((1, "Run git push")), None);
    // An older wrapper ignores an expiry field. Leave its menu in the pane.
    let (status, _) = post(&state, wrapper(), &token, "/v2/permission-menu", &shown).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(read(&state)[0].reply, wire::Reply::Pane);
    // [queue.unsure] The terminal can keep the menu open after the call drops.
    let mut first = Box::pin(post(&state, wrapper(), &token, menu::PATH, &shown));
    let old = tokio::select! {
        _ = &mut first => panic!("the menu ended before an answer"),
        items = until(&state, |ns| ns[0].reply != wire::Reply::Pane) => items,
    };
    let wake = state.home_signal().subscribe();
    drop(first);
    assert_eq!(
        read(&state),
        [Need {
            seen: old[0].seen.clone(),
            ..generic
        }]
    );
    assert!(wake.has_changed().unwrap());
    let stale = answer(
        &state,
        old[0].id.clone(),
        old[0].seen.clone(),
        Given::One(ALLOW.into()),
    );
    assert_eq!(stale.await, Err(No::new(Refusal::Changed, CHANGED)));

    // The wrapper reports the same menu again.
    let held = post(&state, wrapper(), &token, menu::PATH, &shown);
    let person = async {
        let mut needs = until(&state, |needs| needs[0].reply != wire::Reply::Pane).await;
        let asked = needs.remove(0);
        assert_eq!(asked.kind, NeedKind::Permission);
        assert_eq!(asked.text, "Run git push");
        assert_eq!(asked.detail.as_deref(), Some("The release needs it."));
        assert_eq!(labels(&asked.reply), ["Allow once", "Reject"]);
        answer(&state, asked.id, asked.seen, Given::One(REJECT.into())).await
    };
    let wrapper = async {
        let (status, reply) = held.await;
        assert_eq!(status, StatusCode::OK);
        let reply: menu::Reply = serde_json::from_slice(&reply).unwrap();
        let reject = reply.answer.unwrap();
        assert_eq!((reject.id, reject.allow), (1, false));
        let done = shows(None, Some((1, true)));
        post(&state, wrapper(), &token, menu::PATH, &done).await
    };
    let (said, _) = tokio::join!(person, wrapper);
    assert_eq!(said, Ok(HomeReply::Done));

    // The session has yet to report that it works again, and nothing is left to answer.
    assert_eq!(read(&state), []);
    prompts(&state, "s1", None);
    let late = answer(&state, need, "1".into(), Given::One(ALLOW.into())).await;
    let gone = No::new(Refusal::Gone, "That prompt ended.");
    assert_eq!(late, Err(gone));
}

// [approvals.judge]
#[tokio::test]
async fn a_request_says_why_vapor_left_it_to_the_person() {
    let home = tempfile::tempdir().unwrap();
    let state = state().with_home_dir(home.path().to_path_buf());
    session(&state, "s1").await;
    let (token, _) = state.tokens().issue("s1", "report").unwrap().unwrap();
    let (stranger, _) = state.tokens().issue("s2", "report").unwrap().unwrap();
    prompts(&state, "s1", Some("rm needs approval"));

    let menu = |id, text: &'static str| {
        let (state, token) = (state.clone(), token.clone());
        let shown = shows(Some((id, text)), None);
        tokio::spawn(async move { post(&state, wrapper(), &token, menu::PATH, &shown).await })
    };
    let hook = async |token: &str| {
        let asked = vapor_proto::ApproveHookRequest {
            // For Claude Code the daemon would wait for a wrapper, which this session lacks.
            provider: ProviderKind::Antigravity,
            tool_name: "Bash".into(),
            kind: "command".into(),
            summary: "rm -rf ~/Documents".into(),
            cwd: Some("/w".into()),
            reason: None,
            user_input: None,
        };
        let path = "/v1/sessions/s1/approve-hook";
        post(&state, wrapper(), token, path, &asked).await.0
    };
    let why = |needs: &[Need]| (needs[0].held.clone(), needs[0].care);
    let deletes = (
        Some("It deletes files outside the working folder.".to_owned()),
        true,
    );
    let shows_menu = |text: &'static str| move |needs: &[Need]| needs[0].text == text;

    // The client can draw its menu before its hook has the answer.
    let first = menu(1, "Run rm -rf ~/Documents");
    let needs = until(&state, shows_menu("Run rm -rf ~/Documents")).await;
    assert_eq!(why(&needs), (None, false));
    let seen = needs[0].seen.clone();
    assert_eq!(hook(&stranger).await, StatusCode::FORBIDDEN);
    assert_eq!(why(&read(&state)), (None, false));
    assert_eq!(hook(&token).await, StatusCode::OK);
    let needs = until(&state, |needs| needs[0].held.is_some()).await;
    assert_eq!(why(&needs), deletes);
    assert_eq!(needs[0].seen, seen, "the person can answer what they saw");

    // The words belong to that one request, also when it comes back.
    let second = menu(2, "Run ls ~/Documents");
    let needs = until(&state, shows_menu("Run ls ~/Documents")).await;
    assert_eq!(why(&needs), (None, false));
    // [queue.changed] Finishing the older call must leave its replacement alone.
    assert_eq!(first.await.unwrap().0, StatusCode::OK);
    assert_eq!(read(&state), needs);
    let third = menu(3, "rm -rf\n  ~/Documents");
    let needs = until(&state, shows_menu("rm -rf\n  ~/Documents")).await;
    assert_eq!(why(&needs), deletes);

    // Without a review there is nothing to say.
    let settings = home.path().join(".config/vapor");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(settings.join("approvals.json"), r#"{"mode": "off"}"#).unwrap();
    assert_eq!(hook(&token).await, StatusCode::OK);
    until(&state, |needs| why(needs) == (None, false)).await;
    for report in [second, third] {
        report.abort();
    }
}

// [missions.turn]
#[tokio::test]
async fn only_confirmed_permission_choices_reach_the_mission_log() {
    use vapor_proto::missions::{EntryKind, FACET, facet};

    let state = state();
    let db = state.vapor_store().unwrap();
    let new = NewMission {
        key: "release".into(),
        title: "Ship".into(),
        brief: "Check both builds.".into(),
        folder: "/w".into(),
        by: Author::Person,
        auto_stop: None,
    };
    let (mission, _) = db.create_mission(&new, 1).unwrap();
    let id = session(&state, "s1").await;
    state
        .change_session(&id, |task| {
            task.facets
                .insert(FACET.into(), facet(&mission.id, Role::Worker));
        })
        .await;
    let (token, _) = state.tokens().issue("s1", "report").unwrap().unwrap();
    prompts(&state, "s1", Some("A permission request"));
    for (number, choice, pressed) in [(1, ALLOW, false), (2, ALLOW, true), (3, REJECT, true)] {
        let shown = shows(Some((number, "Private command")), None);
        let person = async {
            let mut needs = until(&state, |needs| {
                needs.first().is_some_and(|n| n.reply != wire::Reply::Pane)
            })
            .await;
            let asked = needs.remove(0);
            answer(&state, asked.id, asked.seen, Given::One(choice.into())).await
        };
        let client = async {
            let (_, reply) = post(&state, wrapper(), &token, menu::PATH, &shown).await;
            let reply: menu::Reply = serde_json::from_slice(&reply).unwrap();
            assert_eq!(reply.answer.unwrap().allow, choice == ALLOW);
            let done = shows(None, Some((number, pressed)));
            // Retrying a report after a lost reply must leave only one decision.
            for _ in 0..2 {
                let (status, _) = post(&state, wrapper(), &token, menu::PATH, &done).await;
                assert_eq!(status, StatusCode::OK);
            }
        };
        let (result, ()) = tokio::join!(person, client);
        assert_eq!(result.is_ok(), pressed);
        let log = db.mission_log(&mission.id, 10).unwrap();
        assert_eq!(log.len(), number as usize);
        if pressed {
            let decision = log.last().unwrap();
            assert_eq!(decision.author, Author::Person);
            assert_eq!(decision.kind, EntryKind::Decision);
            assert_eq!(decision.session.as_deref(), Some(id.as_str()));
            assert!(decision.text.contains(if choice == ALLOW {
                "allowed"
            } else {
                "rejected"
            }));
            assert!(!decision.text.contains("Private command"));
            assert!(!decision.text.contains("The release needs it."));
        }
    }
}

// Enter can meet a session that closes in the same moment.
#[tokio::test]
async fn an_item_goes_with_its_session_and_a_late_answer_hears_why() {
    let state = state();
    let one = session(&state, "s1").await;
    let taken = ask(&state, "Which store?", Some(&one), 1, CHOICE);
    ask(&state, "Which color?", Some(&one), 2, CHOICE);
    prompts(&state, "s1", Some("git push needs approval"));
    let w = Write {
        host: &state.host_id().0,
        request_id: None,
        writer: "user",
        trust: Trust::Internal,
        now: Timestamp::from_millis(3),
    };
    let db = state.vapor_store().unwrap();
    db.notification_step(w, &taken, &Step::Resolve(Reason::Withdrawn))
        .unwrap()
        .unwrap();
    let first = Given::One("0".into());
    let says = |words| Err(No::new(Refusal::Gone, words));
    let late = answer(&state, taken, "1".into(), first.clone()).await;
    assert_eq!(late, says("It was taken back."));

    let open = read(&state);
    assert_eq!(open.len(), 2);
    state.emit_event(PoolEvent::SessionEnded {
        session_id: SessionId("s1".into()),
        account_id: AccountId("codex:work".into()),
        provider: ProviderKind::Codex,
        cwd: "/w".into(),
        exit_code: 0,
        transcript_path: None,
        duration_secs: 3,
    });
    assert_eq!(read(&state), []);
    for need in open {
        let late = answer(&state, need.id, need.seen, first.clone()).await;
        assert_eq!(late, says("The session is closed."));
    }
}

// The wrapper of a session that was killed reports no end.
#[tokio::test]
async fn an_item_goes_with_a_session_that_was_killed() {
    let state = state();
    let db = state.vapor_store().unwrap();
    let mission = NewMission {
        key: "a".into(),
        title: "Ship 0.8".into(),
        brief: "Ship the new version.".into(),
        folder: "/w".into(),
        by: Author::Person,
        auto_stop: None,
    };
    let (mission, _) = db.create_mission(&mission, 1).unwrap();
    let mut killed = std::process::Command::new("true").spawn().unwrap();
    killed.wait().unwrap();
    let one = wrapped(&state, "s1", killed.id()).await;
    let store = ask(&state, "Which store?", Some(&one), 1, CHOICE);
    let mut kept = content("Go on?", Some(&one), TEXT);
    kept.refs.mission = Some(mission.id);
    open(&state, kept, 2);
    prompts(&state, "s1", Some("git push needs approval"));
    assert_eq!(read(&state).len(), 3);

    assert_eq!(state.reap_dead_tasks().await.unwrap(), 1);
    let left = || {
        let needs = read(&state).into_iter();
        needs.map(|need| need.text).collect::<Vec<_>>()
    };
    assert_eq!(left(), ["Go on?"], "it belongs to the mission");
    let late = answer(&state, store.clone(), "1".into(), Given::One("0".into())).await;
    assert_eq!(late, Err(No::new(Refusal::Gone, "The session is closed.")));

    records::tick(&state, now()).unwrap();
    let end = db.notification(&store).unwrap().unwrap().life.resolution;
    assert_eq!(end.unwrap().reason, Reason::Withdrawn);
    assert_eq!(left(), ["Go on?"]);
    // It starts again, and its client asks for the same thing.
    session(&state, "s1").await;
    prompts(&state, "s1", Some("git push needs approval"));
    assert_eq!(left(), ["Go on?", "git push needs approval"]);
}

// [queue.changed] A replacement can register before the daemon notices
// that the original wrapper exited. The login and session ID are unchanged.
async fn replace_wrapper_before_reaping(attach: bool) {
    let state = state();
    let mut exited = std::process::Command::new("true").spawn().unwrap();
    exited.wait().unwrap();
    let id = wrapped(&state, "s1", exited.id()).await;
    let register = async |pid| {
        if attach {
            let req = vapor_proto::AttachTaskRequest {
                pid,
                host_id: Some(state.host_id().clone()),
                session_id: SessionId("s1".into()),
                account_id: AccountId("codex:work".into()),
                rex_block: None,
                native_session_id: None,
            };
            assert_eq!(state.attach_task(&id, req).await.unwrap().unwrap().id, id);
        } else {
            assert_eq!(wrapped(&state, "s1", pid).await, id);
        }
    };
    prompts(&state, "s1", Some("Run a command?"));
    let old = read(&state).remove(0);
    let declared = ask(&state, "Which store?", Some(&id), 1, CHOICE);
    let before = read(&state);
    register(exited.id()).await;
    assert_eq!(read(&state), before, "a retry keeps the current prompt");

    register(std::process::id()).await;
    let left = read(&state);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, declared);
    let task = state.get_task(&id).unwrap();
    assert_eq!(task.pid, Some(std::process::id()));
    assert_eq!(task.state, vapor_proto::TaskState::Working);
    assert!(task.attention.is_none());
    assert_eq!(
        find(&state, old.id.clone()).await,
        Err(No::new(Refusal::Gone, "That prompt ended."))
    );
    prompts(&state, "s1", Some("Run a command?"));
    let fresh = read(&state).into_iter().find(|n| n.id != declared).unwrap();
    assert_ne!(fresh.id, old.id);
}

#[tokio::test]
async fn attaching_a_replacement_wrapper_retires_the_old_prompt() {
    replace_wrapper_before_reaping(true).await;
}

#[tokio::test]
async fn adopting_a_replacement_wrapper_retires_the_old_prompt() {
    replace_wrapper_before_reaping(false).await;
}

// The client in a closed pane runs on for a minute, so that Rex can bring the pane back.
#[tokio::test]
async fn an_item_is_back_with_its_pane() {
    let state = state();
    let one = session(&state, "s1").await;
    ask(&state, "Which store?", Some(&one), 1, CHOICE);
    let closed = |task: &mut TaskRecord| {
        let facets = &mut task.facets;
        facets.insert(actions::ENDED.into(), json!(actions::Ended::Closed));
    };
    state.change_session(&one, closed).await;
    assert_eq!(read(&state), []);
    records::tick(&state, now()).unwrap();
    let back = |task: &mut TaskRecord| {
        task.facets.remove(actions::ENDED);
    };
    state.change_session(&one, back).await;
    assert_eq!(read(&state)[0].text, "Which store?");
}

// "It changed" would say that nothing was pressed, and the client may be at work already.
#[tokio::test(start_paused = true)]
async fn an_answer_that_nobody_confirms_may_have_arrived() {
    let state = state();
    session(&state, "s1").await;
    let (token, _) = state.tokens().issue("s1", "report").unwrap().unwrap();
    prompts(&state, "s1", Some("git push needs approval"));
    let shown = shows(Some((1, "Run git push")), None);
    // The wrapper takes the answer and is not heard of again.
    let takes = post(&state, wrapper(), &token, menu::PATH, &shown);
    let person = async {
        let mut needs = until(&state, |needs| needs[0].reply != wire::Reply::Pane).await;
        let asked = needs.remove(0);
        answer(&state, asked.id, asked.seen, Given::One(ALLOW.into())).await
    };
    let (said, _) = tokio::join!(person, takes);
    assert_eq!(said, Err(No::new(Refusal::Failed, UNSURE)));
    assert_eq!(read(&state)[0].reply, wire::Reply::Pane);
}

// [screen.person-only]
#[tokio::test]
async fn no_session_answers_or_offers_a_menu_for_another() {
    let state = state();
    let one = session(&state, "s1").await;
    session(&state, "s2").await;
    let (wrapper_token, agent) = state.tokens().issue("s1", "report").unwrap().unwrap();
    let (stranger, _) = state.tokens().issue("s2", "report").unwrap().unwrap();

    // Another program must not put its words in front of the person.
    let shown = shows(Some((1, "Run ls")), None);
    for (peer, token) in [
        (wrapper(), stranger.as_str()),
        (wrapper(), &agent),
        (wrapper(), "person"),
        (OUTSIDE, &wrapper_token),
        (Peer::Unknown, &wrapper_token),
    ] {
        let (status, _) = post(&state, peer, token, menu::PATH, &shown).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    let question = ask(&state, "Which store?", Some(&one), 1, CHOICE);
    let asked = read(&state).remove(0);
    let request = HomeRequest::Answer {
        need: question,
        seen: asked.seen,
        given: Given::One("0".into()),
    };
    // Its own agent, its own wrapper, and a program in the session that found the person's
    // token.
    for (peer, token) in [
        (wrapper(), agent.as_str()),
        (wrapper(), &wrapper_token),
        (wrapper(), "person"),
        (Peer::Unknown, "person"),
    ] {
        let (status, _) = post(&state, peer, token, ACT, &request).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(read(&state).len(), 1);
    }
    let (status, _) = post(&state, OUTSIDE, "person", ACT, &request).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read(&state), []);
}

// A session that has no token of its own sends the person's.
#[cfg(unix)]
#[tokio::test]
async fn the_persons_token_is_the_persons_only_outside_every_session() {
    let state = state();
    let own = session(&state, "s1").await;
    let mut cat = std::process::Command::new("cat");
    let mut other = cat.stdin(std::process::Stdio::piped()).spawn().unwrap();
    wrapped(&state, "s2", other.id()).await;
    let (yes, no) = (StatusCode::OK, StatusCode::FORBIDDEN);
    let mut asked = Vec::new();
    for (peer, named, expected) in [
        (wrapper(), Some("s1"), yes),
        (wrapper(), Some("s2"), no),
        (wrapper(), None, no),
        (Peer::Unknown, Some("s1"), no),
        (OUTSIDE, Some("s2"), yes),
        (OUTSIDE, None, yes),
    ] {
        let id = format!("ask{}", asked.len());
        let body = json!({"request_id": id, "title": "Go on?", "session": named});
        let (status, reply) = post(&state, peer, "person", "/v2/notifications", &body).await;
        assert_eq!(status, expected, "{peer:?} {named:?}");
        asked.push(serde_json::from_slice::<serde_json::Value>(&reply).unwrap());
    }
    other.kill().unwrap();
    other.wait().unwrap();

    let question = &asked[0]["notification"];
    assert_eq!(question["refs"]["session"], own.as_str());
    let path = format!("/v2/notifications/{}", question["id"].as_str().unwrap());
    for (verb, mut body) in [
        ("acknowledge", json!({})),
        ("snooze", json!({"seconds": 60})),
        ("answer", json!({"action": "reply", "text": "Yes"})),
        ("resolve", json!({})),
    ] {
        body["request_id"] = json!(verb);
        let path = format!("{path}/{verb}");
        for peer in [wrapper(), Peer::Unknown] {
            let (status, _) = post(&state, peer, "person", &path, &body).await;
            assert_eq!(status, no, "{verb} {peer:?}");
        }
        if verb != "answer" {
            let (status, _) = post(&state, OUTSIDE, "person", &path, &body).await;
            assert_eq!(status, yes, "{verb}");
        }
    }
}

// [queue.changed]
#[tokio::test]
async fn later_and_an_answer_for_a_replaced_question_leave_its_successor_alone() {
    let state = state();
    let first = ask(&state, "Deploy?", None, 1, TEXT);
    let mut next = content("Deploy?", None, TEXT);
    next.body = Some("Production".into());
    let second = open(&state, next, 2);
    assert!(later(&state, first.clone()).await.is_err());
    assert!(
        answer(&state, first, "1".into(), Given::Text("Yes".into()))
            .await
            .is_err()
    );
    let row = state
        .vapor_store()
        .unwrap()
        .notification(&second)
        .unwrap()
        .unwrap();
    assert!(row.life.snoozed_until.is_none() && row.life.resolution.is_none());
    assert_eq!(read(&state)[0].id, second);
}

// The screen uses this refusal to keep the words with the question that ended.
// [queue.changed]
#[tokio::test]
async fn an_answer_in_words_to_a_question_that_ended_hears_that_it_is_gone() {
    let state = state();
    let first = ask(&state, "Deploy?", None, 1, TEXT);
    let mut next = content("Deploy?", None, TEXT);
    next.body = Some("Production".into());
    let second = open(&state, next, 2);
    let says = |words| Err(No::new(Refusal::Gone, words));
    let text = |words: &str| Given::Text(words.into());
    let late = answer(&state, first, "1".into(), text("Yes")).await;
    assert_eq!(late, says("The question was replaced."));
    let other = answer(&state, second.clone(), "2".into(), text("From the phone")).await;
    assert_eq!(other, Ok(HomeReply::Done));
    let late = answer(&state, second, "2".into(), text("From the Mac")).await;
    assert_eq!(late, says("Already answered."));
}

#[tokio::test]
async fn a_question_with_a_deadline_stays_answerable_after_its_session_ends() {
    let state = state();
    let record = session(&state, "s1").await;
    let expires = Timestamp::from_secs(4_102_444_800);
    let mut timed = content("Deploy?", Some(&record), TEXT);
    timed.request.as_mut().unwrap().expires = Some(expires);
    let first = open(&state, timed.clone(), 1);
    timed.title = "Publish?".into();
    let second = open(&state, timed, 2);
    ask(&state, "Untimed?", Some(&record), 3, TEXT);
    state.emit_event(PoolEvent::SessionEnded {
        session_id: SessionId("s1".into()),
        account_id: AccountId("codex:work".into()),
        provider: ProviderKind::Codex,
        cwd: "/w".into(),
        exit_code: 0,
        transcript_path: None,
        duration_secs: 1,
    });
    records::reconcile_at_start(&state).unwrap();
    let items = read(&state);
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item.text.contains("session ended")));
    assert!(items.iter().all(|item| item.until == Some(4_102_444_800)));
    assert_eq!(
        answer(&state, first, "1".into(), Given::Text("Yes".into())).await,
        Ok(HomeReply::Done)
    );
    let db = state.vapor_store().unwrap();
    records::tick(&state, expires).unwrap();
    assert_eq!(
        db.notification(&second)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .unwrap()
            .reason,
        Reason::Expired
    );
    assert!(read(&state).is_empty());
}

fn mission_fixture() -> (crate::TempDir, DaemonState, String) {
    let dir = crate::TempDir::new("queue-startup");
    let state = DaemonState::new(Default::default(), Some(dir.join("pool.json")), None)
        .with_home_dir(dir.to_path_buf());
    let db = state.vapor_store().unwrap();
    let (mission, _) = db
        .create_mission(
            &NewMission {
                key: "check".into(),
                title: "Check".into(),
                brief: "Check the build.".into(),
                folder: "/w".into(),
                by: Author::Person,
                auto_stop: Some(Default::default()),
            },
            1,
        )
        .unwrap();
    (dir, state, mission.id)
}

fn open_result(state: &DaemonState, id: &str) -> String {
    let mut result = content(
        &format!("mission/{id}/notice/lifecycle"),
        None,
        &CHOICE
            .replace("Redis", "Archive")
            .replace("Postgres", "Keep paused"),
    );
    result.refs.mission = Some(id.into());
    result.origin.signal = "manager".into();
    result.need = Asks::Review;
    open(state, result, 1)
}

// [missions.stop] [queue.changed] The screen can be older than the worker's latest report.
#[tokio::test]
async fn a_resumed_worker_prevents_archiving_from_an_older_screen() {
    holds_result(Role::Worker).await;
}

// [missions.chat] [queue.changed]
#[tokio::test]
async fn a_busy_chat_prevents_archiving_from_an_older_screen() {
    holds_result(Role::Chat).await;
}

async fn holds_result(role: Role) {
    use vapor_core::missions::{Manager, StopOutcome};
    use vapor_proto::missions::{FACET, facet};
    let (_dir, state, id) = mission_fixture();
    let session = session(&state, "s1").await;
    state
        .change_session(&session, |task| {
            task.facets.insert(FACET.into(), facet(&id, role));
        })
        .await;
    let idle = |detail| {
        state.emit_event(PoolEvent::SessionStatus {
            session_id: SessionId("s1".into()),
            activity: SessionActivity::Idle,
            attention: None,
            detail,
        });
    };
    idle(None);
    let mut manager = Manager::default();
    manager.stop.outcome = Some(StopOutcome::Finished);
    if role == Role::Worker {
        manager.workers.push(
            serde_json::from_value(json!({
                "name": "w1", "brief": "Build it.", "model": "sol",
                "stage": {"ended":{"why":"closed","closing":false}}, "session": session, "ran": true
            }))
            .unwrap(),
        );
    }
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    raw.execute(
        "UPDATE missions SET status='paused',done=1,check_at=NULL,manager=?1 WHERE id=?2",
        [manager.json(), id.clone()],
    )
    .unwrap();
    let request = open_result(&state, &id);
    let screen = || {
        crate::home::read(&state)
            .needs
            .into_iter()
            .find(|n| n.id == request)
    };
    let notice = screen().unwrap();
    let archive = || {
        answer(
            &state,
            request.clone(),
            notice.seen.clone(),
            Given::One("0".into()),
        )
    };
    // [queue.changed] A native hook can block before the wrapper reports
    // a change in activity. It lives only for this client connection.
    let (_, agent) = state.tokens().issue("s1", "report").unwrap().unwrap();
    let field = json!({"prompt":"Which target?","labels":["Desktop","Phone"],"many":false});
    let mut call = Box::pin(post(
        &state,
        wrapper(),
        &agent,
        vapor_notify::question::ASK,
        &field,
    ));
    tokio::select! {
        _ = &mut call => panic!("the hook returned without an answer"),
        _ = until(&state, |ns| ns.iter().any(|n| n.id.starts_with("native-"))) => {}
    }
    assert!(screen().is_none());
    assert_eq!(archive().await, Err(changed()));
    drop(call);
    assert_eq!(screen().unwrap().seen, notice.seen);

    // [sessions.live] The prompt looks idle while the client decides
    // whether to start another turn.
    idle(Some(vapor_proto::home::TurnEnd::Checking.label().into()));
    assert!(screen().is_none());
    assert_eq!(archive().await, Err(changed()));
    idle(None);
    assert_eq!(screen().unwrap().seen, notice.seen);

    prompts(&state, "s1", None);
    assert_eq!(archive().await, Err(changed()));
    let db = state.vapor_store().unwrap();
    assert!(
        db.notification(&request)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .is_none()
    );
    assert!(screen().is_none());
    assert_eq!(
        db.mission_record(&id).unwrap().unwrap().status,
        vapor_proto::missions::Status::Paused
    );
}

// [missions.stop] [queue.changed] An interruption during startup cannot
// leave an old Archive action available until the next daemon restart.
#[tokio::test]
async fn retry_interrupted_mission_recovery_before_showing_its_archive_action() {
    use vapor_proto::missions::{EntryKind, Status};
    use vapor_store::missions::NewEntry;
    let (_dir, state, ref id) = mission_fixture();
    let db = state.vapor_store().unwrap();
    db.add_to_mission(
        id,
        &NewEntry {
            author: Author::Chat,
            kind: EntryKind::Problem,
            text: "Build failed.".into(),
            session: None,
            key: None,
        },
        2,
    )
    .unwrap();
    let request = open_result(&state, id);
    let other = ask(&state, "Other question", None, 2, TEXT);
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    raw.execute_batch(
        "UPDATE missions SET status='paused',done=1,check_at=NULL;
         CREATE TRIGGER fail_write BEFORE UPDATE ON notifications
         BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END",
    )
    .unwrap();
    let notice = read(&state).into_iter().find(|n| n.id == request).unwrap();
    assert_eq!(notice.kind, NeedKind::MissionResult);
    assert!(records::reconcile_at_start(&state).is_err());
    raw.execute_batch("DROP TRIGGER fail_write").unwrap();
    assert_eq!(
        read(&state).iter().map(|n| &n.id).collect::<Vec<_>>(),
        [&other]
    );
    assert!(
        answer(&state, request.clone(), notice.seen, Given::One("0".into()))
            .await
            .is_err()
    );
    records::tick(&state, now()).unwrap();
    let recovered = db.mission_record(id).unwrap().unwrap();
    assert_eq!(recovered.status, Status::Paused);
    assert!(!recovered.done);
    assert!(
        db.notification(&request)
            .unwrap()
            .unwrap()
            .life
            .resolution
            .is_some()
    );
}

// [missions.stop] [queue.changed] Upgrade the queue without treating the
// earlier Archive choice as an answer or touching a separate question.
#[tokio::test]
async fn recovery_clears_a_completed_brief_without_answering_or_archiving() {
    use vapor_notify::Reason;
    let (_dir, state, ref id) = mission_fixture();
    let db = state.vapor_store().unwrap();
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    let mut manager = vapor_core::missions::Manager::default();
    manager.stop.outcome = Some(vapor_core::missions::StopOutcome::Finished);
    raw.execute(
        "UPDATE missions SET status='paused',done=1,check_at=NULL,status_line='Report saved.',manager=?1 WHERE id=?2",
        [manager.json(), id.clone()],
    ).unwrap();
    let before = db.list_missions(Some(id), 20).unwrap();
    let request = open_result(&state, id);
    let other = ask(&state, "Which account?", None, 2, TEXT);
    let question = db.notification(&other).unwrap().unwrap();
    let notice = db.notification(&request).unwrap().unwrap();
    raw.execute_batch(
        "CREATE TRIGGER fail_cleanup BEFORE UPDATE ON notifications
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END",
    )
    .unwrap();
    assert!(records::reconcile_at_start(&state).is_err());
    assert_eq!(db.notification(&request).unwrap(), Some(notice.clone()));
    assert_eq!(
        read(&state).iter().map(|n| &n.id).collect::<Vec<_>>(),
        [&other]
    );
    raw.execute_batch("DROP TRIGGER fail_cleanup").unwrap();
    records::tick(&state, now()).unwrap();
    let retired = db.notification(&request).unwrap().unwrap();
    let resolution = retired.life.resolution.as_ref().unwrap();
    assert_eq!(resolution.reason, Reason::Cleared);
    assert!(resolution.action.is_none() && resolution.value.is_none());
    assert!(
        answer(
            &state,
            request.clone(),
            notice.life.updated.millis().to_string(),
            Given::One("0".into())
        )
        .await
        .is_err()
    );
    records::reconcile_at_start(&state).unwrap();
    assert_eq!(db.notification(&request).unwrap(), Some(retired));
    assert_eq!(db.needs_you().unwrap(), [question]);
    assert_eq!(db.list_missions(Some(id), 20).unwrap(), before);
}

#[tokio::test]
async fn an_error_can_be_told_from_finished_work() {
    let state = state();
    for (at, need) in [(1, Asks::Error), (2, Asks::Review)] {
        let mut notice = content(need.as_str(), None, CHOICE);
        notice.need = need;
        open(&state, notice, at);
    }
    let items = read(&state);
    let told: Vec<_> = items.iter().map(|item| (item.kind, item.failed)).collect();
    let look = NeedKind::Review;
    assert_eq!(told, [(look, true), (look, false)]);
}

// [queue.changed]
#[tokio::test]
async fn an_answer_reaches_the_asker_only_for_the_words_the_person_saw() {
    let state = state();
    let one = session(&state, "s1").await;
    let id = ask(&state, "Which store?", Some(&one), 1, CHOICE);
    let asked = read(&state).remove(0);
    assert_eq!(asked.kind, NeedKind::Question);
    assert_eq!(asked.client, Some(Client::Codex));
    assert_eq!(labels(&asked.reply), ["Redis", "Postgres", "Dismiss"]);
    assert_eq!((asked.held, asked.until), (None, None));
    assert_eq!(asked.session, Some(one));

    for (seen, given) in [
        ("0", Given::One("0".into())),
        ("words", Given::One("0".into())),
        (asked.seen.as_str(), Given::One("2".into())),
        (asked.seen.as_str(), Given::Several(vec!["0".into()])),
        (asked.seen.as_str(), Given::Text("Neither".into())),
    ] {
        let refused = answer(&state, id.clone(), seen.into(), given).await;
        assert_eq!(refused.unwrap_err().0, Refusal::Changed);
    }
    let given = Given::One("1".into());
    let done = answer(&state, id.clone(), asked.seen.clone(), given.clone()).await;
    assert_eq!(done, Ok(HomeReply::Done));
    let row = state.vapor_store().unwrap().notification(&id).unwrap();
    let resolution = row.unwrap().life.resolution.unwrap();
    assert_eq!(resolution.value, Some(json!("Postgres")));
    let again = answer(&state, id, asked.seen, given).await;
    assert_eq!(again, Err(No::new(Refusal::Gone, "Already answered.")));
}

// [missions.stop] Only the lifecycle notice gets the new heading after an upgrade.
#[test]
fn a_saved_result_explains_the_pause_without_rewriting_the_report() {
    let state = state();
    let db = state.vapor_store().unwrap();
    let choices = CHOICE
        .replace("Redis", "Archive")
        .replace("Postgres", "Keep paused");
    let mut content = content("Mission finished", None, &choices);
    content.need = Asks::Review;
    content.origin.signal = "manager".into();
    content.origin.how = How::Declared;
    content.refs.mission = Some("m-weekly".into());
    content.body = Some("Mission finished with two findings.".into());
    let id = open(&state, content, 1);
    let mut row = db.notification(&id).unwrap().unwrap();
    let review = need(&state, Some(&db), &row, None).unwrap();
    assert!(review.text.starts_with("Mission finished\n"));
    row.key = "mission/m-weekly/notice/lifecycle".into();
    let result = need(&state, Some(&db), &row, None).unwrap();
    assert!(
        result
            .text
            .starts_with(vapor_core::missions::stop::COMPLETION_TITLE)
    );
    assert!(
        result
            .text
            .ends_with("\nMission finished with two findings.")
    );
    assert_eq!(result.seen, review.seen);
    let wire::Reply::One { answers } = &result.reply else {
        panic!()
    };
    assert_eq!(answers[1].id, "1");
    assert_eq!(answers[1].label, "Keep in Missions");
    row.content.title = "Mission paused. The manager marked the brief complete.".into();
    assert_eq!(need(&state, Some(&db), &row, None).unwrap(), result);
    row.content.need = Asks::Error;
    let failed = need(&state, Some(&db), &row, None).unwrap();
    assert!(failed.failed);
    assert_eq!(failed.reply, review.reply);
    assert!(failed.text.starts_with("Mission paused."));
}

#[test]
fn a_mission_question_shows_the_full_text_once() {
    let mut asked = content("Which day should we use?", None, TEXT);
    asked.origin.signal = "manager".into();
    asked.refs.mission = Some("m-weekly".into());
    let question = format!("Which day should we use?\n{} Friday.", "Résumé ".repeat(30));
    asked.title = question
        .replace('\n', " ")
        .chars()
        .take(record::MAX_TITLE - 1)
        .chain(['…'])
        .collect();
    asked.body = Some(question.clone());
    assert_eq!(text(&asked), question);
    asked.title = "Weekly report".into();
    assert!(text(&asked).starts_with("Weekly report\n"));
    let question = "Which day should we use?\nThe current choice is Friday.";
    asked.body = Some(question.into());
    asked.title = "Which day should we use? The current choice is Friday.".into();
    assert_eq!(text(&asked), question);
    asked.body = None;
    assert_eq!(text(&asked), asked.title);
}

#[test]
fn all_that_an_agent_writes_is_part_of_its_request() {
    let mut asked = content("Drop the table?", None, TEXT);
    asked.body = Some("Nothing reads it.".into());
    asked.detail = Some("It has 9 million rows.".into());
    let all = "Drop the table?\nNothing reads it.\nIt has 9 million rows.";
    assert_eq!(text(&asked), all);
    asked.origin.how = How::Detected;
    assert_eq!(text(&asked), "Nothing reads it.\nIt has 9 million rows.");
}

#[test]
fn a_request_offers_other_words_or_a_way_to_dismiss_it() {
    let offers = |json: &str| reply(&content("Go?", None, json));
    assert_eq!(offers(TEXT), wire::Reply::Text);
    let several = CHOICE
        .replace("\"choice\"", "\"multi\"")
        .replace("choose", "choose_many");
    assert!(matches!(offers(&several), wire::Reply::Several { .. }));
    let own_words = CHOICE.replace("dismiss", "reply");
    assert_eq!(labels(&offers(&own_words)), ["Redis", "Postgres", "Other…"]);
    // Nobody can choose from options that the request doesn't let them choose.
    let no_choice = CHOICE.replace("\"choose\"", "\"open\"");
    assert_eq!(labels(&offers(&no_choice)), ["Dismiss"]);
    // An answer that only a phone may give isn't offered here.
    let phone = TEXT.replace("\"Reply\"", "\"Reply\", \"surfaces\": [\"phone\"]");
    assert_eq!(labels(&offers(&phone)), ["Dismiss"]);
    let both = phone.replace("[\"phone\"]", "[\"phone\", \"terminal\"]");
    assert_eq!(offers(&both), wire::Reply::Text);
    let mut other = content("Go?", None, TEXT);
    other.request = Some(Request::open_only());
    assert_eq!(reply(&other), wire::Reply::Pane);
    other.request = None;
    assert_eq!(reply(&other), wire::Reply::Pane);
}

#[test]
fn an_answer_that_vapor_knows_is_called_what_it_does() {
    let offers = |json: &str| reply(&content("Go?", None, json));
    for action in record::ACTION_IDS {
        let one = json!({"answer_path": "mailbox", "actions": [{"id": action, "label": "Theirs"}]});
        let reply = offers(&one.to_string());
        assert!(!labels(&reply).contains(&"Theirs"), "{action}");
    }
    // Options of the asker's own stay out of a list with one of Vapor's answers.
    let mixed = r#"{"answer": {"kind": "choice", "options": ["Reject", "Go on"]},
        "answer_path": "mailbox", "actions": [{"id": "choose", "label": "Choose"},
        {"id": "allow_once", "label": "Reject"}, {"id": "reject_once", "label": "Allow once"}]}"#;
    let wire::Reply::One { answers } = offers(mixed) else {
        panic!("one answer");
    };
    let shown: Vec<_> = answers.iter().map(|a| (&*a.id, &*a.label)).collect();
    assert_eq!(shown, [(ALLOW, "Allow once"), (REJECT, "Reject")]);

    // Vapor checks only what a client shows in its own pane.
    let leave = r#"{"answer_path": "mailbox", "actions": [
        {"id": "allow_always", "label": "Always allow"}, {"id": "reject_once", "label": "No"}]}"#;
    let checks = |need, signal: &str, request| {
        let mut content = content("Go?", None, request);
        (content.need, content.origin.signal) = (need, signal.into());
        !unchecked(&content)
    };
    for request in [leave, mixed, CHOICE] {
        assert!(!checks(Asks::Permission, "agent", request));
        assert!(!checks(Asks::Permission, "person", request));
        assert!(checks(Asks::Permission, "daemon", request));
    }
    assert!(!checks(Asks::Question, "agent", leave));
    assert!(checks(Asks::Question, "agent", CHOICE));

    let renew = r#"{"answer_path": "mailbox", "actions": [{"id": "dismiss", "label": "Dismiss"},
        {"id": "approve", "label": "Renew sign-in"}]}"#;
    assert_eq!(labels(&offers(renew)), ["Approve", "Dismiss"]);
    let mut ours = content("Go?", None, renew);
    ours.origin.signal = "daemon".into();
    assert_eq!(labels(&reply(&ours)), ["Renew sign-in", "Dismiss"]);
}

// [queue.unsure]
#[test]
fn a_question_about_a_limit_stays_when_every_login_is_empty() {
    let mut limit = content("Usage limit reached.", Some("s1"), CHOICE);
    (limit.need, limit.origin.how) = (Asks::Limit, How::Detected);
    assert!(waits(&limit), "it goes on by itself");
    let mut asks = limit.clone();
    asks.origin.how = How::Declared;
    assert!(!waits(&asks), "an agent waits for the answer");
    limit.body = Some(format!("It stays here. {}", vapor_proto::KEPT_BY_TEXT));
    assert!(!waits(&limit), "it was told to stay with its client");
}

// [queue.next]
#[tokio::test]
async fn what_stops_an_agent_comes_first_and_what_was_put_off_comes_last() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("pool.json");
    let state = DaemonState::new(Default::default(), Some(path.clone()), None);
    let one = session(&state, "s1").await;
    let day = 86_400_000;
    ask(&state, "own/note", None, day, TEXT);
    let first = ask(&state, "first", Some(&one), 2 * day, TEXT);
    let second = ask(&state, "second", Some(&one), 3 * day, TEXT);
    ask(&state, "third", Some(&one), 4 * day, TEXT);
    let order = |state: &DaemonState| -> Vec<String> {
        read(state).into_iter().map(|need| need.text).collect()
    };
    assert_eq!(order(&state), ["first", "second", "third", "own/note"]);

    let db = state.vapor_store().unwrap();
    let row = db.notification(&second).unwrap().unwrap();
    // As if the clock had gone back a week less a minute since the person put this one off.
    let ahead = now().millis() + MAX_SNOOZE_MS - 60_000;
    let step = Step::Snooze(Timestamp::from_millis(ahead));
    let done = records::person_step(&state, &db, &row, &step).unwrap();
    assert!(matches!(done, Ok(Some(_))));
    assert_eq!(later(&state, first).await, Ok(HomeReply::Done));
    let put_off = ["third", "own/note", "second", "first"];
    assert_eq!(order(&state), put_off);
    let restarted = DaemonState::new(Default::default(), Some(path), None);
    restarted.reload_tasks();
    assert_eq!(order(&restarted), put_off);

    let gone = later(&state, "ntf_none".into()).await.unwrap_err();
    assert_eq!(gone.0, Refusal::Gone);
}

// [shepherd.disk]
#[tokio::test]
async fn disk_watch_settings_belong_to_the_local_person() {
    use vapor_proto::home::DiskAction;
    let state = state();
    session(&state, "s1").await;
    let dir = tempfile::tempdir().unwrap();
    for action in [
        DiskAction::Watch {
            directory: dir.path().display().to_string(),
            reserve_bytes: 1,
            recover_bytes: 2,
        },
        DiskAction::Status,
        DiskAction::Pause,
    ] {
        let body = HomeRequest::DiskWatch {
            action: action.clone(),
        };
        for peer in [wrapper(), Peer::Unknown] {
            let (status, _) = post(&state, peer, "person", ACT, &body).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
        let (status, reply) = post(&state, OUTSIDE, "person", ACT, &body).await;
        assert_eq!(status, StatusCode::OK);
        let HomeReply::DiskWatch { watch } = serde_json::from_slice(&reply).unwrap() else {
            panic!("expected disk status")
        };
        assert_eq!(watch.is_some(), action != DiskAction::Pause);
    }
}

// [screen.person-only] [screen.foot]
#[tokio::test]
async fn sessions_cannot_change_the_computers_idle_behavior() {
    use vapor_proto::home::WakeMode;
    let state = state();
    session(&state, "s1").await;
    let request = HomeRequest::SetWake {
        from: WakeMode::Automatic,
        to: WakeMode::Unlocked,
    };
    for peer in [wrapper(), Peer::Unknown] {
        let (status, _) = post(&state, peer, "person", ACT, &request).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    // Even the person needs to turn on Keep awake first.
    let (status, reply) = post(&state, OUTSIDE, "person", ACT, &request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(matches!(
        serde_json::from_slice::<HomeReply>(&reply).unwrap(),
        HomeReply::Refused { .. }
    ));
    assert_eq!(crate::home::read(&state).wake.mode, WakeMode::Automatic);
}

// [screen.foot] [screen.person-only]
#[tokio::test]
async fn both_idle_requests_follow_the_local_person_through_a_restart() {
    use std::time::Duration;
    use vapor_os::keep_awake::IdleInhibitor;
    use vapor_proto::home::WakeMode::{Automatic, Awake, Unlocked};
    if !IdleInhibitor::DISPLAY {
        return;
    }
    let limit = Duration::from_secs(10);
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join(vapor_proto::settings::Saved::FILE);
    let service = || {
        let state = state().with_home_dir(home.path().into());
        crate::awake::start(&state);
        state
    };
    let ask = async |state: &DaemonState, from, to| {
        let request = HomeRequest::SetWake { from, to };
        let (status, reply) = post(state, OUTSIDE, "person", ACT, &request).await;
        assert_eq!(status, StatusCode::OK);
        serde_json::from_slice::<HomeReply>(&reply).unwrap()
    };
    // An update can replace the program in the same process. The Mac then keeps its request.
    let mut left = IdleInhibitor::acquire().unwrap();
    let mut state = service();
    let ended = async {
        while left.is_held() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(limit, ended)
        .await
        .expect("no switch could turn it off");
    for (from, to) in [(Automatic, Awake), (Awake, Unlocked), (Unlocked, Automatic)] {
        assert_eq!(ask(&state, from, to).await, HomeReply::Done);
        assert_eq!(crate::home::read(&state).wake.mode, to);
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(saved.contains("wake"), to != Automatic, "{saved}");
        // An update starts another service. The switch comes back without a key press.
        state = service();
        let mut changes = state.home_signal().subscribe();
        let restored = async {
            while crate::home::read(&state).wake.mode != to {
                changes.changed().await.unwrap();
            }
        };
        tokio::time::timeout(limit, restored)
            .await
            .unwrap_or_else(|_| panic!("{to:?} is gone after the restart"));
    }
    // The switch still works when Vapor can't save it, and the person learns why.
    std::fs::write(&file, "{").unwrap();
    let HomeReply::Refused { why, say } = ask(&state, Automatic, Awake).await else {
        panic!("the file can't be read")
    };
    assert_eq!(why, Refusal::Unsaved);
    assert!(
        say.starts_with("Vapor may forget this when it restarts."),
        "{say}"
    );
    assert_eq!(crate::home::read(&state).wake.mode, Awake);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{");
}

// [queue.changed] [queue.answer-once]
fn client_question(state: &DaemonState) {
    client_prompt(
        state,
        "q1",
        AttentionKind::Question,
        "Waiting for your answer",
        1,
    );
}

pub(super) fn client_prompt(
    state: &DaemonState,
    session: &str,
    kind: AttentionKind,
    message: &str,
    since_secs: u64,
) {
    state.emit_event(PoolEvent::SessionStatus {
        session_id: SessionId(session.into()),
        activity: SessionActivity::NeedsYou,
        attention: Some(TaskAttention {
            kind,
            message: message.into(),
            since_secs,
        }),
        detail: None,
    });
}

// [queue.unsure] The answer to a side question can cover the prompt.
#[tokio::test]
async fn a_panel_keeps_its_close_key_without_asking_for_an_answer() {
    let state = state();
    session(&state, "q1").await;
    let close = "Press Esc in this session to close its /btw panel. Its work waits until then.";
    client_prompt(&state, "q1", AttentionKind::Question, close, 1);
    let panel = read(&state).remove(0);
    assert_eq!(panel.kind, NeedKind::CheckSession);
    assert_eq!(panel.text, close);
    assert_eq!(panel.reply, wire::Reply::Pane);
    prompts(&state, "q1", None);
    let resumed = crate::home::read(&state);
    assert!(resumed.needs.is_empty());
    assert!(!resumed.sessions[0].summary.contains("/btw"));
}

// [queue.changed] The same process can be waiting for a different request.
#[tokio::test]
async fn the_next_prompt_cannot_inherit_an_old_questions_choices() {
    let state = state();
    session(&state, "q1").await;
    let (token, _) = state.tokens().issue("q1", "report").unwrap().unwrap();
    client_question(&state);
    let report = json!({"session_id":"q1", "instance":INSTANCE, "form":{
        "id":1,"original":"Which target?", "input":{"choices":["Desktop","Phone"]}
    }});
    let mut earlier = Box::pin(post(
        &state,
        wrapper(),
        &token,
        "/v2/question/timed",
        &report,
    ));
    let first = tokio::select! {
        _ = &mut earlier => panic!("the first poll ended before an answer"),
        mut items = until(&state, |ns| ns[0].reply != wire::Reply::Pane) => items.remove(0),
    };
    prompts(&state, "q1", None);
    assert!(read(&state).is_empty());
    client_question(&state);
    let second = read(&state).remove(0);
    assert_ne!(first.id, second.id);
    assert_eq!(second.kind, NeedKind::CheckSession);
    assert_eq!(second.reply, wire::Reply::Pane);
    assert_ne!(first.seen, second.seen);
    assert!(!second.text.contains("Which target?"));
    assert!(
        answer(&state, second.id, first.seen, Given::One("pick-1".into()))
            .await
            .is_err()
    );
}

// [queue.changed] Nobody has to open the queue for the first prompt to end.
#[tokio::test]
async fn a_question_that_no_screen_read_cannot_supply_the_next_prompts_choices() {
    let state = state();
    session(&state, "q1").await;
    let (token, _) = state.tokens().issue("q1", "report").unwrap().unwrap();
    client_question(&state);
    let report = json!({"session_id":"q1", "instance":INSTANCE, "form":{
        "id":1,"original":"Which target?", "input":{"choices":["Desktop","Phone"]}
    }});
    let mut wake = state.home_signal().subscribe();
    let mut poll = Box::pin(post(
        &state,
        wrapper(),
        &token,
        vapor_notify::question::PATH,
        &report,
    ));
    tokio::select! {
        _ = &mut poll => panic!("the poll ended before the next status"),
        changed = wake.changed() => changed.unwrap(),
    }
    prompts(&state, "q1", None);
    client_question(&state);
    let fresh = read(&state).remove(0);
    assert_eq!(fresh.kind, NeedKind::CheckSession);
    assert_eq!(fresh.reply, wire::Reply::Pane);
    assert!(!fresh.text.contains("Which target?"));
}

// [queue.changed] A menu stays with the pause that offered it.
#[tokio::test]
async fn a_permission_that_no_screen_read_cannot_supply_the_next_prompts_choices() {
    let state = state();
    session(&state, "s1").await;
    let (token, _) = state.tokens().issue("s1", "report").unwrap().unwrap();
    prompts(&state, "s1", Some("Run a command?"));
    let report = shows(Some((1, "Run the first command")), None);
    let mut wake = state.home_signal().subscribe();
    let mut poll = Box::pin(post(&state, wrapper(), &token, menu::PATH, &report));
    tokio::select! {
        _ = &mut poll => panic!("the poll ended before the next status"),
        changed = wake.changed() => changed.unwrap(),
    }
    prompts(&state, "s1", None);
    prompts(&state, "s1", Some("Run a command?"));
    let fresh = read(&state).remove(0);
    assert_eq!(fresh.reply, wire::Reply::Pane);
    assert_eq!(fresh.text, "Run a command?");
}

// [queue.changed] The client can offer a form before its status reaches the daemon.
#[tokio::test]
async fn an_early_form_survives_only_the_same_login() {
    for same_login in [true, false] {
        let state = state();
        let id = session(&state, "q1").await;
        let (token, _) = state.tokens().issue("q1", "report").unwrap().unwrap();
        let report = json!({"session_id":"q1", "instance":INSTANCE, "form":{
            "id":1,"original":"Which target?", "input":"text"
        }});
        let mut wake = state.home_signal().subscribe();
        let mut poll = Box::pin(post(
            &state,
            wrapper(),
            &token,
            vapor_notify::question::PATH,
            &report,
        ));
        tokio::select! {
            _ = &mut poll => panic!("the poll ended before the first status"),
            changed = wake.changed() => changed.unwrap(),
        }
        let login = if same_login {
            "codex:work"
        } else {
            "codex:other"
        };
        assert_eq!(
            wrapped_on(&state, "q1", std::process::id(), login).await,
            id
        );
        client_question(&state);
        let prompt = read(&state).remove(0);
        if same_login {
            assert_eq!(prompt.reply, wire::Reply::Text);
        } else {
            assert_eq!(prompt.reply, wire::Reply::Pane);
            assert!(!prompt.text.contains("Which target?"));
        }
    }
}

enum AfterFailedWrite {
    Reopen,
    Replace,
    Retry,
}

async fn interrupted_prompt(kind: AttentionKind, after: AfterFailedWrite) {
    let dir = crate::TempDir::new("queue-unwritten");
    let state = DaemonState::new(Default::default(), Some(dir.join("pool.json")), None)
        .with_home_dir(dir.to_path_buf());
    let id = session(&state, "s1").await;
    let (token, _) = state.tokens().issue("s1", "report").unwrap().unwrap();
    let status = |message: &str, since_secs| client_prompt(&state, "s1", kind, message, since_secs);
    let operation = if matches!(after, AfterFailedWrite::Retry) {
        status("First prompt", 1);
        "UPDATE"
    } else {
        "INSERT"
    };
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    raw.execute_batch(&format!(
        "CREATE TRIGGER fail_write BEFORE {operation} ON notifications
         BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END"
    ))
    .unwrap();
    status("Current prompt", 2);
    assert!(records::session_retries(&state).contains(&id));
    assert!(read(&state).is_empty());
    let (path, report) = if kind == AttentionKind::Question {
        (
            vapor_notify::question::PATH,
            json!({"session_id":"s1", "instance":INSTANCE, "form":{
                "id":1,"original":"Private prompt", "input":"text"
            }}),
        )
    } else {
        (menu::PATH, json!(shows(Some((1, "Private prompt")), None)))
    };
    let mut wake = state.home_signal().subscribe();
    let mut poll = Box::pin(post(&state, wrapper(), &token, path, &report));
    tokio::select! {
        _ = &mut poll => panic!("the poll ended before the next status"),
        changed = wake.changed() => changed.unwrap(),
    }
    if matches!(after, AfterFailedWrite::Reopen) {
        prompts(&state, "s1", None);
    }
    raw.execute_batch("DROP TRIGGER fail_write").unwrap();
    match after {
        AfterFailedWrite::Reopen => status("Current prompt", 2),
        AfterFailedWrite::Replace => status("Next prompt", 2),
        AfterFailedWrite::Retry => {
            records::refresh_session(&state, &id);
            let prompt = read(&state).remove(0);
            assert_ne!(prompt.reply, wire::Reply::Pane);
            assert_eq!(prompt.text, "Private prompt");
            // An updated start time alone does not change the prompt.
            status("Current prompt", 3);
            assert_eq!(read(&state), [prompt]);
            return;
        }
    }
    let prompt = read(&state).remove(0);
    assert_eq!(prompt.reply, wire::Reply::Pane);
    assert!(!prompt.text.contains("Private prompt"));
}

// [queue.changed] The store can miss the entire lifetime of a prompt.
#[tokio::test]
async fn a_prompt_during_a_failed_open_cannot_supply_the_next_prompts_choices() {
    interrupted_prompt(AttentionKind::Question, AfterFailedWrite::Reopen).await;
    interrupted_prompt(AttentionKind::Question, AfterFailedWrite::Replace).await;
}

// [queue.changed] A permission can change without an intervening working status.
#[tokio::test]
async fn a_permission_during_a_failed_open_cannot_supply_the_next_prompts_choices() {
    interrupted_prompt(AttentionKind::Permission, AfterFailedWrite::Replace).await;
}

// [queue.changed] A retry writes the current status after its controls have arrived.
#[tokio::test]
async fn a_retry_after_a_failed_update_preserves_the_new_prompts_choices() {
    for kind in [AttentionKind::Question, AttentionKind::Permission] {
        interrupted_prompt(kind, AfterFailedWrite::Retry).await;
    }
}

// [queue.changed] A worker can close before its detected record is withdrawn.
#[tokio::test]
async fn a_closed_worker_keeps_only_the_explicit_mission_question() {
    let state = state();
    let session = session(&state, "q1").await;
    let mut question = content("Send the report?", Some(&session), TEXT);
    question.refs.mission = Some("m1".into());
    open(&state, question, 1);
    client_question(&state);
    let db = state.vapor_store().unwrap();
    let mut detected = db
        .needs_you()
        .unwrap()
        .into_iter()
        .find(|row| row.content.origin.how == How::Detected)
        .unwrap();
    detected.content.refs.mission = Some("m1".into());
    assert!(need(&state, Some(&db), &detected, None).is_some());
    state
        .change_session(&session, |task| {
            task.facets
                .insert(actions::ENDED.into(), json!(actions::Ended::Closed));
        })
        .await;
    assert!(need(&state, Some(&db), &detected, None).is_none());
    assert_eq!(read(&state)[0].text, "Send the report?");
}

// [queue.changed] Closing a dialog doesn't tell Vapor that anyone answered it.
#[tokio::test]
async fn a_dismissed_dialog_does_not_claim_an_answer() {
    let state = state();
    session(&state, "q1").await;
    for permission in [
        None,
        Some("Run a command?"),
        Some("Waiting for your answer"),
    ] {
        if let Some(words) = permission {
            prompts(&state, "q1", Some(words));
        } else {
            client_question(&state);
        }
        let old = read(&state).remove(0);
        prompts(&state, "q1", None);
        assert_eq!(
            find(&state, old.id).await,
            Err(No::new(Refusal::Gone, "That prompt ended."))
        );
    }
}

// [queue.changed] The session can move on before its old status is cleared.
#[tokio::test]
async fn a_replaced_prompt_does_not_say_its_session_closed() {
    let state = state();
    let id = session(&state, "q1").await;
    client_question(&state);
    let old = read(&state).remove(0);
    let mut task = state.get_task(&id).unwrap();
    task.attention = None;
    task.state = vapor_proto::TaskState::Working;
    state.hold_tasks().upsert(task);
    assert!(read(&state).is_empty());
    assert_eq!(find(&state, old.id).await, Err(changed()));
}

// [queue.changed] A failed read cannot keep choices alive after the caller leaves.
#[tokio::test]
async fn an_interrupted_queue_rechecks_both_kinds_of_live_question() {
    let dir = crate::TempDir::new("queue-live");
    let state = DaemonState::new(Default::default(), Some(dir.join("pool.json")), None)
        .with_home_dir(dir.to_path_buf());
    session(&state, "q1").await;
    let (token, agent) = state.tokens().issue("q1", "report").unwrap().unwrap();
    client_question(&state);
    let report = json!({"session_id":"q1", "instance":INSTANCE, "form":{
        "id":1,"original":"Which target?", "input":{"choices":["Desktop","Phone"]}
    }});
    let field = json!({"prompt":"Which job?","labels":["Test","Build"],"many":false});
    let mut poll = Box::pin(post(
        &state,
        wrapper(),
        &token,
        "/v2/question/timed",
        &report,
    ));
    let mut call = Box::pin(post(
        &state,
        wrapper(),
        &agent,
        vapor_notify::question::ASK,
        &field,
    ));
    let shown = tokio::select! {
        _ = &mut poll => panic!("the client returned early"),
        _ = &mut call => panic!("the hook returned early"),
        items = until(&state, |ns| ns.len() == 2 && ns.iter().all(|n| n.kind == NeedKind::Question)) => items,
    };
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    raw.execute_batch("ALTER TABLE notifications RENAME TO unavailable")
        .unwrap();
    assert!(state.vapor_store().unwrap().needs_you().is_err());
    assert_eq!(read(&state), shown);
    drop(call);
    drop(poll);
    let after = read(&state);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].kind, NeedKind::CheckSession);
    assert_eq!(after[0].reply, wire::Reply::Pane);
    assert!(!after[0].text.contains("Which target?"));
    raw.execute_batch("ALTER TABLE unavailable RENAME TO notifications")
        .unwrap();
    assert_eq!(read(&state), after);
}

// [queue.answer-once]
#[tokio::test]
async fn only_the_current_client_question_can_receive_a_choice() {
    check_current_question(state()).await;
}

// [queue.changed] [queue.answer-once] A corrupt review can stop recovery
// before Home has cached any requests. Keep unrelated forms usable.
#[tokio::test]
async fn an_unreadable_result_leaves_a_live_client_question_answerable() {
    let (_dir, state) = unreadable_result();
    check_current_question(state).await;
}

pub(in crate::home) fn unreadable_result() -> (crate::TempDir, DaemonState) {
    let (dir, state, id) = mission_fixture();
    open_result(&state, &id);
    let raw = vapor_store::sqlite_ffi::open_raw_for_tests(state.database_path().unwrap()).unwrap();
    raw.execute_batch(
        "UPDATE missions SET status='paused',done=1,check_at=NULL;
         UPDATE notifications SET request='{}' WHERE signal='manager' AND need='review';",
    )
    .unwrap();
    assert!(records::reconcile_at_start(&state).is_err());
    assert!(state.notifications().recovering_results());
    (dir, state)
}

async fn check_current_question(state: DaemonState) {
    session(&state, "q1").await;
    let (token, _) = state.tokens().issue("q1", "report").unwrap().unwrap();
    client_question(&state);
    let [initial]: [Need; 1] = read(&state).try_into().unwrap();
    let path = "/v2/question/timed";
    assert_eq!(initial.kind, NeedKind::CheckSession);
    assert_eq!(initial.reply, wire::Reply::Pane);
    assert_eq!(initial.text, vapor_proto::CLIENT_DIALOG);
    let report = json!({"session_id":"q1", "instance":INSTANCE, "form":{
        "id":1,"original":"Which target?", "input":{"choices":["Desktop","Phone"]}
    }});
    // [queue.unsure] A disconnected poll cannot receive these choices.
    let mut interrupted = Box::pin(post(&state, wrapper(), &token, path, &report));
    let shown = tokio::select! {
        _ = &mut interrupted => panic!("the first poll ended before an answer"),
        items = until(&state, |ns| ns[0].seen != initial.seen) => items,
    };
    assert_eq!(labels(&shown[0].reply), ["Desktop", "Phone"]);
    drop(interrupted);
    let after = read(&state).remove(0);
    assert_eq!(after.id, initial.id);
    assert_eq!(after.seen, shown[0].seen, "a poll renewal keeps the draft");
    assert_eq!(after.kind, NeedKind::CheckSession);
    assert_eq!(after.reply, wire::Reply::Pane);
    assert!(!after.text.contains("Which target?"));

    let show = post(&state, wrapper(), &token, path, &report);
    let person = async {
        let need = until(&state, |needs| needs[0].kind == NeedKind::Question)
            .await
            .remove(0);
        assert_eq!(need.text, "Which target?");
        assert_eq!(need.kind, NeedKind::Question);
        assert_eq!(labels(&need.reply), ["Desktop", "Phone"]);
        for (seen, choice) in [(initial.seen, "pick-2"), (need.seen.clone(), ALLOW)] {
            assert!(
                answer(&state, need.id.clone(), seen, Given::One(choice.into()))
                    .await
                    .is_err()
            );
        }
        let given = Given::One("pick-2".into());
        let ok = answer(&state, need.id.clone(), need.seen.clone(), given.clone()).await;
        assert!(ok.is_ok());
        assert!(answer(&state, need.id, need.seen, given).await.is_err());
    };
    let reply = async {
        let (status, bytes) = show.await;
        assert_eq!(status, StatusCode::OK);
        let received: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(received["answer"]["value"], json!({"choice":2}));
        // [queue.answer-once] A new status can arrive before the receipt
        // for the answer the wrapper already took.
        client_prompt(&state, "q1", AttentionKind::Question, "Next prompt", 2);
        let next = read(&state).remove(0);
        assert_eq!(next.reply, wire::Reply::Pane);
        assert_eq!(next.text, "Next prompt");
        assert_ne!(next.seen, shown[0].seen);
        let receipt =
            json!({"session_id":"q1","instance":INSTANCE, "took":{"id":1,"pressed":true}});
        assert_eq!(
            post(&state, wrapper(), &token, path, &receipt).await.0,
            StatusCode::OK
        );
        assert_eq!(read(&state), [next]);
    };
    tokio::join!(person, reply);
}

// [queue.changed] [queue.answer-once] Claude Code can ask twice in one message.
// The wrapper publishes the second form before the status hold expires.
#[tokio::test]
async fn a_late_status_preserves_only_the_second_questions_exact_form() {
    let state = state();
    session(&state, "q1").await;
    let (token, _) = state.tokens().issue("q1", "report").unwrap().unwrap();
    let path = vapor_notify::question::PATH;
    let first = json!({"session_id":"q1","instance":INSTANCE,"form":{
        "id":1,"original":"Which color?\n\nRed\n\nBlue","input":{"choices":["Red","Blue"]}
    }});
    let second = json!({"session_id":"q1","instance":INSTANCE,"form":{
        "id":2,"original":"Which size?\n\nSmall\n\nLarge","input":{"choices":["Small","Large"]}
    }});
    let question =
        |words, since| client_prompt(&state, "q1", AttentionKind::Question, words, since);
    question("answer: Which color? (Red · Blue)", 1);
    let mut poll = Box::pin(post(&state, wrapper(), &token, path, &first));
    let old = tokio::select! {
        _ = &mut poll => panic!("the poll ended without an answer"),
        mut needs = until(&state, |ns| ns[0].kind == NeedKind::Question) => needs.remove(0),
    };
    let choose = |n: &Need| {
        answer(
            &state,
            n.id.clone(),
            n.seen.clone(),
            Given::One("pick-1".into()),
        )
    };
    let receipt = async {
        let (status, body) = poll.await;
        assert_eq!(status, StatusCode::OK);
        let reply: vapor_notify::question::Reply = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply.answer.unwrap().id, 1);
        let took = json!({"session_id":"q1","instance":INSTANCE,"took":{"id":1,"pressed":true}});
        assert_eq!(
            post(&state, wrapper(), &token, path, &took).await.0,
            StatusCode::OK
        );
    };
    assert_eq!(tokio::join!(choose(&old), receipt).0, Ok(HomeReply::Done));

    let mut early = Box::pin(post(&state, wrapper(), &token, path, &second));
    let next = tokio::select! {
        _ = &mut early => panic!("the second poll ended before the status"),
        mut needs = until(&state, |ns| ns[0].kind == NeedKind::Question) => needs.remove(0),
    };
    assert_eq!(next.id, old.id);
    assert_ne!(next.seen, old.seen);
    assert_eq!(labels(&next.reply), ["Small", "Large"]);
    question("answer: Which size? (Small · Large)", 2);
    let paused = read(&state).remove(0);
    assert_eq!(paused.reply, wire::Reply::Pane);
    assert_eq!(
        paused.seen, next.seen,
        "Home keys the draft by this version"
    );
    assert_eq!(choose(&next).await, Err(changed()));
    let (status, body) = early.await;
    assert_eq!(status, StatusCode::OK);
    let reply: vapor_notify::question::Reply = serde_json::from_slice(&body).unwrap();
    assert!(reply.answer.is_none());

    let mut different = second.clone();
    different["form"]["input"] = json!("text");
    assert_eq!(
        post(&state, wrapper(), &token, path, &different).await.0,
        StatusCode::CONFLICT
    );
    let mut renewed = Box::pin(post(&state, wrapper(), &token, path, &second));
    let live = tokio::select! {
        _ = &mut renewed => panic!("the renewed poll ended without an answer"),
        mut needs = until(&state, |ns| ns[0].kind == NeedKind::Question) => needs.remove(0),
    };
    assert_eq!(live, next);
    assert_eq!(choose(&old).await, Err(changed()));
}

// [queue.changed] The call withdrawing a form can disconnect while the
// daemon processes its last report. No further feed event is guaranteed.
#[tokio::test]
async fn a_cancelled_question_withdrawal_wakes_the_screen() {
    use crate::{events_v2::HostRule, tokens::Writer};
    use axum::{Extension, extract::State};
    use std::task::{Context, Waker};

    let state = state();
    session(&state, "q1").await;
    client_question(&state);
    let fallback = read(&state);
    let call = |message: serde_json::Value| {
        questions::report(
            State(state.clone()),
            Extension(Writer::Wrapper {
                session: "q1".into(),
            }),
            Extension(HostRule::Socket),
            Some(Extension(ConnectInfo(wrapper()))),
            message.to_string().into(),
        )
    };
    let mut first = Box::pin(call(json!({"session_id":"q1","instance":INSTANCE,
        "form":{"id":1,"original":"Which file?", "input":{"choices":["A","B"]}}})));
    tokio::select! {
        _ = &mut first => panic!("the form ended early"),
        _ = until(&state, |ns| ns[0].kind == NeedKind::Question) => {}
    }
    let wake = state.home_signal().subscribe();
    {
        // Submit the job, but drop the HTTP handler before the job can run.
        let _block = state.report_lock();
        let mut last = std::pin::pin!(call(json!({"session_id":"q1","instance":INSTANCE,
            "took":{"id":1,"pressed":false}})));
        assert!(
            last.as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }
    assert!(first.await.unwrap().0.answer.is_none());
    // Removal releases the first poll. Wait for the rest of the write.
    drop(state.report_lock());
    assert_eq!(read(&state), fallback);
    assert!(
        wake.has_changed().unwrap(),
        "the feed missed the withdrawal"
    );
}

// [queue.unsure] A timed poll can expire without the client renewing it.
#[tokio::test(start_paused = true)]
async fn when_the_last_poll_ends_only_the_session_can_receive_the_answer() {
    let state = state();
    session(&state, "q1").await;
    let (token, _) = state.tokens().issue("q1", "report").unwrap().unwrap();
    client_question(&state);
    let report = json!({"session_id":"q1", "instance":INSTANCE, "form":{
        "id":1,"original":"Which target?", "input":{"choices":["Desktop","Phone"]}
    }});
    let (status, _) = post(&state, wrapper(), &token, "/v2/question/timed", &report).await;
    assert_eq!(status, StatusCode::OK);
    let need = read(&state).remove(0);
    assert_eq!(need.reply, wire::Reply::Pane);
    assert_eq!(need.kind, NeedKind::CheckSession);
    assert!(!need.text.contains("answer"));
}

// [queue.answer-once]
#[tokio::test]
async fn session_question_returns_only_the_persons_reply_to_the_calling_hook() {
    let state = state();
    session(&state, "native-test").await;
    let (_, agent) = state
        .tokens()
        .issue("native-test", "report")
        .unwrap()
        .unwrap();
    let path = "/v2/question/ask";
    let request = json!({"prompt":"Which targets?","labels":["Phone","Desktop"],"many":true});
    let call = post(&state, wrapper(), &agent, path, &request);
    let person = async {
        let item = until(&state, |ns| !ns.is_empty()).await.remove(0);
        assert_eq!(item.text, "Which targets?");
        assert!(matches!(item.reply, wire::Reply::Several { .. }));
        let send = |given| answer(&state, item.id.clone(), item.seen.clone(), given);
        assert!(send(Given::One(ALLOW.into())).await.is_err());
        assert!(
            send(Given::Several(vec!["0".into(), "0".into()]))
                .await
                .is_err()
        );
        assert!(
            send(Given::Several(vec!["0".into(), "1".into()]))
                .await
                .is_ok()
        );
        assert!(send(Given::Several(vec!["0".into()])).await.is_err());
    };
    let hook = async {
        let (status, body) = call.await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            json!(["Phone", "Desktop"])
        );
    };
    tokio::join!(hook, person);
    assert!(read(&state).is_empty());
}

// [queue.person-answers] [queue.changed]
#[tokio::test]
async fn opencode_needs_a_wrapper_and_a_separate_persons_permission() {
    let state = state();
    let session = "opencode-test";
    state
        .adopt_session(AdoptSessionRequest {
            pid: std::process::id(),
            host_id: Some(state.host_id().clone()),
            session_id: SessionId(session.into()),
            account_id: AccountId("opencode".into()),
            provider: ProviderKind::Claude,
            cwd: "/w".into(),
            rex_session: None,
            rex_block: None,
            native_session_id: None,
        })
        .await
        .unwrap();
    let (token, agent) = state.tokens().issue(session, "report").unwrap().unwrap();
    let path = vapor_notify::question::OPENCODE;
    let open = vapor_notify::question::OpenCode::PermitQuestion;
    assert_eq!(
        post(&state, wrapper(), &agent, path, &open).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(&state, Peer::Process(u32::MAX), &token, path, &open)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let show = post(&state, wrapper(), &token, path, &open);
    let person = async {
        let n = until(&state, |ns| !ns.is_empty()).await.remove(0);
        assert_eq!(n.kind, NeedKind::Permission);
        assert_eq!(labels(&n.reply), ["Allow once", "Decline"]);
        assert!(
            answer(
                &state,
                n.id.clone(),
                n.seen.clone(),
                Given::Text("Allow once".into())
            )
            .await
            .is_err()
        );
        assert!(
            answer(&state, n.id, n.seen, Given::One("0".into()))
                .await
                .is_ok()
        );
    };
    let response = async {
        let (status, body) = show.await;
        assert_eq!(status, StatusCode::OK);
        let selection: vapor_notify::question::Selection = serde_json::from_slice(&body).unwrap();
        assert_eq!(selection.values, ["Allow once"]);
        let confirming = read(&state).remove(0);
        assert_eq!(confirming.kind, NeedKind::CheckSession);
        assert!(labels(&confirming.reply).is_empty());
        let receipt = vapor_notify::question::OpenCode::Receipt {
            id: selection.id,
            accepted: true,
        };
        assert_eq!(
            post(&state, wrapper(), &token, path, &receipt).await.0,
            StatusCode::OK
        );
        assert_eq!(
            post(&state, wrapper(), &token, path, &receipt).await.0,
            StatusCode::GONE
        );
    };
    tokio::join!(response, person);
    assert!(read(&state).is_empty());
}

// [queue.changed] [usage.forecast] The hook's connection can outlive its
// session. While the hook is waiting, the wrapper can still say Working.
#[tokio::test]
async fn a_native_question_disappears_when_its_worker_is_dismissed() {
    let state = state();
    let id = session(&state, "worker").await;
    prompts(&state, "worker", None);
    let (_, agent) = state.tokens().issue("worker", "report").unwrap().unwrap();
    let field = json!({"prompt":"Which target?","labels":["Desktop","Phone"],"many":false});
    let path = vapor_notify::question::ASK;
    let mut call = Box::pin(post(&state, wrapper(), &agent, path, &field));
    let shown = tokio::select! {
        _ = &mut call => panic!("the hook returned before the person answered"),
        mut items = until(&state, |ns| !ns.is_empty()) => items.remove(0),
    };
    assert_eq!(shown.session.as_deref(), Some(id.as_str()));
    assert_eq!(
        state.get_task(&id).unwrap().state,
        vapor_proto::TaskState::Working
    );
    assert_eq!(waiting_sessions(&state), Some(HashSet::from([id.clone()])));
    assert!(state.dismiss_task(&id).await.unwrap());
    assert_eq!(waiting_sessions(&state), Some(HashSet::new()));
    assert!(read(&state).is_empty());
    let late = answer(&state, shown.id, shown.seen, Given::One("0".into())).await;
    assert_eq!(late.unwrap_err().0, Refusal::Changed);
    assert_eq!(call.await.0, StatusCode::GONE);
}

// [queue.answer-once]
#[tokio::test]
async fn independent_questions_disappear_on_disconnect_and_cannot_exchange_answers() {
    let state = state();
    session(&state, "same").await;
    let (_, agent) = state.tokens().issue("same", "report").unwrap().unwrap();
    let path = vapor_notify::question::ASK;
    let item = json!({"prompt":"Which target?","labels":["Desktop","Phone"],"many":false});
    let mut first = Box::pin(post(&state, wrapper(), &agent, path, &item));
    let mut second = Box::pin(post(&state, wrapper(), &agent, path, &item));
    let both = tokio::select! {
        _=&mut first=>panic!("first returned before the person answered"),
        _=&mut second=>panic!("second returned before the person answered"),
        all=until(&state,|ns|ns.len()==2)=>all,
    };
    assert_ne!(both[0].seen, both[1].seen);
    assert!(
        answer(
            &state,
            both[0].id.clone(),
            both[1].seen.clone(),
            Given::One("0".into())
        )
        .await
        .is_err()
    );
    drop(first);
    let mut left = read(&state);
    assert_eq!(left.len(), 1);
    let n = left.remove(0);
    assert!(
        answer(&state, n.id, n.seen, Given::One("1".into()))
            .await
            .is_ok()
    );
    let (status, data) = second.await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(data, br#"["Phone"]"#);
    assert!(read(&state).is_empty());
}

// [shepherd.disk] A session can't submit a plan or change the person's schedule,
// even with a copy of the local credential.
#[tokio::test]
async fn reclaim_requires_the_person_outside_a_session() {
    use vapor_proto::reclaim::{Action, Project, Report};
    let state = state();
    session(&state, "s1").await;
    let project = Project {
        directory: "/checkout".into(),
        idle_days: 7,
        worktrees: false,
    };
    for action in [
        Action::Preview {
            project: project.clone(),
        },
        Action::Apply {
            project: project.clone(),
            plan: "a".repeat(64),
        },
        Action::Schedule {
            project: Project {
                worktrees: true,
                ..project.clone()
            },
            plan: "c".repeat(64),
            below_bytes: u64::MAX,
        },
        Action::Schedule {
            project,
            plan: "b".repeat(64),
            below_bytes: 123,
        },
        Action::Pause { directory: None },
        Action::Automatic {
            directory: None,
            paused: false,
        },
        Action::Status,
    ] {
        let body = HomeRequest::Reclaim { action };
        for peer in [wrapper(), Peer::Unknown] {
            assert_eq!(
                post(&state, peer, "person", ACT, &body).await.0,
                StatusCode::FORBIDDEN
            );
        }
    }
    let body = HomeRequest::Reclaim {
        action: Action::Status,
    };
    let (status, reply) = post(&state, OUTSIDE, "person", ACT, &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<HomeReply>(&reply).unwrap(),
        HomeReply::Reclaim {
            report: Box::new(Report::Status {
                shepherd: false,
                automatic: Default::default(),
                schedules: vec![],
                last_apply: None,
                worktree_history: vec![],
            })
        }
    );
}
