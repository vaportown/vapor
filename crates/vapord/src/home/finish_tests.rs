// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use crate::http::Peer;
use crate::rex_link::tests::{FakeRex, groups, list, reported, runs, until};
use axum::{body::Body, extract::ConnectInfo, http::Request};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use vapor_proto::{
    AccountId, SessionId,
    home::{Rex, SessionState},
    work::COMPLETE,
};
use vapor_providers::connections::{Edit, edit};
use vapor_store::landings::{LandingSave, NewLanding};

const ANSWER: &str = "All requested work is complete. I verified the published build.";
const NATIVE: &str = "01a29d31-8d00-7000-8000-000000000001";

/// The pane opens behind a second tab. Only the guarded request can close it.
async fn opened(fake: &FakeRex) -> (DaemonState, crate::rex_link::tests::Asked) {
    opened_with(fake, || {}).await
}

async fn opened_with(
    fake: &FakeRex,
    mut closing: impl FnMut() + Send + 'static,
) -> (DaemonState, crate::rex_link::tests::Asked) {
    let state = actions::tests::daemon(fake).await;
    let pid = std::process::id();
    let asked = fake.serve(json!([]), move |ask| {
        let pane = json!({"group":"s-1","block":"b-1"});
        Some(match ask["run"].as_str()? {
            "group" => json!({"done":{"group":"s-1"}}),
            "open" => json!({"done":pane,"session_pane":pane,"layout":{"groups":groups()}}),
            "finish" if ask["clock"] == true => json!({"done":{"at":12.5}}),
            "finish"
                if ask["at"] == 12.5
                    && ask["group"] == "s-1"
                    && ask["tab"] == "w-1"
                    && ask["block"] == "b-1"
                    && ask["pid"] == pid =>
            {
                closing();
                let mut after = groups();
                after[0]["tabs"].as_array_mut().unwrap().remove(0);
                json!({"done":{"closed":true},"layout":{"groups":after}})
            }
            _ => json!({"no":"unexpected request"}),
        })
    });
    until(&state, Rex::Connected).await;
    let project = state.effective_home_dir().join("app");
    std::fs::create_dir_all(&project).unwrap();
    let folder = project.to_str().unwrap().to_owned();
    let pane = rex_link::NewPane {
        key: "one".into(),
        group: rex_link::OurGroup::Sessions,
        title: "Ship".into(),
        folder: folder.clone(),
        command: vec!["vapor".into()],
        instead: None,
        closes: rex_link::Closes::Never,
    };
    {
        let _turn = state.session_turn().lock().await;
        rex_link::open(&state, pane).await.unwrap();
    }
    rex_link::appears(&state, "b-1").await;

    let mut task = sessions::tests::task("one");
    let wrapper = SessionId("wrapper".into());
    task.cwd = folder;
    task.state = TaskState::Idle;
    task.pid = Some(pid);
    task.host_id = Some(state.host_id().clone());
    task.session_id = Some(wrapper.clone());
    task.rex_block = Some("b-1".into());
    task.rex_session = "s-1".into();
    task.account_id = Some(AccountId("claude:a".into()));
    task.prompt = "Ship and verify".into();
    task.facets
        .insert("vapor.initial_provider".into(), true.into());
    task.facets.insert(
        NATIVE_SESSION_FACET.into(),
        json!({"id":NATIVE,"account_id":"claude:a","provider":"claude"}),
    );
    let profile = state.effective_home_dir().join("logins/claude");
    let path = vapor_providers::claude::conversation_path(&profile, &task.cwd, NATIVE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let request = json!({"type":"user","message":{"role":"user","content":task.prompt}});
    let reply = json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":ANSWER}]}});
    std::fs::write(path, format!("{request}\n{reply}\n")).unwrap();
    state.hold_tasks().upsert(task);
    state
        .register_wrapper(&wrapper, Some(state.host_id()), pid)
        .await
        .unwrap();
    (state, asked)
}

// [sessions.open] A new wait must have a live recipient. A refused close
// returns the pane to its wrapper, but a confirmed close can precede exit.
#[tokio::test]
async fn a_finish_reserves_the_session_for_monitor_and_inbox_writers() {
    use vapor_store::landings::Queued;

    for confirmed in [false, true] {
        let fake = FakeRex::new();
        let (state, _asked) = opened(&fake).await;
        let (_, session) = state.tokens().issue("wrapper", "report").unwrap().unwrap();
        let router = crate::http::router(state.clone());
        let register = || {
            let timer = json!({
                "session_id":"one", "target":{"kind":"timer"}, "interval_secs":300,
                "max_checks":1, "label":"Release", "prompt":"Check the release."
            });
            let request = Request::post("/v1/monitors")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {session}"))
                .body(Body::from(timer.to_string()))
                .unwrap();
            router.clone().oneshot(request)
        };
        let messages = |expected| {
            let notice = state.queue_session_message("one", "shepherd/release", "Check the build.");
            let message = state.queue_session_message_with_meta(
                "wrapper",
                "msg/release/1",
                "Check the release.",
                Default::default(),
            );
            assert_eq!(notice.unwrap(), expected);
            assert_eq!(message.unwrap(), expected);
        };

        let task = state.get_task("one").unwrap();
        let pane = state.reserve_finish(&task).unwrap();
        assert_eq!(register().await.unwrap().status(), StatusCode::CONFLICT);
        messages(Queued::NoSession);
        if confirmed {
            state.change_session("one", |t| mark(t, 10, [1; 32])).await;
        }
        drop(pane);

        let status = register().await.unwrap().status();
        if confirmed {
            assert!(!status.is_success());
            messages(Queued::NoSession);
        } else {
            assert_eq!(status, StatusCode::CREATED);
            messages(Queued::Queued);
        }
    }
}

fn proposal(token: &str, proof: [u8; 32]) -> Request<Body> {
    let body = Finish {
        asked: Sha256::digest(b"Ship and verify").into(),
        digest: proof,
        observed_ms: crate::events_v2::now().millis(),
        reviewed: true,
    };
    let mut request = Request::post(COMPLETE)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(Peer::Process(std::process::id())));
    request
}

