// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::super::read;
use super::*;
use crate::rex_link::tests::{FakeRex, groups, tab, until, willing};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use vapor_proto::home::Rex;

/// A program that answers for Vapor Browser, and what it was asked.
async fn browser(
    answer: impl Fn(&Value) -> Value + Clone + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<Value>>>) {
    let asked = Arc::<Mutex<Vec<Value>>>::default();
    let heard = asked.clone();
    let rpc = async move |Json(ask): Json<Value>| {
        let reply = answer(&ask);
        heard.lock().unwrap().push(ask);
        Json(reply)
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new().route("/rpc", post(rpc));
    tokio::spawn(async move { axum::serve(listener, app).await });
    (port, asked)
}

fn daemon() -> DaemonState {
    DaemonState::new(Default::default(), None, None)
}

async fn login(state: &DaemonState, id: &str, provider: &str) {
    let login = json!({
        "id": id, "label": "work", "provider": provider, "readiness": "ready",
        "active_sessions": 0, "active_frontier_sessions": 0, "supports_images": true,
    });
    let login = serde_json::from_value(login).unwrap();
    state.upsert_account(login).await.unwrap();
}

/// The only item, and the names of its answers. One that opens a window has a `+`.
fn only(state: &DaemonState) -> (Need, Vec<String>) {
    let [item] = &read(state)[..] else {
        panic!("one item")
    };
    let wire::Reply::One { answers } = &item.reply else {
        panic!("{:?}", item.reply)
    };
    let answers = answers.iter().map(|answer| {
        let opens = if answer.opens { "+" } else { "" };
        format!("{opens}{}", answer.label)
    });
    (item.clone(), answers.collect())
}

async fn press(state: &DaemonState, item: &Need, answer: &str) -> Reply {
    let given = Given::One(answer.into());
    super::super::answer(state, item.id.clone(), item.seen.clone(), given).await
}

/// Waits until the item's words change.
async fn told(state: &DaemonState, before: &Need) -> (Need, Vec<String>) {
    let mut changes = state.home_signal().subscribe();
    loop {
        let now = only(state);
        if now.0.text != before.text {
            return now;
        }
        changes.changed().await.unwrap();
    }
}

// [queue.changed] [queue.next] [queue.person-answers]
#[tokio::test]
async fn a_step_in_the_browser_opens_for_its_own_item_and_the_item_stays_until_it_is_done() {
    let state = daemon();
    state.browser_fixture(true).await;
    let (item, answers) = only(&state);
    assert_eq!(item.kind, NeedKind::SignIn);
    assert_eq!(item.text, "Continue in Vapor Browser.");
    assert_eq!(answers, ["+Open browser"]);
    assert_eq!(item.seen, "a".repeat(64));

    let (port, asked) = browser(|_| json!({"ok": true, "data": true})).await;
    state.browser_stand_in(port);
    let other = Need {
        seen: "b".repeat(64),
        ..item.clone()
    };
    assert_eq!(press(&state, &other, OPEN).await, Err(changed()));
    assert!(asked.lock().unwrap().is_empty());

    assert_eq!(press(&state, &item, OPEN).await, Ok(HomeReply::Done));
    let ask = json!({"focusSessionRequest": {
        "link": {"sessionId": "wrapper"}, "requestId": item.seen,
    }});
    assert_eq!(*asked.lock().unwrap(), [ask]);
    assert_eq!(only(&state).0, item);

    state.browser_fixture(false).await;
    assert!(read(&state).is_empty());
}

// [queue.changed]
#[tokio::test]
async fn the_browser_must_confirm_that_it_showed_the_page() {
    for reply in [json!({"ok":true}), json!({"ok":true, "data":false})] {
        let state = daemon();
        state.browser_fixture(true).await;
        let (item, _) = only(&state);
        let (port, _) = browser(move |ask| {
            if ask.get("sessionNeeds").is_some() {
                json!({"ok":true, "data":[]})
            } else {
                reply.clone()
            }
        })
        .await;
        state.browser_stand_in(port);
        assert_eq!(press(&state, &item, OPEN).await, Err(changed()));
    }
}

// [queue.changed]
#[tokio::test]
async fn a_browser_that_cannot_show_the_step_leaves_the_session() {
    let away = Err(No::new(Refusal::Failed, AWAY));
    let state = daemon();
    state.browser_fixture(true).await;
    let (item, _) = only(&state);
    // There is no browser.
    assert_eq!(press(&state, &item, OPEN).await, away);
    assert!(item.session.is_some());

    // An old one doesn't know the call, but the step still waits there.
    fn old(ask: &Value) -> Value {
        let step = json!({
            "link": {"sessionId": "wrapper"}, "kind": "handoff", "shared": true,
            "requestId": "a".repeat(64),
        });
        match ask.get("sessionNeeds") {
            Some(_) => json!({"ok": true, "data": [step]}),
            None => json!({"ok": false, "error": "Unknown request."}),
        }
    }
    let (port, _) = browser(old).await;
    state.browser_stand_in(port);
    assert_eq!(press(&state, &item, OPEN).await, away);

    // Someone finished the step a moment ago.
    let state = daemon();
    state.browser_fixture(true).await;
    let (item, _) = only(&state);
    let (port, _) = browser(|ask| match ask.get("sessionNeeds") {
        Some(_) => json!({"ok": true, "data": []}),
        None => json!({"ok": false, "error": "The page changed."}),
    })
    .await;
    state.browser_stand_in(port);
    assert_eq!(press(&state, &item, OPEN).await, Err(changed()));
}

// [queue.next]
#[tokio::test]
async fn an_expired_sign_in_opens_its_pane_and_waits_for_the_login() {
    let fake = FakeRex::new();
    let state = fake.daemon();
    login(&state, "codex:work", "codex").await;
    let ours = json!({"id": "made-Sessions", "name": "Sessions", "tabs": [tab("w-9", "b-new")]});
    let rex = fake.serve(json!([groups()[0], ours]), willing);
    until(&state, Rex::Connected).await;
    let account = state.account(&AccountId("codex:work".into())).await;
    items::sign_in_needed(&state, &account.unwrap());

    let (item, answers) = only(&state);
    assert_eq!(answers, ["+Sign in", "Dismiss"]);
    let old = Need {
        seen: "1".into(),
        ..item.clone()
    };
    assert_eq!(press(&state, &old, RENEW_ACTION).await, Err(changed()));
    _ = press(&state, &item, RENEW_ACTION).await;
    let commands: Vec<_> = {
        let asked = rex.lock().unwrap();
        let opened = asked.iter().filter(|ask| ask["run"] == "open");
        opened.map(|ask| ask["command"].to_string()).collect()
    };
    assert!(
        matches!(&commands[..], [one] if one.contains("codex:work")),
        "{commands:?}"
    );
    // It ends when a probe finds the login ready, or when the person dismisses it.
    assert_eq!(only(&state).0, item);
    assert_eq!(press(&state, &item, "dismiss").await, Ok(HomeReply::Done));
    assert!(read(&state).is_empty());
}

#[tokio::test]
async fn a_renewal_that_fails_says_why_and_offers_the_other_way() {
    let state = daemon();
    login(&state, "claude:work", "claude").await;
    let id = AccountId("claude:work".into());
    let soon = DaemonState::now_secs() + 86_400;
    claude_login::notify(&state, &id, "work", soon, None);
    let (item, answers) = only(&state);
    assert_eq!(answers, ["+Renew sign-in", "Dismiss"]);

    // This login has no folder here, so the renewal ends before it needs a browser.
    state
        .note_claude_logins(vec![(id.clone(), Some(soon.into()))])
        .await;
    assert_eq!(
        press(&state, &item, RENEW_ACTION).await,
        Ok(HomeReply::Done)
    );
    let (item, answers) = told(&state, &item).await;
    assert_eq!(answers, ["+Renew sign-in", "+Sign in again…", "Dismiss"]);
    assert!(
        item.text
            .ends_with("Vapor can't renew this sign-in by itself."),
        "{}",
        item.text
    );
}

#[tokio::test]
async fn a_switch_of_the_one_antigravity_place_starts_in_the_queue() {
    let state = daemon();
    login(&state, "antigravity:work", "antigravity").await;
    let id = AccountId("antigravity:work".into());
    slot_switch::notify_switch_needed(&state, &id, "work", "Sign in to Google first.");
    let (item, answers) = only(&state);
    assert_eq!(answers, ["+Sign in", "Dismiss"]);
    assert_eq!(press(&state, &item, OPEN).await, Ok(HomeReply::Done));
    let (item, _) = told(&state, &item).await;
    assert!(item.text.contains("before switching"), "{}", item.text);
}
