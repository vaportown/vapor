// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use serde_json::{Value, json};
use vapor_core::landing::LandingState;
use vapor_proto::LandingPhase;
use vapor_store::landings::{LandingSave, NewLanding};

const URL: &str = "https://github.com/example/app/pull/42";
const SEND: &str = "/v1/sessions/editor/messages";
const UNTIL: &str = "/v1/sessions/editor/messages/until";
const STATUS: &str = "/v1/messages/status";
const READ: &str = "/v1/messages/read";

// [sessions.open]
#[tokio::test]
async fn unclaimed_question_warns_only_its_sender_at_a_free_prompt() {
    use vapor_proto::SessionDeliveryState::{ActivelyWorking, HumanActive};

    let p = Peers::new().await;
    let (editor, wrapper) = p.state.resolve_live_session("editor").unwrap();
    let id = "msg/question/7";
    let db = p.state.vapor_store().unwrap();
    let resolved = "msg/covered/1";
    for (key, until) in [(resolved, Some(Condition::Merged(URL.into()))), (id, None)] {
        db.inbox_put_peer(
            &InboxPut {
                id: key,
                session: &editor,
                wrapper_session: &wrapper,
                text: "Private request",
                source: "msg",
            },
            &InboxMessageMeta {
                from_session: Some("author".into()),
                correlation_id: key.split('/').nth(1).map(str::to_owned),
                expects_reply: true,
                ..Default::default()
            },
            until.as_ref(),
            DaemonState::now_secs() - 30 * 60,
        )
        .unwrap();
    }
    p.merge();
    let status = p.post(&p.author, STATUS, json!({"id":resolved})).await;
    assert_eq!(status["delivery"], "resolved");
    for state in [HumanActive, ActivelyWorking] {
        assert!(
            p.state
                .claim_session_message("author", state, true)
                .unwrap()
                .is_none()
        );
    }
    assert!(p.next("other", true).await.is_none());
    let news = p
        .post(
            &p.other,
            "/v1/sessions/author/messages",
            json!({"text":"Update"}),
        )
        .await;
    let first = p.next("author", true).await.unwrap();
    assert_eq!(news["id"], first.id);
    assert!(p.next("author", true).await.is_none());
    p.settle("author", &first);
    let notice = p.next("author", true).await.expect("warn the sender");
    assert!(notice.text.contains("vapor msg status msg/question/7"));
    assert!(!notice.text.contains("Private") && !notice.text.contains("editor"));
    assert!(!notice.expects_reply && notice.from_session.is_none());
    p.settle("author", &notice);
    assert!(p.next("author", true).await.is_none());
    let original = p.next("editor", true).await.unwrap();
    assert_eq!(original.id, id);
    assert!(original.expects_reply && !original.offered_before);
}

struct Peers {
    state: DaemonState,
    router: Router,
    author: String,
    editor: String,
    other: String,
}

impl Peers {
    async fn new() -> Self {
        let (state, _) = adopted("author").await;
        for name in ["editor", "other"] {
            state
                .adopt_session(AdoptSessionRequest {
                    native_session_id: None,
                    pid: std::process::id(),
                    host_id: Some(state.host_id().clone()),
                    session_id: SessionId(name.into()),
                    account_id: AccountId("codex:work".into()),
                    provider: ProviderKind::Codex,
                    cwd: "/work/project".into(),
                    rex_session: None,
                    rex_block: None,
                })
                .await
                .unwrap();
        }
        state.set_local_token("person".into());
        Self {
            router: crate::http::router(state.clone()),
            author: session_key(&state, "author"),
            editor: session_key(&state, "editor"),
            other: session_key(&state, "other"),
            state,
        }
    }

    async fn post(&self, who: &str, path: &str, body: Value) -> Value {
        let (status, raw) = call(&self.router, post_guarded(path, &body.to_string(), who)).await;
        assert_eq!(status, StatusCode::OK, "{path} {raw}");
        serde_json::from_str(&raw).unwrap()
    }

    async fn next(&self, name: &str, batch: bool) -> Option<InboxMessage> {
        self.poll(name, &format!("peer_batch={batch}")).await
    }

    async fn poll(&self, name: &str, query: &str) -> Option<InboxMessage> {
        let req = Request::get(format!("/v1/sessions/{name}/inbox?{query}"))
            .header("authorization", "Bearer person")
            .body(Body::empty())
            .unwrap();
        let (status, raw) = call(&self.router, req).await;
        assert_eq!(status, StatusCode::OK, "{raw}");
        serde_json::from_str(&raw).unwrap()
    }

