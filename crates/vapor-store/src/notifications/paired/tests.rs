// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::notifications::tests::asked;
use vapor_proto::session_views::PAIRED_ISSUER;

const HOST: &str = "fixture-host";
const SOURCE: &str = "ntf_fixture";
const ID: &str = "0123456789abcdef0123456789abcdef";
fn now() -> Timestamp {
    Timestamp::from_millis(1000)
}
fn who() -> Audience {
    Audience {
        issuer: PAIRED_ISSUER.into(),
        audience: wire::AUDIENCE.into(),
        account_id: "sample-person".into(),
        host_device_id: "laptop".into(),
        host_id: HOST.into(),
        device_id: "phone".into(),
    }
}
fn write() -> Write<'static> {
    Write {
        host: HOST,
        request_id: None,
        writer: "session/synthetic",
        trust: Trust::Declared,
        now: now(),
    }
}
fn typed_question(session: &str) -> vapor_notify::Content {
    let mut source = asked(session);
    source.request.as_mut().unwrap().answer = Some(vapor_notify::Answer {
        kind: vapor_notify::AnswerKind::Text,
        options: Vec::new(),
    });
    source
}
fn issue(db: &VaporStore) -> Review {
    db.open_notification(
        write(),
        SOURCE,
        "session/synthetic/ask/test",
        typed_question("synthetic"),
    )
    .unwrap()
    .unwrap();
    let review = db
        .prepare_notification_pair(&who(), SOURCE, now(), &["reply".into()], now(), &|_| {
            Ok(true)
        })
        .unwrap()
        .unwrap();
    assert!(
        db.show_paired_notification(&who(), &review.locator, now(), &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    assert!(
        db.approve_notification_pair(&who(), &review.locator, now(), &|_| Ok(true), &|| Some(
            now()
        ))
        .unwrap()
    );
    review
}
fn sub(loc: &Locator) -> Submission {
    Submission {
        host_id: HOST.into(),
        request_id: ID.into(),
        seen_updated: loc.seen_updated,
        action: "reply".into(),
        value: None,
        text: Some("synthetic answer".into()),
    }
}
fn status(db: &VaporStore, who: &Audience, l: &Locator) -> Disposition {
    db.notification_pair_receipt(who, l, ID, now(), &|_| Ok(true))
        .unwrap()
}
fn another_review(db: &VaporStore, recipient: &Audience) -> Option<Review> {
    db.prepare_notification_pair(recipient, SOURCE, now(), &["reply".into()], now(), &|_| {
        Ok(true)
    })
    .unwrap()
}

#[test]
fn phone_review_requires_a_session_and_an_answer_type_even_for_a_mission() {
    let mut without_session = typed_question("synthetic");
    without_session.refs.session = None;
    let mut mission_only = without_session.clone();
    mission_only.refs.mission = Some("mission".into());
    for source in [without_session, mission_only, asked("synthetic")] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        db.open_notification(write(), SOURCE, "ask/question", source)
            .unwrap()
            .unwrap();
        assert!(another_review(&db, &who()).is_none());
        let grants = db
            .notification_grants(&wire::GrantQuery {
                host_id: HOST.into(),
                after: None,
            })
            .unwrap()
            .unwrap();
        assert!(grants.grants.is_empty());
        let step = Step::Answer {
            given: vapor_notify::Given {
                action: "reply".into(),
                text: Some("local".into()),
                value: None,
            },
            seen: Some(now()),
        };
        let local = db
            .notification_step_receipt(write(), SOURCE, &step, Some("mac"))
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(local.applied);
    }
}

// spec[verify session.live.question]
#[test]
fn phone_reader_requires_the_session_and_answer_type_of_a_mission_question() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let mut source = typed_question("synthetic");
    source.refs.mission = Some("mission".into());
    db.open_notification(write(), SOURCE, "session/synthetic/ask/test", source)
        .unwrap()
        .unwrap();
    let review = another_review(&db, &who()).unwrap();
    let matches = |value| {
        serde_json::from_value::<wire::PhoneForm>(value)
            .unwrap()
            .matches(&review.locator)
    };
    assert!(matches(review.form.clone()));
    for pointer in ["/session_id", "/request/answer"] {
        let mut value = review.form.clone();
        *value.pointer_mut(pointer).unwrap() = Value::Null;
        assert!(!matches(value), "{pointer}");
    }
}

