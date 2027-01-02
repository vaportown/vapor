// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::super::read;
use super::*;
use crate::rex_link::tests::{FakeRex, groups, tab, until, willing};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use vapor_proto::home::Rex;

/// A program that answers for Vapor Browser, and what it was asked.
async fn browser(
    answer: impl Fn(&Value) -> Value + Clone + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<Value>>>) {
    browser_reply(move |ask| (axum::http::StatusCode::OK, Json(answer(ask)))).await
}

async fn browser_reply(
    answer: impl Fn(&Value) -> (axum::http::StatusCode, Json<Value>) + Clone + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<Value>>>) {
    let asked = Arc::<Mutex<Vec<Value>>>::default();
    let heard = asked.clone();
    let rpc = async move |Json(ask): Json<Value>| {
        let reply = answer(&ask);
        heard.lock().unwrap().push(ask);
        reply
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = Router::new().route("/rpc", post(rpc));
    tokio::spawn(async move { axum::serve(listener, app).await });
    (port, asked)
}

// [queue.next] Check the wire format at the browser boundary, including its
// original HTTP 400 reply for commands it doesn't understand.
#[tokio::test]
async fn a_sign_in_requires_the_same_browser_handoff_or_the_legacy_show_command() {
    use SignInError::{Cancelled, Gone, Unavailable};
    use axum::http::StatusCode;
    use vapor_providers::browser::{
        BrowserTransport, HttpBrowserClient, SignInError, SignInWindow,
    };

    for (mode, expected) in [
        ("waiting", Ok(())),
        ("returned", Ok(())),
        ("old", Ok(())),
        ("first reused", Err(Gone)),
        ("old reused", Err(Gone)),
        ("cancelled", Err(Cancelled)),
        ("other", Err(Gone)),
        ("stale", Err(Gone)),
        ("closed", Err(Gone)),
        ("replaced", Err(Gone)),
        ("busy", Err(Unavailable)),
        ("unknown", Err(Unavailable)),
        ("rejected", Err(Unavailable)),
    ] {
        let listed = Arc::new(AtomicBool::new(false));
        let (port, calls) = browser_reply(move |ask| {
            let ok = |data| (StatusCode::OK, Json(json!({"ok":true,"data":data})));
            let error = |message| {
                (
                    if ask.get("presentWindow").is_some() {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::OK
                    },
                    Json(json!({"ok":false, "error":message})),
                )
            };
            if ask.get("openTab").is_some() {
                return ok(json!({"tabId":"tab-1","profile":"work"}));
            }
            if ask.get("listTabs").is_some() {
                let profile = if mode == "first reused"
                    || (mode == "old reused" && listed.swap(true, Ordering::Relaxed))
                {
                    "other"
                } else {
                    "work"
                };
                return ok(json!([{"tabId":"tab-1","profile":profile}]));
            }
            if let Some(show) = ask.get("presentWindow") {
                match mode {
                    "old" | "old reused" => return error("Invalid DaemonCommand JSON: unknown"),
                    "rejected" => return error("Refused private-url"),
                    _ => {}
                }
                let profile = if mode == "other" { "other" } else { "work" };
                let focus = show["now"] == true;
                let token = if mode == "returned" && focus {
                    "new"
                } else {
                    "one"
                };
                let shown = if focus {
                    "shown"
                } else {
                    "waitingForTypingPause"
                };
                return ok(json!({
                    "tabId":"tab-1", "profile":profile, "waitToken":token,
                    "presentation":{"mode":shown}
                }));
            }
            if ask.get("awaitHandoff").is_some() {
                let status = match mode {
                    "cancelled" => "cancelled",
                    "returned" => "done",
                    "unknown" => "unknown",
                    "closed" => return error("Tab 'tab-1' does not exist."),
                    "replaced" => return error("This handoff ended: another request replaced it."),
                    "busy" => return error("Try later: private-url"),
                    _ => "needsYou",
                };
                let token = if mode == "stale" { "two" } else { "one" };
                return ok(json!({"tabId":"tab-1","status":status,"waitToken":token}));
            }
            ok(json!({}))
        })
        .await;
        let result = crate::blocking::run(move || {
            let client = HttpBrowserClient::new(&format!("http://127.0.0.1:{port}"), None);
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let tab = client
                .open_sign_in_tab("https://example.org", "work", end)
                .unwrap();
            let mut page = SignInWindow::show(&client, &tab, "Sign in", false, end)?;
            page.reopen(&client, end)
        })
        .await
        .unwrap();
        let calls = calls.lock().unwrap();
        assert_eq!(result, expected, "{mode}");
        assert!(calls[0].get("openTab").is_some());
        let calls = &calls[1..];
        assert_eq!(calls[0], json!({"listTabs":{"profile":"work"}}));
        if mode == "first reused" {
            assert_eq!(calls.len(), 1);
            continue;
        }
        let calls = &calls[1..];
        let present = |focus| json!({"presentWindow":{"tabId":"tab-1","message":"Sign in","claim":false,"now":focus}});
        assert_eq!(calls[0], present(false));
        match mode {
            "old" | "old reused" => {
                assert_eq!(calls[2], json!({"listTabs":{"profile":"work"}}));
                let shown = calls.iter().filter(|c| c["showWindow"]["visible"] == true);
                assert_eq!(shown.count(), if mode == "old" { 2 } else { 1 });
            }
            "other" | "rejected" => assert_eq!(calls.len(), 1),
            "busy" | "unknown" => {
                assert_eq!(calls.len(), 3);
                assert!(calls[1].get("awaitHandoff").is_some());
                assert_eq!(calls[1], calls[2]);
            }
            _ => {
                assert_eq!(
                    calls[1],
                    json!({"awaitHandoff":{"tabId":"tab-1","token":"one","timeoutSecs":0}})
                );
                assert_eq!(calls.get(2), result.is_ok().then_some(&present(true)));
            }
        }
    }
}

// [queue.changed] A browser restart can reuse both the profile and the tab number.
#[tokio::test]
async fn a_sign_in_checks_the_identity_from_open_tab_before_showing_it() {
    use vapor_providers::browser::{
        BrowserTransport, HttpBrowserClient, SignInError, SignInWindow,
    };
    for (opened, listed, expected) in [
        (Some("initial"), Some("different"), Err(SignInError::Gone)),
        (Some("initial"), None, Err(SignInError::Gone)),
        (Some("initial"), Some("initial"), Ok(())),
        (None, None, Ok(())),
    ] {
        let (port, calls) = browser(move |ask| {
            let mut tab = json!({"tabId":"1","profile":"work"});
            if ask.get("openTab").is_some() {
                if let Some(id) = opened {
                    tab["sessionId"] = id.into();
                }
                return json!({"ok":true,"data":tab});
            }
            if ask.get("listTabs").is_some() {
                if let Some(id) = listed {
                    tab["sessionId"] = id.into();
                }
                return json!({"ok":true,"data":[tab]});
            }
            tab["waitToken"] = "fixture".into();
            tab["presentation"] = json!({"mode":"shown"});
            json!({"ok":true,"data":tab})
        })
        .await;
        let result = crate::blocking::run(move || {
            let client = HttpBrowserClient::new(&format!("http://127.0.0.1:{port}"), None);
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let tab = client
                .open_sign_in_tab("https://example.org", "work", end)
                .unwrap();
            SignInWindow::show(&client, &tab, "Sign in", false, end).map(|_| ())
        })
        .await
        .unwrap();
        assert_eq!(result, expected);
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls.iter().any(|rpc| rpc.get("presentWindow").is_some()),
            expected.is_ok()
        );
    }
}