    fn settle(&self, name: &str, message: &InboxMessage) {
        let outcome = if message.read_batch {
            InboxSettle::NOTIFIED
        } else {
            InboxSettle::SENT
        };
        assert!(
            self.state
                .settle_session_message(name, &message.id, outcome)
                .unwrap()
        );
    }

    fn merge(&self) {
        let db = self.state.vapor_store().unwrap();
        let now = DaemonState::now_secs();
        let mut landing = LandingState::new("example/app", 42, URL, false, now);
        db.landing_register(
            &NewLanding {
                id: "release",
                host: &self.state.host_id().0,
                repo: "example/app",
                pr: 42,
                url: URL,
                merge: false,
                merge_method: "squash",
                upgrade_merge: false,
                preserve_merge: false,
                phase: "checking",
                state_json: &serde_json::to_string(&landing).unwrap(),
                session: None,
            },
            now,
        )
        .unwrap();
        landing.phase = LandingPhase::Merged;
        landing.head_sha = "a".repeat(40);
        landing.merged_head = Some(landing.head_sha.clone());
        landing.merge_commit = Some("b".repeat(40));
        assert!(
            db.landing_save(
                &LandingSave {
                    id: "release",
                    phase: "merged",
                    head_sha: Some(&landing.head_sha),
                    merge_sha: None,
                    state_json: &serde_json::to_string(&landing).unwrap(),
                    next_poll: None,
                },
                now
            )
            .unwrap()
        );
    }
}

// [sessions.open] A long turn can leave hours of coordination waiting.
// The recipient needs the original addresses without a turn for each update.
#[tokio::test]
async fn delayed_session_messages_share_one_notice_before_the_next_request() {
    let p = Peers::new().await;
    let db = p.state.vapor_store().unwrap();
    let (session, wrapper) = p.state.resolve_live_session("editor").unwrap();
    let now = DaemonState::now_secs();
    let mut expected = vec![];
    for n in 0..23 {
        let id = format!("msg/change-{n}/{n}");
        let expects_reply = matches!(n, 0 | 1 | 8 | 21);
        let address = if expects_reply {
            format!(" | reply: vapor msg reply change-{n} \"<answer>\"")
        } else {
            String::new()
        };
        let line = format!("[from author{address}] Update {n} {}", "a".repeat(320));
        db.inbox_put_peer(
            &InboxPut {
                id: &id,
                session: &session,
                wrapper_session: &wrapper,
                text: &line,
                source: "msg",
            },
            &InboxMessageMeta {
                from_session: Some("author".into()),
                correlation_id: Some(format!("change-{n}")),
                expects_reply,
                ..Default::default()
            },
            None,
            now - (32 - n) * 3600,
        )
        .unwrap();
        expected.push(line);
    }
    let fresh = p
        .post(&p.other, SEND, json!({"text":"Review this now."}))
        .await;
    p.post("person", SEND, json!({"text":"Next request"})).await;
    let query = "readiness=idle_prompt&supports_btw=true&peer_batch=true&peer_backlog=true";
    let notice = p.poll("editor", query).await.unwrap();
    assert!(notice.read_batch);
    assert_eq!(notice.peer_ids.len(), expected.len() - 1);
    assert!(notice.text.contains("23") && notice.text.contains("vapor msg read "));
    assert!(!notice.text.contains("Update"));
    p.settle("editor", &notice);
    let last = json!({"id":"msg/change-22/22"});
    assert_eq!(
        p.post(&p.author, STATUS, last.clone()).await["delivery"],
        "notified"
    );
    let read = p.post(&p.editor, READ, json!({"id":notice.id})).await;
    assert_eq!(read["lines"], json!(expected));
    assert_eq!(
        p.post(&p.author, STATUS, last).await["delivery"],
        "delivered"
    );
    let next = p.poll("editor", query).await.unwrap();
    assert_eq!(next.id, fresh["id"]);
    assert!(next.text.contains("Review this now.") && next.peer_ids.is_empty());
    p.settle("editor", &next);
    let next = p.poll("editor", query).await.unwrap();
    assert!(next.text.contains("Next request") && next.peer_ids.is_empty());
    p.settle("editor", &next);
    assert!(p.poll("editor", query).await.is_none());
}