#[test]
fn a_repeated_prepare_reuses_only_an_identical_pending_review() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let active = issue(&db);
    let pending = another_review(&db, &who()).unwrap();
    assert_ne!(active.locator, pending.locator);
    let again = another_review(&db, &who()).unwrap();
    assert_eq!(again.locator, pending.locator);
    assert_eq!(again.form, pending.form);
    for other in [
        Audience {
            account_id: "other-person".into(),
            ..who()
        },
        Audience {
            host_device_id: "desktop".into(),
            ..who()
        },
        Audience {
            device_id: "other-phone".into(),
            ..who()
        },
    ] {
        let independent = another_review(&db, &other).unwrap();
        assert_ne!(independent.locator.grant_id, pending.locator.grant_id);
        assert_eq!(
            another_review(&db, &other).unwrap().locator,
            independent.locator
        );
    }
    assert!(
        db.prepare_notification_pair(&who(), SOURCE, now(), &["reply".into()], now(), &|_| Ok(
            false
        ))
        .unwrap()
        .is_none()
    );
    assert!(
        db.revoke_notification_pair(HOST, &pending.locator.grant_id)
            .unwrap()
    );
    assert_ne!(
        another_review(&db, &who()).unwrap().locator,
        pending.locator
    );
    assert_eq!(
        status(&db, &who(), &active.locator),
        Disposition::NotApplied
    );
}

// Fill a host without preparing a thousand forms. Keep the schema, mutation
// triggers, and outside witness active throughout the transaction.
fn fill_grants(db: &VaporStore, n: i64, state: &str) {
    let inner = db.inner.lock().unwrap();
    inner.conn.with_tx(|conn| {
        conn.execute(
            "WITH RECURSIVE seq(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM seq WHERE i<?1)
             INSERT INTO _vapor_paired_answers(id,host,issuer,audience,account,host_device,phone,notification,seen,actions,form_digest,state)
             SELECT 'n-'||printf('%032x',i),host,issuer,audience,account,host_device,phone,notification,seen,actions,form_digest,?2
             FROM seq CROSS JOIN (SELECT * FROM _vapor_paired_answers LIMIT 1)",
            &[n.into(), state.into()],
        )?;
        Ok(())
    }).unwrap()
}

#[test]
fn new_reviews_can_reclaim_withdrawn_slots_but_never_live_grants_or_receipts() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let active = issue(&db);
    fill_grants(&db, 1023, "withdrawn");
    let pending =
        another_review(&db, &who()).expect("withdrawn grants have no remaining authority");
    assert_ne!(pending.locator, active.locator);
    assert_eq!(
        status(&db, &who(), &active.locator),
        Disposition::NotApplied
    );

    let full = VaporStore::open_in_memory(HOST).unwrap();
    let active = issue(&full);
    let pending = another_review(&full, &who()).unwrap();
    fill_grants(&full, 1022, "spent");
    assert!(
        another_review(
            &full,
            &Audience {
                device_id: "new-phone".into(),
                ..who()
            }
        )
        .is_none()
    );
    assert_eq!(
        another_review(&full, &who()).unwrap().locator,
        pending.locator
    );
    assert_eq!(
        status(&full, &who(), &active.locator),
        Disposition::NotApplied
    );
    assert!(
        full.revoke_notification_pair(HOST, &pending.locator.grant_id)
            .unwrap()
    );
    assert!(another_review(&full, &who()).is_some());
}

