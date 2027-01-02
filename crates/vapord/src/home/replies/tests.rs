// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.open] Synthetic client records under a disposable home directory.

use super::act;
use crate::home::HomeReply;
use crate::home::recent::tests::{
    Bed, OTHER, TALK, open_history, open_line, open_part, opencode_task, talks,
};
use serde_json::json;
use sha2::Digest;
use vapor_proto::home::replies::{Action, Key, Page};

fn path() -> String {
    format!(".claude/projects/-work-api/{TALK}.jsonl")
}

fn answer(bed: &Bed, text: &str) {
    bed.append(
        &path(),
        &json!({
            "type":"assistant","timestamp":"2026-12-22T10:00:00.001Z",
            "message":{"role":"assistant","stop_reason":"end_turn","content":text}
        }),
    );
}

async fn list(bed: &Bed, after: Option<String>) -> Page {
    let HomeReply::Replies { page } = act(&bed.state, Action::List { after }).await.unwrap() else {
        panic!("expected replies")
    };
    *page
}

#[tokio::test]
async fn pages_preserve_identical_replies_and_do_not_shift_when_a_turn_arrives() {
    let bed = Bed::new().await;
    let mut task = talks("a", "claude", TALK);
    crate::home::finish::mark(&mut task, 100, sha2::Sha256::digest(b"Done").into());
    bed.put(task);
    answer(&bed, "Done");
    for _ in 1..55 {
        bed.asks(TALK, "One");
        answer(&bed, "Done");
    }
    let mut page = list(&bed, None).await;
    assert!(!page.partial);
    assert!(page.next.is_some());
    let mut seen = std::collections::HashSet::new();
    let mut appended = false;
    loop {
        for row in page.rows {
            assert_eq!((row.prompt.as_str(), row.answer.as_str()), ("One", "Done"));
            assert!(seen.insert(row.key));
        }
        let Some(after) = page.next else { break };
        if !appended {
            bed.asks(TALK, "Next");
            answer(&bed, "New");
            appended = true;
        }
        page = list(&bed, Some(after)).await;
    }
    assert_eq!(seen.len(), 55);
    assert_eq!(list(&bed, None).await.rows[0].answer, "New");
    for after in ["../", "é", &"x".repeat(256)] {
        assert!(
            act(
                &bed.state,
                Action::List {
                    after: Some(after.into())
                }
            )
            .await
            .is_err()
        );
    }
}

#[tokio::test]
async fn opening_does_not_mark_and_a_changed_or_missing_source_cannot_be_marked() {
    let bed = Bed::new().await;
    let private = "Fixture details must stay in the client file";
    let long = format!("{private} {} [end of reply]", "abc".repeat(800));
    answer(&bed, &long);
    let first = list(&bed, None).await.rows.remove(0);
    assert!(!first.answer.contains("[end of reply]"));
    assert!(!format!("{first:?}").contains(private));
    let key = first.key;
    let open = || act(&bed.state, Action::Open { key: key.clone() });
    let mark = |revision, read| {
        act(
            &bed.state,
            Action::Mark {
                key: key.clone(),
                revision,
                read,
            },
        )
    };
    let HomeReply::Reply { item } = open().await.unwrap() else {
        panic!("expected one reply")
    };
    assert_eq!(item.answer, long);
    assert!(!list(&bed, None).await.rows[0].read);
    let seen = HomeReply::Marked {
        revision: 1,
        read: true,
    };
    assert_eq!(mark(0, true).await.unwrap(), seen);
    assert_eq!(mark(0, true).await.unwrap(), seen);
    assert!(mark(0, false).await.is_err());
    bed.asks(TALK, "One");
    answer(&bed, &long);
    let page = list(&bed, None).await;
    assert!(!page.rows[0].read);
    assert!(page.rows[1].read);
    assert_eq!(page.rows[1].key, key);
    let source = bed.state.effective_home_dir().join(path());
    for file in bed.files().into_iter().filter(|p| p != &source) {
        let bytes = std::fs::read(file).unwrap();
        assert!(
            !bytes
                .windows(private.len())
                .any(|s| s == private.as_bytes())
        );
    }
    // Only the part beyond the excerpt changed.
    let new = std::fs::read_to_string(&source)
        .unwrap()
        .replace("[end of reply]", "[changed ending]");
    std::fs::write(&source, new).unwrap();
    assert!(open().await.is_err());
    assert!(mark(1, false).await.is_err());
    let changed = list(&bed, None).await;
    assert!(changed.rows.iter().all(|r| !r.read));
    let fresh = changed.rows[0].key.clone();
    std::fs::remove_file(source).unwrap();
    assert!(act(&bed.state, Action::Open { key: fresh }).await.is_err());
    let missing = list(&bed, None).await;
    assert!(missing.rows.is_empty() && missing.partial);
}