fn daemon() -> DaemonState {
    DaemonState::new(Default::default(), None, None)
}

fn page(message: &str) -> SignInProgress {
    SignInProgress {
        message: message.into(),
        code_field: false,
        remaining: std::time::Duration::from_secs(300),
    }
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
    assert_eq!(answers, ["+Renew sign-in", "+Use Claude Code…", "Dismiss"]);

    // This login has no folder here, so the renewal ends before it needs a browser.
    state
        .note_claude_logins(vec![(id.clone(), Some(soon.into()))])
        .await;
    assert_eq!(
        press(&state, &item, RENEW_ACTION).await,
        Ok(HomeReply::Done)
    );
    let (item, answers) = told(&state, &item).await;
    assert_eq!(answers, ["+Renew sign-in", "+Use Claude Code…", "Dismiss"]);
    assert!(
        item.text
            .ends_with("Vapor can't renew this sign-in by itself."),
        "{}",
        item.text
    );
}

// [queue.changed] [queue.next]
#[tokio::test]
async fn a_sign_in_can_return_only_to_the_google_page_that_asked() {
    let state = daemon();
    let id = AccountId("antigravity:work".into());
    login(&state, &id.0, "antigravity").await;
    slot_switch::notify_switch_needed(&state, &id, "work", "Sign in to Google first.");
    let (old, _) = only(&state);
    let key = format!("{}{}", slot_switch::KEY_PREFIX, id.0);
    let waiting = SignIn::begin(&state, key.clone()).unwrap();
    waiting.show(
        page("Enter any code on Google’s page in Vapor Browser."),
        || panic!("already requested"),
    );
    let (first, answers) = only(&state);
    assert_eq!(answers, ["+Open browser", "Cancel sign-in"]);
    assert_eq!(old.id, first.id);
    assert_eq!(press(&state, &old, OPEN).await, Err(changed()));
    assert!(!waiting.again());
    assert_eq!(press(&state, &first, OPEN).await, Ok(HomeReply::Done));
    assert!(waiting.again());
    assert!(!waiting.again());
    assert_eq!(only(&state).0, first);
    drop(waiting);
    let next = SignIn::begin(&state, key).unwrap();
    next.show(page(&first.text), || panic!("already requested"));
    let (second, _) = only(&state);
    assert_ne!(second.seen, first.seen);
    assert_eq!(press(&state, &first, CANCEL).await, Err(changed()));
    assert!(!next.cancelled());
    assert_eq!(press(&state, &second, CANCEL).await, Ok(HomeReply::Done));
    assert!(next.cancelled());
    assert_eq!(press(&state, &second, OPEN).await, Err(changed()));
    assert!(!next.again());
}

