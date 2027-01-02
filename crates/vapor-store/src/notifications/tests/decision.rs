// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;

const KEY: &str = "session/a/ask/layout";

fn ask(db: &VaporStore, id: &str, revision: u8) -> Result<Result<Value, Refusal>, String> {
    let mut content = asked("a");
    let decision = vapor_notify::record::Decision {
        recommend: "Grid".into(),
        choices: vec!["Grid".into(), "List".into()],
        consequence: "A shorter page.".into(),
        comparison: None::<()>,
    };
    content.request = Some(decision.request().unwrap());
    db.open_decision(
        w(t(0), Some(id)),
        id,
        KEY,
        content,
        [revision; 32],
        Some(DecisionImages {
            before: b"private-before".to_vec(),
            after: b"private-after".to_vec(),
        }),
    )
}

fn media(db: &VaporStore, id: &str) -> (bool, bool) {
    db.read(|conn| {
        let rows = conn.query(
            "SELECT before_png IS NOT NULL AND after_png IS NOT NULL, requested IS NOT NULL
             FROM _vapor_notification_decisions WHERE notification=?1",
            &[id.into()],
        )?;
        Ok((rows[0].get_u64(0) != 0, rows[0].get_u64(1) != 0))
    })
    .unwrap()
}

// [queue.answer-once] A clock tick can hold a stale delivery across a
// replacement, an HTTP receipt, or a conversation reset.
#[test]
fn an_evidence_request_can_wake_only_the_original_decision_and_session() {
    let put = InboxPut {
        id: "ask/info/first",
        session: "a",
        wrapper_session: "w",
        text: "Read the question.",
        source: "ask",
    };
    for end in ["replace", "receipt", "reset"] {
        let db = store();
        ask(&db, "first", 1).unwrap().unwrap();
        let request = || db.request_decision_info(w(t(1), None), "first", t(0), "Evidence?");
        assert_eq!(request().unwrap(), Ok(true));
        assert_eq!(request().unwrap(), Ok(false));
        let pending = |at| db.pending_decision_requests(t(at).millis()).unwrap();
        assert!(pending(0).is_empty());
        assert_eq!(pending(1), [("first".to_string(), "a".to_string())]);
        assert!(db.pending_ask_answers(u64::MAX).unwrap().is_empty());
        for wrong in [
            InboxPut {
                session: "b",
                ..put
            },
            InboxPut {
                id: "ask/first",
                ..put
            },
        ] {
            assert_eq!(db.enqueue_ask_answer(&wrong, 1).unwrap(), Queued::NoSession);
        }
        if end == "replace" {
            assert_eq!(db.enqueue_ask_answer(&put, 2).unwrap(), Queued::Queued);
            assert!(db.inbox_claim("w", 2).unwrap().is_some());
            ask(&db, "second", 2).unwrap().unwrap();
            assert!(db.inbox_claim("w", 1_000).unwrap().is_none());
        } else if end == "receipt" {
            db.finish_decision_request("first").unwrap();
            assert_eq!(request().unwrap(), Ok(false));
            assert!(db.decision_request("first").unwrap().is_some());
        } else {
            db.reset_session_asks(w(t(2), None), "a", &["first".into()].into())
                .unwrap();
        }
        assert!(pending(3).is_empty());
        assert_eq!(db.enqueue_ask_answer(&put, 3).unwrap(), Queued::NoSession);
        assert!(db.inbox("a").unwrap().is_empty());
    }
}

// [queue.person-answers] The pending decision remains inspectable, but
// neither the CLI count nor the badge should send the person back to it.
#[test]
fn status_only_counts_decisions_that_need_the_person() {
    let db = store();
    let counts = || {
        let status = db.notification_page(None, false).unwrap().0;
        assert_eq!(db.needs_you_count().unwrap(), status);
        status
    };
    ask(&db, "first", 1).unwrap().unwrap();
    assert_eq!(counts(), 1);
    db.request_decision_info(w(t(1), None), "first", t(0), "Wider?")
        .unwrap()
        .unwrap();
    assert_eq!(counts(), 0);
    assert_eq!(db.needs_you().unwrap().len(), 1);
    assert!(db.session_needs_you("a").unwrap());
    ask(&db, "next", 2).unwrap().unwrap();
    assert_eq!(counts(), 1);
}