#[tokio::test]
async fn clients_share_one_list_but_never_a_prompt_or_mark() {
    let bed = Bed::new().await;
    answer(&bed, "Done");
    bed.asks(TALK, "Vapor: internal notification");
    answer(&bed, "Automated");
    bed.asks(TALK, "Unfinished");
    bed.append(
        &path(),
        &json!({"type":"assistant","isSidechain":true,
        "message":{"role":"assistant","stop_reason":"end_turn","content":"Child"}}),
    );
    bed.append(
        &path(),
        &json!({"type":"assistant",
        "message":{"role":"assistant","stop_reason":"tool_use","content":"Progress"}}),
    );
    bed.put(talks("b", "codex", OTHER));
    for item in [
        json!({"type":"UserMessage","content":[{"type":"text","text":"One"}]}),
        json!({"type":"AgentMessage","phase":"final_answer","content":[{"type":"text","text":"Done"}]}),
    ] {
        bed.append(
            &format!(".codex/sessions/2026/12/22/rollout-2026-12-22T10-00-00-{OTHER}.jsonl"),
            &json!({"type":"event_msg","payload":{"type":"item_completed","item":item}}),
        );
    }
    bed.put(opencode_task());
    let db = open_history(&bed, "ollama");
    open_line(
        &db,
        1,
        "user",
        json!({"text":"Check sk-ant-api03-abcdefgh"}),
    );
    open_line(&db, 2, "assistant", json!({"finish":"stop"}));
    open_part(&db, 2, 0, "text", "Answer sk-ant-api03-");
    open_part(&db, 2, 1, "text", "abcdefgh");
    open_line(&db, 3, "idle", json!({"outcome":"succeeded"}));
    open_line(&db, 4, "user", json!({"text":"Interrupted"}));
    open_line(&db, 5, "assistant", json!({"finish":"stop"}));
    open_part(&db, 5, 0, "text", "Half");
    open_line(&db, 6, "idle", json!({"outcome":"interrupted"}));
    open_line(&db, 7, "idle", json!({"outcome":"succeeded"}));
    open_line(&db, 8, "user", json!({"text":"Secret","isSecret":true}));
    open_line(&db, 9, "assistant", json!({"finish":"stop"}));
    open_part(&db, 9, 0, "text", "Private answer");
    open_line(&db, 10, "idle", json!({"outcome":"succeeded"}));
    let page = list(&bed, None).await;
    assert_eq!(page.rows.len(), 3);
    let row = |id| page.rows.iter().find(|r| r.key.session == id).unwrap();
    assert_eq!(row("open").prompt, "Check [redacted]");
    assert_eq!(row("open").answer, "Answer [redacted]");
    assert_eq!(row("a").answer, "Done");
    assert_eq!(row("b").answer, "Done");
    let key = Key {
        session: "a".into(),
        id: row("b").key.id.clone(),
    };
    assert!(act(&bed.state, Action::Open { key }).await.is_err());
    let stale = row("open").key.clone();
    db.execute(
        "UPDATE session_part SET data='{}' WHERE message_id='m2'",
        [],
    )
    .unwrap();
    assert!(act(&bed.state, Action::Open { key: stale }).await.is_err());
}