// [queue.next] [queue.changed] A different page in the same renewal changes
// the instructions without restarting the clock or losing a pending action.
#[tokio::test]
async fn the_sign_in_instructions_follow_the_page_without_restarting_the_renewal() {
    let state = daemon();
    let id = AccountId("claude:work".into());
    login(&state, &id.0, "claude").await;
    let waiting = SignIn::begin(&state, format!("{}{}", claude_login::KEY_PREFIX, id.0)).unwrap();
    waiting.show(page("Sign in."), || {
        claude_login::notify(&state, &id, "work", DaemonState::now_secs() + 86400, None);
    });
    let (initial, _) = only(&state);
    assert_eq!(press(&state, &initial, OPEN).await, Ok(HomeReply::Done));
    let field = || SignInProgress {
        code_field: true,
        remaining: std::time::Duration::from_secs(30),
        ..page("Paste the code in Claude’s form.")
    };
    waiting.show(field(), || panic!("same renewal"));
    let (updated, answers) = only(&state);
    assert_eq!(updated.text, "Paste the code in Claude’s form.");
    assert_eq!(answers, ["+Enter code…", "Cancel sign-in"]);
    assert_eq!(updated.id, initial.id);
    assert_eq!(updated.until, initial.until);
    assert_ne!(updated.seen, initial.seen);
    waiting.show(field(), || panic!("same field"));
    assert_eq!(only(&state).0, updated);
    assert!(waiting.again());
    assert_eq!(press(&state, &initial, CANCEL).await, Err(changed()));
    waiting.show(page("Go back to the form."), || panic!("same renewal"));
    let (link, answers) = only(&state);
    assert_eq!(answers, ["+Open browser", "Cancel sign-in"]);
    assert_eq!(link.until, initial.until);
    assert_eq!(press(&state, &updated, OPEN).await, Err(changed()));
    assert_eq!(press(&state, &link, CANCEL).await, Ok(HomeReply::Done));
    waiting.show(page("Sign in."), || panic!("cancelled"));
    assert!(waiting.cancelled());
    assert!(!waiting.again());
}

// [usage.actions] [queue.next]
#[tokio::test]
async fn a_sign_in_from_usage_returns_to_the_same_renewal() {
    let state = daemon();
    let id = AccountId("claude:work".into());
    login(&state, &id.0, "claude").await;
    let waiting = SignIn::begin(&state, format!("{}{}", claude_login::KEY_PREFIX, id.0)).unwrap();
    waiting.show(page("Sign in on Claude’s page."), || {
        claude_login::notify(&state, &id, "work", DaemonState::now_secs() + 86400, None);
    });
    assert_eq!(
        act(&state, id.0, LoginAct::SignIn).await,
        Ok(HomeReply::Done)
    );
    assert!(waiting.again());
}

// [queue.changed] Removing the login can race either side of the first prompt.
#[tokio::test]
async fn removing_a_google_login_retires_the_switch_and_its_window() {
    for opened in [true, false] {
        let state = daemon();
        let id = AccountId("antigravity:work".into());
        login(&state, &id.0, "antigravity").await;
        let key = format!("{}{}", slot_switch::KEY_PREFIX, id.0);
        let waiting = SignIn::begin(&state, key.clone()).unwrap();
        let prompt = || {
            waiting.show(page("Sign in to Google."), || {
                slot_switch::notify_switch_needed(&state, &id, "work", "Sign in to Google.");
            })
        };
        if opened {
            prompt();
            assert!(SignIn::has_request(&state, &key));
        }
        state.remove_account(&id, false).await.unwrap();
        prompt();
        assert!(waiting.cancelled());
        assert!(!SignIn::has_request(&state, &key));
        assert!(!SignIn::reopen(&state, &key));
    }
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