// [sessions.open] Closing the pane can disconnect the wrapper before Rex replies.
#[tokio::test]
async fn a_disconnected_wrapper_cannot_drop_an_accepted_close() {
    let fake = FakeRex::new();
    let (sent, mut closing) = tokio::sync::mpsc::unbounded_channel();
    let (resume, paused) = std::sync::mpsc::channel();
    let (state, asked) = opened_with(&fake, move || {
        sent.send(()).unwrap();
        let _ = paused.recv();
    })
    .await;
    let (wrapper, _) = state.tokens().issue("wrapper", "report").unwrap().unwrap();
    crate::settings::set(&state, [(Setting::CloseFinished, true)].into(), false)
        .await
        .unwrap();
    let digest = Sha256::digest(ANSWER.as_bytes()).into();
    let request = crate::http::router(state.clone()).oneshot(proposal(&wrapper, digest));
    // Drop the HTTP future as soon as the second command reaches Rex.
    tokio::select! {
        reply = request => panic!("unexpected response: {:?}", reply.unwrap().status()),
        signal = closing.recv() => assert_eq!(signal, Some(())),
    }
    let busy = state.admit_delivery("one", Some("wrapper")).is_none();
    resume.send(()).unwrap();
    let _turn = state.session_turn().lock().await;
    assert!(busy, "work was admitted while the pane was closing");
    let closed = state.get_task("one").unwrap();
    assert_eq!(receipt(&closed).unwrap().1, digest);
    assert_eq!(sessions::state_of(&closed), SessionState::Done);
    assert_eq!(runs(&list(&asked)), ["group", "open", "finish", "finish"]);
}