// [sessions.open] New wrappers keep ordinary batches small. Old ones
// must not receive more IDs than they remember across a switch.
#[tokio::test]
async fn only_delayed_messages_on_a_capable_wrapper_use_the_larger_notice() {
    use vapor_proto::{MAX_PEER_BACKLOG, MAX_PEER_BATCH};
    for (age, options, expected) in [
        (0, "peer_batch=true&peer_backlog=true", MAX_PEER_BATCH),
        (3600, "peer_batch=true", MAX_PEER_BATCH),
        (3600, "peer_backlog=true", 1),
        (3600, "peer_batch=true&peer_backlog=true", MAX_PEER_BACKLOG),
    ] {
        let p = Peers::new().await;
        let db = p.state.vapor_store().unwrap();
        let (session, wrapper) = p.state.resolve_live_session("editor").unwrap();
        let then = DaemonState::now_secs() - age;
        for i in 0..=MAX_PEER_BACKLOG {
            db.inbox_put_peer(
                &InboxPut {
                    id: &format!("msg/change/{i}"),
                    session: &session,
                    wrapper_session: &wrapper,
                    text: "Review this change.",
                    source: "msg",
                },
                &InboxMessageMeta {
                    from_session: Some("author".into()),
                    ..Default::default()
                },
                None,
                then,
            )
            .unwrap();
        }
        for state in ["actively_working", "human_active"] {
            assert!(
                p.poll("editor", &format!("readiness={state}&{options}"))
                    .await
                    .is_none()
            );
        }
        let m = p.poll("editor", options).await.unwrap();
        assert_eq!(m.peer_ids.len() + 1, expected, "{age} {options}");
        assert_eq!(m.read_batch, expected == MAX_PEER_BACKLOG);
        p.settle("editor", &m);
        assert_eq!(
            p.poll("editor", options).await.unwrap().id,
            format!("msg/change/{expected}")
        );
    }
}

// [sessions.open] A lost GET returns the original lines on retry. An
// unread pointer the wrapper never saw must not keep a session open.
#[tokio::test]
async fn losing_the_first_batch_response_does_not_leave_a_phantom_wait() {
    let f = Peers::new().await;
    let db = f.state.vapor_store().unwrap();
    let (record, wrapper) = f.state.resolve_live_session("editor").unwrap();
    for ch in ["a", "b"] {
        f.post(&f.author, SEND, json!({"text":ch.repeat(340)}))
            .await;
    }
    let lost = f.next("editor", true).await.unwrap();
    assert!(lost.read_batch);
    let then = DaemonState::now_secs() + vapor_store::landings::INBOX_CLAIM_SECS;
    for expected in std::iter::once(&lost.id).chain(&lost.peer_ids) {
        let (id, text) = db.inbox_claim(&wrapper, then).unwrap().unwrap();
        assert_eq!(&id, expected);
        assert!(text.starts_with("[from author]"));
        assert!(
            db.inbox_settle(&wrapper, &id, InboxSettle::SENT, then)
                .unwrap()
        );
        let result = f.post(&f.author, STATUS, json!({"id":id})).await;
        assert_eq!(result["delivery"], "delivered");
    }
    assert!(
        db.session_can_finish(&f.state.host_id().0, &record, &wrapper)
            .unwrap()
    );
}