#[tokio::test]
async fn local_person_transport_only_and_never_cached() {
    use crate::http::Peer;
    use axum::{
        body::Body,
        extract::ConnectInfo,
        http::{Request, StatusCode, header},
    };
    use tower::ServiceExt;
    use vapor_proto::home::{ACT, HomeRequest};
    let bed = Bed::new().await;
    answer(&bed, "Private");
    let app = crate::http::router_with_auth(bed.state.clone(), Some("fixture".into()));
    let local = Some(Peer::Process(std::process::id()));
    let send = |peer: Option<Peer>, token: &str| {
        let mut req = Request::post(ACT)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(peer) = peer {
            req = req.extension(ConnectInfo(peer))
        }
        let body = HomeRequest::Replies {
            action: Action::List { after: None },
        };
        app.clone().oneshot(
            req.body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
    };
    assert_eq!(
        send(None, "fixture").await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(local, "other").await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(Some(Peer::Unknown), "fixture").await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let response = send(local, "fixture").await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = axum::body::to_bytes(response.into_body(), 100_000)
        .await
        .unwrap();
    let HomeReply::Replies { page } = serde_json::from_slice(&bytes).unwrap() else {
        panic!("expected replies")
    };
    assert_eq!(page.rows[0].answer, "Private");
}

#[tokio::test]
async fn old_keys_stop_working_after_forget_and_membership_changes() {
    use vapor_proto::{HostId, connection::CONNECTION_FACET, missions};
    use vapor_search::{SearchIndex, history};
    let bed = Bed::new().await;
    answer(&bed, "First");
    let key = list(&bed, None).await.rows.remove(0).key;
    let open = || act(&bed.state, Action::Open { key: key.clone() });
    let new = || talks("a", "claude", TALK);
    for facet in [missions::FACET, CONNECTION_FACET] {
        let mut task = new();
        task.facets.insert(facet.into(), json!({"id":"elsewhere"}));
        bed.put(task);
        assert!(open().await.is_err());
        assert!(list(&bed, None).await.rows.is_empty());
    }
    let mut away = new();
    away.host_id = Some(HostId("away".into()));
    bed.put(away);
    assert!(open().await.is_err());
    bed.put(new());
    assert!(open().await.is_ok());
    let path = history::path(&bed.state.database_path().unwrap());
    let index = SearchIndex::open_history(&path, true).unwrap();
    let source = crate::trail::trail_session_id("claude", TALK).unwrap();
    index
        .history_forget(&bed.state.host_id().0, &source)
        .unwrap();
    assert!(open().await.is_err());
    assert!(list(&bed, None).await.rows.is_empty());
    assert!(
        act(
            &bed.state,
            Action::Mark {
                key,
                revision: 0,
                read: true
            }
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn resumed_conversation_is_listed_once_and_a_closed_one_keeps_its_answer() {
    use vapor_proto::TaskState;
    let bed = Bed::new().await;
    answer(&bed, "Finished");
    let mut task = talks("a", "claude", TALK);
    task.state = TaskState::Exited;
    bed.put(task);
    let old = list(&bed, None).await.rows.remove(0);
    assert_eq!(old.answer, "Finished");
    act(
        &bed.state,
        Action::Mark {
            key: old.key.clone(),
            revision: 0,
            read: true,
        },
    )
    .await
    .unwrap();
    bed.put(talks("b", "claude", TALK));
    let page = list(&bed, None).await;
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].key.session, "b");
    assert!(page.rows[0].read);
    assert!(
        act(&bed.state, Action::Open { key: old.key })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn full_antigravity_steps_and_only_receipted_grok_replies_reach_home() {
    use vapor_test_support::grok::{self, ASK, request};
    let bed = Bed::new().await;
    bed.put(talks("a", "antigravity", TALK));
    let logs = format!(".gemini/antigravity-cli/brain/{TALK}/.system_generated/logs");
    for file in ["transcript.jsonl", "transcript_full.jsonl"] {
        bed.append(
            &format!("{logs}/{file}"),
            &json!({
                "type":"USER_INPUT","step_index":0,"created_at":"2026-12-13T01:00:01Z",
                "source":"USER_EXPLICIT","status":"DONE",
                "content":"<USER_REQUEST>Review</USER_REQUEST> settings"
            }),
        );
        let mut answer = json!({
            "type":"PLANNER_RESPONSE","step_index":1,"created_at":"2026-12-13T01:00:02Z",
            "source":"MODEL","status":"DONE","content":"All details"
        });
        if file == "transcript.jsonl" {
            answer["content"] = "All\n<truncated 5 bytes>\nils".into();
            answer["truncated_fields"] = json!(["content"]);
        }
        bed.append(&format!("{logs}/{file}"), &answer);
    }
    let profile = bed.state.effective_home_dir().join(".grok");
    std::fs::create_dir_all(&profile).unwrap();
    let mut login = vapor_providers::import::signed_in(
        vapor_proto::ProviderKind::Grok,
        Some(&profile),
        "dev@example.com",
        Some(&"a".repeat(64)),
    );
    login.id = vapor_proto::AccountId("grok:1".into());
    bed.state.upsert_account(login).await.unwrap();
    bed.put(talks("b", "grok", OTHER));
    let mut second = request("Afterwards");
    second["providerOptions"]["cursor"]["requestId"] = TALK.into();
    let path = grok::snapshot(
        &profile,
        std::path::Path::new("/work/api"),
        OTHER,
        1798814672281,
        &[
            request("First"),
            grok::answer("Done"),
            second,
            grok::answer("Partial"),
        ],
    );
    let first = list(&bed, None).await;
    assert_eq!(first.rows.len(), 1);
    assert_eq!(first.rows[0].prompt, "Review");
    assert_eq!(first.rows[0].answer, "All details");
    grok::finish(&path, OTHER, ASK, 1, 10);
    let second = list(&bed, None).await;
    assert_eq!(second.rows.len(), 2);
    let item = second.rows.iter().find(|r| r.key.session == "b").unwrap();
    assert_eq!(item.prompt, "First");
    assert_eq!(item.answer, "Done");
    let current = item.key.clone();
    grok::finish(&path, OTHER, &format!("unfinished:{ASK}"), 0, 0);
    assert!(
        act(
            &bed.state,
            Action::Open {
                key: current.clone()
            }
        )
        .await
        .is_err()
    );
    // [sessions.open] A new completion receipt cannot restore forgotten history.
    grok::finish(&path, OTHER, ASK, 1, 10);
    assert!(
        act(
            &bed.state,
            Action::Open {
                key: current.clone()
            }
        )
        .await
        .is_ok()
    );
    let history = vapor_search::history::path(&bed.state.database_path().unwrap());
    let index = vapor_search::SearchIndex::open_history(&history, true).unwrap();
    let sid = crate::trail::trail_session_id("grok", OTHER).unwrap();
    index.history_forget(&bed.state.host_id().0, &sid).unwrap();
    assert!(
        act(&bed.state, Action::Open { key: current })
            .await
            .is_err()
    );
    assert!(
        list(&bed, None)
            .await
            .rows
            .iter()
            .all(|r| r.key.session != "b")
    );
}