#[test]
fn lost_review_ids_are_paged_without_disclosing_the_answer_or_authority() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let active = issue(&db);
    let pending = another_review(&db, &who()).unwrap();
    fill_grants(&db, 64, "spent");
    let mut query = wire::GrantQuery {
        host_id: HOST.into(),
        after: None,
    };
    let page = db.notification_grants(&query).unwrap().unwrap();
    assert!(page.matches(&query));
    assert_eq!(page.grants.len(), 64);
    let value = serde_json::to_value(&page).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 3);
    for grant in value["grants"].as_array().unwrap() {
        assert_eq!(grant.as_object().unwrap().len(), 4);
        assert!(grant["grant_id"].is_string());
        assert_eq!(grant["device_id"], "phone");
        assert_eq!(grant["notification_id"], SOURCE);
        assert!(grant["state"].is_string());
    }

    // An untrusted response cannot substitute a host, repeat a row, move
    // the cursor out of order, or append a field from the original form.
    let mut extra = value.clone();
    extra["grants"][0]["answer"] = json!("private");
    assert!(serde_json::from_value::<wire::GrantPage>(extra).is_err());
    for (key, v) in [("host_id", json!("other")), ("next", json!("n-bad"))] {
        let mut wrong = value.clone();
        wrong[key] = v;
        assert!(
            !serde_json::from_value::<wire::GrantPage>(wrong)
                .unwrap()
                .matches(&query)
        );
    }
    let mut duplicate = value.clone();
    duplicate["grants"][1] = value["grants"][0].clone();
    assert!(
        !serde_json::from_value::<wire::GrantPage>(duplicate)
            .unwrap()
            .matches(&query)
    );

    query.after = page.next.clone();
    assert!(query.after.is_some());
    assert!(!page.matches(&query));
    let tail = db.notification_grants(&query).unwrap().unwrap();
    assert_eq!(tail.grants.len(), 2);
    assert!(tail.next.is_none());
    let ids: std::collections::BTreeSet<_> = page
        .grants
        .iter()
        .chain(&tail.grants)
        .map(|g| &g.grant_id)
        .collect();
    assert_eq!(ids.len(), 66);
    assert!(ids.contains(&pending.locator.grant_id));
    assert!(ids.contains(&active.locator.grant_id));
    assert!(
        db.revoke_notification_pair(HOST, &pending.locator.grant_id)
            .unwrap()
    );
    assert_eq!(
        status(&db, &who(), &active.locator),
        Disposition::NotApplied
    );
    query.after = Some("malformed".into());
    assert!(db.notification_grants(&query).unwrap().is_none());
    query.after = None;
    query.host_id = "different-host".into();
    assert!(db.notification_grants(&query).unwrap().is_none());
}