// [sessions.open] [sessions.live] An answer alone cannot clear a pull request
// in CI. After it merges, a fresh report can close the exact pane once.
#[tokio::test]
async fn a_verified_finish_waits_for_landing_and_needs_the_original_wrapper() {
    let fake = FakeRex::new();
    let (state, asked) = opened(&fake).await;
    let (wrapper, session) = state.tokens().issue("wrapper", "report").unwrap().unwrap();
    let digest: [u8; 32] = Sha256::digest(ANSWER.as_bytes()).into();
    let router = crate::http::router(state.clone());
    let propose = |token: &str, proof: [u8; 32]| router.clone().oneshot(proposal(token, proof));
    assert_eq!(
        propose(&wrapper, digest).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    crate::settings::set(&state, [(Setting::CloseFinished, true)].into(), false)
        .await
        .unwrap();
    assert_eq!(
        propose(&session, digest).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        propose(&wrapper, [0; 32]).await.unwrap().status(),
        StatusCode::CONFLICT
    );

    // OpenCode currently has no trusted blank-editor observation. A matching
    // conversation in the wrapped client's format cannot grant that evidence.
    let mut oc = state.get_task("one").unwrap();
    let pid = std::process::id();
    assert!(eligible(&state, &oc, "wrapper", pid));
    oc.account_id = Some(AccountId(crate::home::models::OPENCODE.into()));
    assert!(!eligible(&state, &oc, "wrapper", pid));

    let db = state.vapor_store().unwrap();
    let watching = NewLanding {
        id: "landing",
        host: &state.host_id().0,
        repo: "example/repo",
        pr: 8,
        url: "https://github.com/example/repo/pull/8",
        merge: false,
        merge_method: "squash",
        upgrade_merge: false,
        preserve_merge: false,
        phase: "checking",
        state_json: "{}",
        session: Some(("one", Some("wrapper"))),
    };
    db.landing_register(&watching, 10).unwrap();
    // A watch must retain its recipient throughout a refused finish.
    assert!(
        state
            .reserve_finish(&state.get_task("one").unwrap())
            .is_none()
    );
    assert_eq!(
        propose(&wrapper, digest).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(runs(&list(&asked)), ["group", "open"]);
    assert!(receipt(&state.get_task("one").unwrap()).is_none());
    let merged = LandingSave {
        id: watching.id,
        phase: "merged",
        head_sha: None,
        merge_sha: None,
        state_json: "{}",
        next_poll: None,
    };
    assert!(db.landing_save(&merged, 11).unwrap());
    assert_eq!(
        db.session_can_finish(&state.host_id().0, "one", "wrapper"),
        Ok(true)
    );
    let views = &state.home_signal().looks;
    let _eyes = views.open(None, "screen".into());
    let mut view = recent::View {
        tiles: vec!["one".into()],
        detail: true,
        ..Default::default()
    };
    views.update(None, view.clone(), None);
    assert_eq!(
        propose(&wrapper, digest).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    view.detail = false;
    view.drafts.push("one".into());
    views.update(None, view.clone(), None);
    assert_eq!(
        propose(&wrapper, digest).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    view.drafts.clear();
    views.update(None, view, None);

    // [prompt.choice] A folder rule can change during a session. Keep the
    // pane open if the person would be unable to reopen it on this login.
    let home = state.effective_home_dir();
    let path = home.join("app");
    let selected = actions::tests::add_connection(&home, "work", "Tools");
    edit(
        &home,
        Edit::Bind {
            id: selected.id,
            path: path.clone(),
        },
    )
    .unwrap();
    assert!(state.allow_subscriptions().is_ok());
    assert_eq!(
        propose(&wrapper, digest).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    edit(&home, Edit::Unbind(path)).unwrap();
    state.connections_only_for_test(true);
    assert_eq!(
        propose(&wrapper, digest).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    state.connections_only_for_test(false);
    assert_eq!(runs(&list(&asked)), ["group", "open"]);

    assert_eq!(
        propose(&wrapper, digest).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    reported(&state, || {
        rex_link::layout(&state).is_some_and(|l| l.pane("b-1").is_none())
    })
    .await;
    let closed = state.get_task("one").unwrap();
    assert_eq!(receipt(&closed).unwrap().1, digest);
    assert_eq!(sessions::state_of(&closed), SessionState::Done);
    assert!(
        !serde_json::to_string(&closed.facets)
            .unwrap()
            .contains(ANSWER)
    );
    assert_eq!(
        propose(&wrapper, digest).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(runs(&list(&asked)), ["group", "open", "finish", "finish"]);
}