// [sessions.open] Three requests from two sessions predate the release watch.
// A different change and an unscoped question about that release need a turn.
#[tokio::test]
async fn a_release_retires_only_its_own_pending_messages() {
    let f = Peers::new().await;
    let request = |text: &str| {
        json!({"message":{"text":text,"expects_reply":true},
        "until":{"merged":"https://github.com/Example/App/pull/42"}})
    };
    let mut sent = vec![];
    for (who, line) in [
        (&f.other, "Can this wait?"),
        (&f.author, "Wait for the fix?"),
        (&f.author, "Include the fix."),
    ] {
        let result = f.post(who, UNTIL, request(line)).await;
        assert_eq!(result["queued"], true);
        sent.push((who, result["id"].clone()));
    }
    let mut enterprise = request("Another release");
    enterprise["until"]["merged"] = json!("https://git.example.org/example/app/pull/42");
    f.post(&f.author, UNTIL, enterprise).await;
    f.post(
        &f.author,
        SEND,
        json!({"text":"Verify PR #42 in production."}),
    )
    .await;
    f.merge();
    let after = f.post(&f.author, UNTIL, request("Wait again?")).await;
    assert_eq!(after["queued"], false);
    assert_eq!(after["resolution"], "merged");
    f.state
        .vapor_store()
        .unwrap()
        .landing_remove("release")
        .unwrap();
    let after_pruning = f.post(&f.other, UNTIL, request("Is it still open?")).await;
    assert_eq!(after_pruning["resolution"], "merged");
    for (who, id) in sent {
        let status = f.post(who, STATUS, json!({"id":id})).await;
        assert_eq!(status["delivery"], "resolved");
        assert_eq!(status["resolution"], "merged");
        assert_eq!(status["until"]["merged"], URL);
        let wrong = post_guarded(STATUS, &json!({"id":id}).to_string(), &f.editor);
        assert_eq!(call(&f.router, wrong).await.0, StatusCode::NOT_FOUND);
    }
    let next = f.next("editor", true).await.unwrap();
    assert!(next.text.contains("Another release") && next.text.contains("Verify PR #42"));
    assert!(!next.text.contains("Wait"));
    f.settle("editor", &next);
    assert!(f.next("editor", true).await.is_none());
}

// [sessions.open] A reply address belongs to the question, even in a shared prompt.
#[tokio::test]
async fn two_questions_share_a_turn_and_keep_separate_reply_addresses() {
    let f = Peers::new().await;
    let mut questions = vec![];
    for (who, line) in [(&f.author, "First?"), (&f.other, "Second?")] {
        questions.push(
            f.post(who, SEND, json!({"text":line,"expects_reply":true}))
                .await,
        );
    }
    let batch = f.next("editor", true).await.unwrap();
    assert!(batch.text.contains("First?") && batch.text.contains("Second?"));
    assert_eq!(batch.peer_ids, [questions[1]["id"].as_str().unwrap()]);
    f.settle("editor", &batch);
    assert!(f.next("editor", true).await.is_none());
    for (q, name, sender) in [
        (&questions[0], "author", &f.author),
        (&questions[1], "other", &f.other),
    ] {
        let corr = q["correlation_id"].as_str().unwrap();
        assert!(batch.text.contains(&format!("vapor msg reply {corr} ")));
        f.post(
            &f.editor,
            &format!("/v1/messages/{corr}/reply"),
            json!({"text":name}),
        )
        .await;
        let reply = f.next(name, true).await.unwrap();
        assert_eq!(reply.reply_to_id.as_deref(), q["id"].as_str());
        f.settle(name, &reply);
        let status = f.post(sender, STATUS, json!({"id":q["id"]})).await;
        assert_eq!(status["delivery"], "delivered");
        assert_eq!(status["reply"], "delivered");
    }
}