#[test]
fn losing_the_witness_with_only_a_paired_mailbox_grant_withdraws_it() {
    let dir = std::env::temp_dir().join(format!(
        "paired-mailbox-witness-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("store.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let locator = issue(&db).locator;
    drop(db);
    let reopened = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(status(&reopened, &who(), &locator), Disposition::NotApplied);
    drop(reopened);
    std::fs::remove_file(dir.join("store.db.session-views")).unwrap();
    let reopened = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(
        status(&reopened, &who(), &locator),
        Disposition::Unavailable
    );
    drop(reopened);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn one_reviewed_generation_and_action_survive_a_lost_reply_without_disclosing_the_answer() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let r = issue(&db);
    let loc = &r.locator;
    let shown = db
        .show_paired_notification(&who(), loc, now(), &|_| Ok(true))
        .unwrap()
        .unwrap();
    assert_eq!(shown, r.form);
    assert!(
        shown.get("key").is_none()
            && shown.get("resolution").is_none()
            && shown.get("refs").is_none()
    );
    assert_eq!(shown["request"]["actions"].as_array().unwrap().len(), 1);
    assert_eq!(status(&db, &who(), loc), Disposition::NotApplied);
    assert!(
        db.show_paired_notification(&who(), loc, now(), &|s| Ok(!s.contains("database")))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        db.notification_pair_receipt(&who(), loc, ID, now(), &|s| Ok(!s.contains("database")))
            .unwrap(),
        Disposition::Unavailable
    );
    for other in [
        Audience {
            device_id: "another".into(),
            ..who()
        },
        Audience {
            account_id: "other".into(),
            ..who()
        },
        Audience {
            host_device_id: "new-laptop".into(),
            ..who()
        },
        Audience {
            audience: "vapor.sessions.paired.v1".into(),
            ..who()
        },
        Audience {
            issuer: "https://example.invalid".into(),
            ..who()
        },
    ] {
        assert!(
            db.show_paired_notification(&other, loc, now(), &|_| Ok(true))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.answer_notification_pair(&other, loc, &sub(loc), now(), &|_| Ok(true), &|| Some(
                now()
            ))
            .unwrap()
            .disposition,
            Disposition::Unavailable
        );
        assert_eq!(status(&db, &other, loc), Disposition::Unavailable);
    }
    let invalid = Submission {
        action: "dismiss".into(),
        ..sub(loc)
    };
    assert_eq!(
        db.answer_notification_pair(&who(), loc, &invalid, now(), &|_| Ok(true), &|| Some(now()))
            .unwrap()
            .disposition,
        Disposition::Unavailable
    );
    assert_eq!(status(&db, &who(), loc), Disposition::NotApplied);
    let first = db
        .answer_notification_pair(
            &who(),
            loc,
            &sub(loc),
            now(),
            &|_| Ok(true),
            &|| Some(now()),
        )
        .unwrap();
    assert_eq!(first.disposition, Disposition::Applied);
    assert!(first.into_newly_applied().is_some());
    let original = db.notification(SOURCE).unwrap().unwrap();
    assert_eq!(original.life.resolution.unwrap().text, sub(loc).text);
    // A receipt identifies the original submission after its text expires.
    // spec[ref notification.answer.first-wins]
    assert_eq!(
        db.prune_notification_text(now().millis() + 1, 10).unwrap(),
        1
    );
    let pruned = db.notification(SOURCE).unwrap().unwrap();
    assert!(pruned.content.body.is_none());
    assert!(pruned.life.resolution.unwrap().text.is_none());
    let lost = db
        .answer_notification_pair(
            &who(),
            loc,
            &sub(loc),
            now(),
            &|_| Ok(true),
            &|| Some(now()),
        )
        .unwrap();
    assert_eq!(lost.disposition, Disposition::Applied);
    assert!(lost.into_newly_applied().is_none());
    let different = Submission {
        text: Some("another answer".into()),
        ..sub(loc)
    };
    assert_eq!(
        db.answer_notification_pair(&who(), loc, &different, now(), &|_| Ok(true), &|| Some(
            now()
        ))
        .unwrap()
        .disposition,
        Disposition::Unavailable
    );
    assert_eq!(status(&db, &who(), loc), Disposition::Applied);
    assert!(
        db.show_paired_notification(&who(), loc, now(), &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    assert!(db.revoke_notification_pair(HOST, &loc.grant_id).unwrap());
    assert_eq!(status(&db, &who(), loc), Disposition::Unavailable);
}

#[test]
fn reminding_the_person_preserves_the_reviewed_mailbox_generation() {
    // spec[ref notification.answer.seen-version]
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let review = issue(&db);
    let loc = &review.locator;
    let other = Audience {
        device_id: "tablet".into(),
        ..who()
    };
    let pending = another_review(&db, &other).unwrap();
    let due = db
        .notification(SOURCE)
        .unwrap()
        .unwrap()
        .life
        .remind_at
        .unwrap();
    let tick = Write {
        writer: "daemon",
        trust: Trust::Internal,
        now: due,
        ..write()
    };
    db.notification_step(tick, SOURCE, &Step::Due)
        .unwrap()
        .unwrap()
        .unwrap();
    let life = db.notification(SOURCE).unwrap().unwrap().life;
    assert_eq!(life.updated, loc.seen_updated);
    assert!(life.remind_at.unwrap() > due);
    assert_eq!(
        db.show_paired_notification(&who(), loc, due, &|_| Ok(true))
            .unwrap(),
        Some(review.form),
    );
    assert!(
        db.approve_notification_pair(&other, &pending.locator, due, &|_| Ok(true), &|| Some(due),)
            .unwrap()
    );
    let answer = db
        .answer_notification_pair(&who(), loc, &sub(loc), due, &|_| Ok(true), &|| Some(due))
        .unwrap();
    assert_eq!(answer.disposition, Disposition::Applied);
    assert_eq!(
        db.notification_pair_receipt(&other, &pending.locator, ID, due, &|_| Ok(true))
            .unwrap(),
        Disposition::AlreadyResolvedElsewhere
    );
}

#[test]
fn identical_timestamp_and_restored_form_bytes_never_resurrect_a_grant() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let loc = issue(&db).locator;
    // New normal reports advance the logical millisecond. A restored/imported source can
    // replace the displayed bytes without changing the caller's observed updated value.
    let rewrite = |title: &str| {
        db.inner
            .lock()
            .unwrap()
            .conn
            .with_tx(|tx| {
                tx.execute_cached(
                    "UPDATE notifications SET title=?1 WHERE id=?2",
                    &[title.into(), SOURCE.into()],
                )?;
                Ok(())
            })
            .unwrap()
    };
    rewrite("Rewritten at the very same instant");
    assert_eq!(
        db.notification(SOURCE).unwrap().unwrap().life.updated,
        loc.seen_updated
    );
    assert!(
        db.show_paired_notification(&who(), &loc, now(), &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    rewrite(&typed_question("synthetic").title);
    assert!(
        db.show_paired_notification(&who(), &loc, now(), &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        db.answer_notification_pair(&who(), &loc, &sub(&loc), now(), &|_| Ok(true), &|| Some(
            now()
        ))
        .unwrap()
        .disposition,
        Disposition::Unavailable
    );
}

#[test]
fn another_writer_cannot_expose_their_answer_through_a_paired_receipt() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let loc = issue(&db).locator;
    let step = Step::Answer {
        given: sub(&loc).given(),
        seen: Some(loc.seen_updated),
    };
    db.notification_step_receipt(write(), SOURCE, &step, Some("mac"))
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        status(&db, &who(), &loc),
        Disposition::AlreadyResolvedElsewhere
    );
    assert!(
        db.show_paired_notification(&who(), &loc, now(), &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    let receipt = wire::Receipt {
        request_id: ID.into(),
        disposition: status(&db, &who(), &loc),
    };
    assert_eq!(
        serde_json::to_value(receipt).unwrap(),
        json!({"request_id":ID,"disposition":"already_resolved_elsewhere"})
    );
}

#[test]
fn restoring_the_product_database_alone_cannot_redeliver_after_commit() {
    let dir = std::env::temp_dir().join(format!(
        "vapor-paired-answer-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("store.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let loc = issue(&db).locator;
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(
        db.answer_notification_pair(&who(), &loc, &sub(&loc), now(), &|_| Ok(true), &|| Some(
            now()
        ))
        .unwrap()
        .disposition,
        Disposition::Applied
    );
    drop(db);
    std::fs::write(&path, before).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(status(&db, &who(), &loc), Disposition::Unavailable);
    assert!(
        db.answer_notification_pair(&who(), &loc, &sub(&loc), now(), &|_| Ok(true), &|| Some(
            now()
        ))
        .unwrap()
        .into_newly_applied()
        .is_none()
    );
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_enrolled_writers_can_only_apply_one_mailbox_transition() {
    use std::sync::{Arc, Barrier};
    let dir = std::env::temp_dir().join(format!(
        "vapor-paired-race-{}",
        crate::mission_shadow::mint_id(2).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("store.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let first = issue(&db).locator;
    let second_who = Audience {
        device_id: "second-iphone".into(),
        ..who()
    };
    let second = db
        .prepare_notification_pair(
            &second_who,
            SOURCE,
            now(),
            &["reply".into()],
            now(),
            &|_| Ok(true),
        )
        .unwrap()
        .unwrap()
        .locator;
    assert!(
        db.approve_notification_pair(&second_who, &second, now(), &|_| Ok(true), &|| Some(now()))
            .unwrap()
    );
    let second_db = VaporStore::open(&path, HOST).unwrap();
    let meet = Arc::new(Barrier::new(2));
    let result = std::thread::scope(|scope| {
        let answer = |db: VaporStore, who: Audience, locator: Locator, meet: Arc<Barrier>| {
            meet.wait();
            let reply = db
                .answer_notification_pair(
                    &who,
                    &locator,
                    &sub(&locator),
                    now(),
                    &|_| Ok(true),
                    &|| Some(now()),
                )
                .unwrap();
            (reply.disposition, reply.into_newly_applied().is_some())
        };
        let second_meet = Arc::clone(&meet);
        let a = scope.spawn(move || answer(db, who(), first, meet));
        let b = scope.spawn(move || answer(second_db, second_who, second, second_meet));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(
        result
            .iter()
            .filter(|x| **x == (Disposition::Applied, true))
            .count(),
        1
    );
    assert_eq!(
        result
            .iter()
            .filter(|x| **x == (Disposition::AlreadyResolvedElsewhere, false))
            .count(),
        1
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_host_task_identifier_is_visible_only_if_its_registered_value_is_clear() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    assert!(!crate::scrub::is_host_task_id(
        "task-00000000000000000001-0007"
    ));
    assert!(crate::scrub::is_host_task_id("task-0-0"));
    let task_id = "task-1800000000-7";
    let content = typed_question(task_id);
    db.open_notification(
        write(),
        SOURCE,
        "session/fixed/ask/question",
        content.clone(),
    )
    .unwrap()
    .unwrap();
    let generation = db.notification(SOURCE).unwrap().unwrap().life.updated;
    let review = db
        .prepare_notification_pair(
            &who(),
            SOURCE,
            generation,
            &["reply".into()],
            now(),
            &|_| Ok(true),
        )
        .unwrap()
        .unwrap();
    assert!(
        db.approve_notification_pair(&who(), &review.locator, now(), &|_| Ok(true), &|| Some(
            now()
        ))
        .unwrap()
    );
    assert_eq!(
        db.show_paired_notification(&who(), &review.locator, now(), &|_| Ok(true))
            .unwrap()
            .unwrap()["session_id"],
        task_id
    );
    assert!(
        db.show_paired_notification(&who(), &review.locator, now(), &|text| Ok(
            !text.contains(task_id)
        ))
        .unwrap()
        .is_none()
    );
    let mut free_text = content;
    free_text.title = task_id.into();
    db.open_notification(write(), "ntf_other", "session/fixed/ask/other", free_text)
        .unwrap()
        .unwrap();
    assert!(
        db.prepare_notification_pair(
            &who(),
            "ntf_other",
            now(),
            &["reply".into()],
            now(),
            &|_| Ok(true)
        )
        .unwrap()
        .is_none()
    );
}

#[test]
fn all_normal_notification_writes_seek_only_the_changing_source() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let inner = db.inner.lock().unwrap();
    for states in ["'pending','active'", "'pending','active','elsewhere'"] {
        let explain = format!(
            "EXPLAIN QUERY PLAN UPDATE _vapor_paired_answers SET state='withdrawn'
            WHERE notification=?1 AND state IN ({states})"
        );
        let rows = inner.conn.query(&explain, &[SOURCE.into()]).unwrap();
        assert!(
            rows.iter().any(|r| r
                .get_string(3)
                .contains("SEARCH _vapor_paired_answers USING INDEX")
                && r.get_string(3).contains("(notification=?)")),
            "{:?}",
            rows.iter().map(|r| r.get_string(3)).collect::<Vec<_>>()
        );
    }
}

#[test]
fn the_sdk_refuses_shapes_a_host_cannot_offer_in_a_mailbox() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let r = issue(&db);
    let matches = |form: Value| {
        serde_json::from_value::<wire::PhoneForm>(form).is_ok_and(|s| s.matches(&r.locator))
    };
    assert!(matches(r.form.clone()));
    for answer in [
        json!({"kind":"choice","options":[]}),
        json!({"kind":"multi","options":["a","a"]}),
        json!({"kind":"approval","options":["allow","decline"]}),
        json!({"kind":"text","options":["bad","option"]}),
    ] {
        let mut form = r.form.clone();
        form["request"]["answer"] = answer;
        assert!(!matches(form));
    }
    let mut form = r.form.clone();
    form["request"]["actions"][0]["label"] = json!("a".repeat(250));
    assert!(!matches(form));
    let mut form = r.form.clone();
    form["title"] = json!("question\nfor two lines");
    assert!(!matches(form));
    let mut form = r.form;
    form["resolution"] = json!({"text":"another actor's content"});
    assert!(!matches(form));
}

#[test]
fn signed_out_link_at_the_writer_cannot_consume_an_authorized_mailbox() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let r = issue(&db);
    let loc = &r.locator;
    let connected = std::cell::Cell::new(true);
    let result = db
        .answer_notification_pair(
            &who(),
            loc,
            &sub(loc),
            now(),
            &|_| {
                connected.set(false);
                Ok(true)
            },
            &|| connected.get().then(now),
        )
        .unwrap();
    assert_eq!(result.disposition, Disposition::Unavailable);
    assert!(result.into_newly_applied().is_none());
    assert_eq!(status(&db, &who(), loc), Disposition::NotApplied);
}

#[test]
fn a_delayed_claim_cannot_cross_the_offered_forms_host_clock_deadline() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let mut source = typed_question("synthetic");
    let due = Timestamp::from_millis(now().millis() + 10);
    source.request.as_mut().unwrap().expires = Some(due);
    db.open_notification(write(), SOURCE, "session/synthetic/ask/expiry", source)
        .unwrap()
        .unwrap();
    let review = db
        .prepare_notification_pair(&who(), SOURCE, now(), &["reply".into()], now(), &|_| {
            Ok(true)
        })
        .unwrap()
        .unwrap();
    let loc = &review.locator;
    assert!(
        db.approve_notification_pair(&who(), loc, now(), &|_| Ok(true), &|| Some(now()))
            .unwrap()
    );
    let result = db
        .answer_notification_pair(&who(), loc, &sub(loc), now(), &|_| Ok(true), &|| Some(due))
        .unwrap();
    assert_eq!(result.disposition, Disposition::Unavailable);
    assert!(result.into_newly_applied().is_none());
    assert_eq!(
        db.notification_pair_receipt(&who(), loc, ID, due, &|_| Ok(true))
            .unwrap(),
        Disposition::Unavailable
    );
}

#[test]
fn signing_out_while_reviewing_an_approval_leaves_the_grant_pending() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    db.open_notification(
        write(),
        SOURCE,
        "session/synthetic/ask/approval",
        typed_question("synthetic"),
    )
    .unwrap()
    .unwrap();
    let review = db
        .prepare_notification_pair(&who(), SOURCE, now(), &["reply".into()], now(), &|_| {
            Ok(true)
        })
        .unwrap()
        .unwrap();
    let loc = &review.locator;
    let connected = std::cell::Cell::new(true);
    let admitted = db
        .approve_notification_pair(
            &who(),
            loc,
            now(),
            &|_| {
                connected.set(false);
                Ok(true)
            },
            &|| connected.get().then(now),
        )
        .unwrap();
    assert!(!connected.get());
    assert!(!admitted);
    connected.set(true);
    assert!(
        db.pending_notification_form(&who(), loc, now(), &|_| Ok(true))
            .unwrap()
            .is_some()
    );
    assert!(
        db.show_paired_notification(&who(), loc, now(), &|_| Ok(true))
            .unwrap()
            .is_none()
    );
}

#[test]
fn reaching_the_form_deadline_while_approving_leaves_the_phone_unadmitted() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let due = Timestamp::from_millis(now().millis() + 10);
    let mut source = typed_question("synthetic");
    source.request.as_mut().unwrap().expires = Some(due);
    db.open_notification(write(), SOURCE, "session/synthetic/ask/grant-clock", source)
        .unwrap()
        .unwrap();
    let review = db
        .prepare_notification_pair(&who(), SOURCE, now(), &["reply".into()], now(), &|_| {
            Ok(true)
        })
        .unwrap()
        .unwrap();
    let clock = std::cell::Cell::new(now());
    let check = |_: &str| {
        clock.set(due);
        Ok(true)
    };
    let approved = db
        .approve_notification_pair(&who(), &review.locator, now(), &check, &|| {
            Some(clock.get())
        })
        .unwrap();
    assert_eq!(clock.get(), due);
    assert!(!approved);
    assert!(
        db.pending_notification_form(&who(), &review.locator, now(), &|_| Ok(true))
            .unwrap()
            .is_some()
    );
}

mod decisions;