// [queue.person-answers]
#[test]
fn failed_replacement_or_question_preserves_the_previous_decision_and_receipt() {
    let db = store();
    let opened = ask(&db, "first", 1).unwrap().unwrap();
    assert_eq!(ask(&db, "first", 1).unwrap().unwrap(), opened);
    let seen = db.notification("first").unwrap().unwrap().life.updated;
    let request = || db.request_decision_info(w(t(1), None), "first", seen, "private-question");
    assert_eq!(media(&db, "first"), (true, false));
    let head = db.event_head().unwrap();
    let fail = |op: &str| {
        db.write_tx(|conn| {
            conn.execute(
                &format!(
                    "CREATE TRIGGER fail_evidence BEFORE {op} ON _vapor_notification_decisions
             BEGIN SELECT RAISE(ABORT,'simulated failure'); END"
                ),
                &[],
            )?;
            Ok(())
        })
        .unwrap()
    };
    let recover = || {
        db.write_tx(|conn| {
            conn.execute("DROP TRIGGER fail_evidence", &[])?;
            Ok(())
        })
        .unwrap()
    };
    fail("UPDATE");
    assert!(request().is_err());
    assert_eq!(db.event_head().unwrap(), head);
    assert_eq!(media(&db, "first"), (true, false));
    recover();
    assert_eq!(request().unwrap(), Ok(true));
    assert_eq!(media(&db, "first"), (true, true));
    let head = db.event_head().unwrap();
    fail("INSERT");
    assert!(ask(&db, "second", 2).is_err());
    assert_eq!(head, db.event_head().unwrap());
    assert_eq!(media(&db, "first"), (true, true));
    assert_eq!(request().unwrap(), Ok(false));
    assert_eq!(
        db.unresolved_notification(KEY).unwrap().unwrap().id,
        "first"
    );
    recover();
    let revised = ask(&db, "second", 2).unwrap().unwrap();
    assert_eq!(media(&db, "first"), (false, false));
    assert_eq!(media(&db, "second"), (true, false));
    // The simulated clock hasn't advanced. A copied timestamp for the old
    // question must not validate a confirmation against the new id.
    let answer = Step::Answer {
        seen: Some(seen),
        given: Given {
            action: "choose".into(),
            value: Some(json!("Grid")),
            text: None,
        },
    };
    assert_eq!(
        db.notification_step(w(t(4), None), "second", &answer)
            .unwrap(),
        Err(Refusal::Stale)
    );
    // A second terminal loses the first response and retries after the revision.
    let late = ask(&db, "late", 1).unwrap().unwrap();
    assert_eq!(late["notification"]["id"], "first");
    assert_eq!(late["notification"]["resolution"]["reason"], "superseded");
    assert_eq!(
        db.unresolved_notification(KEY).unwrap().unwrap().id,
        "second"
    );
    assert!(db.notification_asked_by("second", "second").unwrap());
    for data in [opened, revised].into_iter().chain(
        [
            "notification.opened",
            "notification.updated",
            "notification.resolved",
        ]
        .into_iter()
        .flat_map(|kind| events(&db, kind))
        .map(|event| event.data),
    ) {
        assert!(!data.to_string().contains("private-"));
    }
}

// [queue.person-answers]
#[test]
fn a_conversation_reset_cannot_replay_the_previous_answer_or_withdrawal() {
    for finished in [false, true] {
        let db = store();
        ask(&db, "first", 1).unwrap().unwrap();
        if finished {
            db.notification_step(
                w(t(1), None),
                "first",
                &Step::Answer {
                    seen: Some(t(0)),
                    given: Given {
                        action: "choose".into(),
                        value: Some(json!("Grid")),
                        text: None,
                    },
                },
            )
            .unwrap()
            .unwrap()
            .unwrap();
            assert_eq!(media(&db, "first"), (false, false));
        }
        db.reset_session_asks(w(t(2), None), "a", &Default::default())
            .unwrap();
        let next = ask(&db, "second", 1).unwrap().unwrap();
        assert_eq!(next["notification"]["id"], "second");
        assert_eq!(next["notification"]["state"], "open");
        assert!(next["notification"]["resolution"].is_null());
    }
}

// [queue.person-answers] A session writes evidence, never a request for it or an answer.
#[test]
fn only_the_person_can_confirm_a_decision_or_ask_for_details() {
    let db = store();
    ask(&db, "first", 1).unwrap().unwrap();
    let session = Write {
        writer: "session/a",
        trust: Trust::Declared,
        ..w(t(1), None)
    };
    assert!(
        db.request_decision_info(session, "first", t(0), "Explain.")
            .unwrap()
            .is_err()
    );
    let answer = Step::Answer {
        seen: Some(t(0)),
        given: Given {
            action: "choose".into(),
            value: Some(json!("Grid")),
            text: None,
        },
    };
    assert!(
        db.notification_step(session, "first", &answer)
            .unwrap()
            .is_err()
    );
    let row = db.unresolved_notification(KEY).unwrap().unwrap();
    assert!(!row.decision().unwrap().requested);
    assert!(
        db.notification_step(w(t(1), None), "first", &answer)
            .unwrap()
            .unwrap()
            .is_some()
    );
}