// [sessions.open] A long batch stays private and can be read after its prompt was sent.
#[tokio::test]
async fn full_messages_survive_the_terminal_limit_until_reset() {
    let f = Peers::new().await;
    let mut sent = vec![];
    for n in 0..7 {
        sent.push(
            f.post(
                &f.author,
                SEND,
                json!({"text":format!("{} {n}","a".repeat(360)),"expects_reply":true}),
            )
            .await,
        );
    }
    let batch = f.next("editor", true).await.unwrap();
    assert_eq!(batch.peer_ids.len(), 5);
    assert!(batch.text.contains(&format!("vapor msg read {}", batch.id)));
    assert!(batch.text.len() <= max_inbox_text_chars(MessageDeliveryMode::MainTurn));
    f.settle("editor", &batch);
    let key = json!({"id":batch.id});
    let status = f.post(&f.author, STATUS, key.clone()).await;
    assert_eq!(status["delivery"], "notified");
    for who in [&f.author, &f.other] {
        let req = post_guarded(READ, &key.to_string(), who);
        assert_eq!(call(&f.router, req).await.0, StatusCode::NOT_FOUND);
    }
    let read = f.post(&f.editor, READ, key.clone()).await;
    let lines = read["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 6);
    for (n, line) in lines.iter().enumerate() {
        let line = line.as_str().unwrap();
        assert!(line.ends_with(&format!("{} {n}", "a".repeat(360))));
        assert!(line.contains(sent[n]["correlation_id"].as_str().unwrap()));
    }
    assert_eq!(f.post(&f.editor, READ, key.clone()).await, read);
    assert_eq!(
        f.post(&f.author, STATUS, key.clone()).await["delivery"],
        "delivered"
    );
    let last = f.next("editor", true).await.unwrap();
    assert_eq!(last.id, sent[6]["id"]);
    f.state.reset_session_inbox("editor").unwrap();
    let req = post_guarded(READ, &key.to_string(), &f.editor);
    assert_eq!(call(&f.router, req).await.0, StatusCode::NOT_FOUND);
}

// [sessions.open] Replies can be waiting for a turn when the release ships.
#[tokio::test]
async fn replies_keep_the_deadline_of_the_exact_question() {
    let f = Peers::new().await;
    let request = json!({"message":{"text":"Ready?","expects_reply":true},"until":{"merged":URL}});
    let q = f.post(&f.author, UNTIL, request).await;
    let line = f.next("editor", true).await.unwrap();
    f.settle("editor", &line);
    let reply = format!(
        "/v1/messages/{}/reply",
        q["correlation_id"].as_str().unwrap()
    );
    let answer = json!({"text":"Yes","delivery_mode":"main_turn"});
    let sent = f.post(&f.editor, &reply, answer.clone()).await;
    assert_eq!(sent["queued"], true);
    f.merge();
    let status = f.post(&f.author, STATUS, json!({"id":q["id"]})).await;
    assert_eq!(status["delivery"], "delivered");
    assert_eq!(status["reply"], "resolved");
    assert_eq!(status["resolution"], "merged");
    let late = f.post(&f.editor, &reply, answer).await;
    assert_eq!(late["queued"], false);
    assert_eq!(late["resolution"], "merged");
    assert!(f.next("author", true).await.is_none());
}

// [sessions.open] A release that ships between notification and
// reading the full text cannot hide the other question in that prompt.
#[tokio::test]
async fn the_recipient_reads_only_the_questions_still_open() {
    let f = Peers::new().await;
    let request = json!({"message":{"text":"a".repeat(340)},"until":{"merged":URL}});
    f.post(&f.author, UNTIL, request).await;
    f.post(&f.other, SEND, json!({"text":"b".repeat(340)}))
        .await;
    let batch = f.next("editor", true).await.unwrap();
    f.merge();
    f.settle("editor", &batch);
    let read = f.post(&f.editor, READ, json!({"id":batch.id})).await;
    assert_eq!(
        read["lines"],
        json!([format!("[from other] {}", "b".repeat(340))])
    );
}

// [sessions.open] Only fresh adjacent requests from sessions share a turn.
#[tokio::test]
async fn people_live_messages_and_old_wrappers_keep_their_own_turns() {
    let f = Peers::new().await;
    for (who, mode) in [
        (&*f.author, "main_turn"),
        ("person", "main_turn"),
        (&f.author, "main_turn"),
        (&f.other, "urgent_interrupt"),
        (&f.author, "main_turn"),
        (&f.other, "btw_side_chat"),
        (&f.author, "main_turn"),
        (&f.other, "main_turn"),
    ] {
        f.post(who, SEND, json!({"text":"One","delivery_mode":mode}))
            .await;
    }
    for batch in [true, true, true, true, true, true, false, true] {
        let m = f.next("editor", batch).await.unwrap();
        assert!(m.peer_ids.is_empty());
        assert_eq!(m.text.matches("One").count(), 1);
        f.settle("editor", &m);
    }
    assert!(f.next("editor", true).await.is_none());
}

// [sessions.open] Reusing an address must not redirect a reply or give
// a second sender control over the first sender's question.
#[tokio::test]
async fn a_duplicate_reply_address_cannot_take_over_another_question() {
    let f = Peers::new().await;
    let body = json!({"text":"Question?","expects_reply":true,"correlation_id":"release"});
    let q = f.post(&f.author, SEND, body.clone()).await;
    let second = json!({"message":body,"until":{"merged":URL}});
    let req = post_guarded(UNTIL, &second.to_string(), &f.other);
    assert_eq!(call(&f.router, req).await.0, StatusCode::CONFLICT);
    let next = f.next("editor", true).await.unwrap();
    assert_eq!(next.id, q["id"]);
    assert!(next.peer_ids.is_empty());
    f.settle("editor", &next);
    f.merge();
    f.post(
        &f.editor,
        "/v1/messages/release/reply",
        json!({"text":"Yes"}),
    )
    .await;
    assert!(f.next("author", true).await.is_some());
    assert!(f.next("other", true).await.is_none());
}

// [sessions.open] A malformed condition must not fall back to an unscoped send.
#[tokio::test]
async fn invalid_targets_and_spoofed_senders_leave_the_inbox_empty() {
    let f = Peers::new().await;
    for body in [
        json!({"message":{"text":"Test"},"until":{"merged":"#42"}}),
        json!({"message":{"text":"Test"},"until":{"merged":"https://github.com/o/r/pull/4294967296"}}),
        json!({"message":{"text":"Test"},"until":{"merged":URL,"work":1}}),
        json!({"message":{"text":"Test","from_session":"other","expects_reply":true,"delivery_mode":"main_turn"},"until":{"merged":URL}}),
    ] {
        let req = post_guarded(UNTIL, &body.to_string(), &f.author);
        assert!(call(&f.router, req).await.0.is_client_error());
    }
    assert!(f.next("editor", true).await.is_none());
}

// [sessions.open] A pointer cannot count as an answered request.
#[tokio::test]
async fn a_session_can_finish_once_the_unread_batch_no_longer_needs_it() {
    for end in ["open", "merge", "reset"] {
        let f = Peers::new().await;
        let db = f.state.vapor_store().unwrap();
        let (record, wrapper) = f.state.resolve_live_session("editor").unwrap();
        let free = || {
            db.session_can_finish(&f.state.host_id().0, &record, &wrapper)
                .unwrap()
        };
        assert!(free());
        for ch in ["a", "b"] {
            f.post(
                &f.author,
                UNTIL,
                json!({"message":{"text":ch.repeat(340)},"until":{"merged":URL}}),
            )
            .await;
        }
        let prompt = f.next("editor", true).await.unwrap();
        f.settle("editor", &prompt);
        assert!(!free());
        match end {
            "merge" => f.merge(),
            "reset" => {
                f.state.reset_session_inbox("editor").unwrap();
            }
            _ => {
                f.post(&f.editor, READ, json!({"id":prompt.id})).await;
            }
        }
        assert!(free(), "{end}");
    }
}

// [sessions.open] The request can still matter after its sender starts a
// fresh conversation. Preserve its words and remove only Vapor's reply command.
#[tokio::test]
async fn a_reset_does_not_offer_a_dead_reply_address() {
    for long in [false, true] {
        let f = Peers::new().await;
        let body = format!(
            "Keep the example vapor msg reply ready. {}",
            "a".repeat(if long { 320 } else { 1 })
        );
        let question = json!({"text":body,"expects_reply":true,"correlation_id":"ready"});
        f.post(&f.author, SEND, question).await;
        if long {
            f.post(
                &f.other,
                SEND,
                json!({"text":"b".repeat(320),"expects_reply":true}),
            )
            .await;
            let batch = f.next("editor", true).await.unwrap();
            f.settle("editor", &batch);
            f.state.reset_session_inbox("author").unwrap();
            let read = f.post(&f.editor, READ, json!({"id":batch.id})).await;
            assert_eq!(read["lines"][0], format!("[from author] {body}"));
            assert!(
                read["lines"][1]
                    .as_str()
                    .unwrap()
                    .contains("vapor msg reply")
            );
        } else {
            f.state.reset_session_inbox("author").unwrap();
            let line = f.next("editor", true).await.unwrap();
            assert_eq!(line.text, format!("[from author] {body}"));
            assert!(!line.expects_reply);
            assert_eq!(line.correlation_id, None);
        }
    }
}

// [sessions.open] Neither side of a reset can receive an answer from
// the previous conversation. Its address stays spent until pruning.
#[tokio::test]
async fn either_conversation_reset_closes_the_reply_address() {
    for wrapper in ["author", "editor"] {
        let f = Peers::new().await;
        let question = json!({"text":"Ready?","expects_reply":true,"correlation_id":"ready"});
        f.post(&f.author, SEND, question.clone()).await;
        let line = f.next("editor", true).await.unwrap();
        f.settle("editor", &line);
        f.state.reset_session_inbox(wrapper).unwrap();
        let retry = post_guarded(SEND, &question.to_string(), &f.other);
        assert_eq!(call(&f.router, retry).await.0, StatusCode::CONFLICT);
        let reply = post_guarded("/v1/messages/ready/reply", r#"{"text":"Yes"}"#, &f.editor);
        assert_eq!(call(&f.router, reply).await.0, StatusCode::NOT_FOUND);
        assert!(f.next("author", true).await.is_none());
    }
}
