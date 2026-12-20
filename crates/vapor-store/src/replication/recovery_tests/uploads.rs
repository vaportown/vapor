// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Exercise the upload decision across process boundaries and every write.
use super::*;
use crate::replication::UploadKind::{Forum, Plugins, Sessions};
use std::sync::atomic::{AtomicUsize, Ordering};

fn reviewed(
    db: &VaporStore,
    call: impl Fn(&str, &str, Vec<u8>) -> Result<Vec<u8>, String> + Sync,
) -> ExchangePage {
    let client = Relay(&call as &Response<'_>);
    let mut exchange = std::pin::pin!(exchange_reviewed(&client, db, "writer", false, true));
    let Poll::Ready(page) = exchange
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    else {
        panic!("fixture transport yielded");
    };
    page.unwrap()
}

fn choose_uploads(db: &VaporStore, queued: &[UploadKind], future: &[UploadKind]) -> UploadPreview {
    let preview = db.sync_upload_preview().unwrap();
    db.set_sync_uploads(&preview.revision, queued, future)
        .unwrap()
}

fn linked() -> VaporStore {
    let db = VaporStore::open_in_memory("writer").unwrap();
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    db
}

fn category(preview: &UploadPreview, kind: UploadKind) -> &UploadCategory {
    preview
        .categories
        .iter()
        .find(|c| c.category == kind)
        .unwrap()
}

fn denied(method: &str, _: &str, _: Vec<u8>) -> Result<Vec<u8>, String> {
    panic!("unexpected {method}")
}

#[test]
fn a_pause_invalidates_outstanding_reviews_even_before_the_first_edit() {
    let db = linked();
    let initial = db.sync_upload_preview().unwrap();
    assert_eq!(initial.categories.len(), 3);
    assert_eq!(initial.unclassified, 0);
    assert!(
        initial
            .categories
            .iter()
            .all(|c| c.queued == 0 && c.bytes == 0 && c.approved == 0)
    );
    let pause = db.pause_sync_uploads().unwrap();
    assert_ne!(initial.revision, pause.revision);
    assert!(
        db.set_sync_uploads(&initial.revision, &[], &[Sessions])
            .is_err()
    );
    assert_ne!(pause.revision, db.pause_sync_uploads().unwrap().revision);
}

#[test]
fn a_damaged_pin_cannot_prevent_emergency_pause() {
    let db = linked();
    ask(&db, "private");
    choose_uploads(&db, &[Forum], &[Forum]);
    let replace = |value: &str| {
        db.inner
            .lock()
            .unwrap()
            .conn
            .execute(
                "UPDATE _vapor_meta SET value=?1 WHERE key='sync_account'",
                &[value.into()],
            )
            .unwrap()
    };
    replace("{");
    let _ = db.pause_sync_uploads();
    replace(r#"["https://relay.invalid","owner"]"#);
    assert!(!db.has_approved_ops().unwrap());
    reviewed(&db, denied);
}

// Scheduling a waiting Mission reads Forum rows. A row that cannot be read
// must not keep the uploads approved.
#[test]
fn a_damaged_waited_question_cannot_prevent_a_pause_or_an_empty_choice() {
    for empty_choice in [false, true] {
        let (db, _, _) = super::waiting_on_answer_choice(4_000_000_010);
        choose_uploads(&db, &[Forum], &[Forum]);
        assert!(db.has_approved_ops().unwrap());
        // One pass of the supervisor parks the Mission until its answer is ready.
        assert!(db.mission_admit("writer", 500).unwrap().is_none());
        let preview = db.sync_upload_preview().unwrap();
        db.inner
            .lock()
            .unwrap()
            .conn
            .exec_batch(
                "CREATE TEMP TRIGGER damage BEFORE UPDATE OF due ON mission_records
                 WHEN NEW.due IS NOT OLD.due AND NEW.waiting_question IS NOT NULL
                 BEGIN SELECT raise(ABORT,'damaged'); END;",
            )
            .unwrap();
        if empty_choice {
            db.set_sync_uploads(&preview.revision, &[], &[]).unwrap();
        } else {
            db.pause_sync_uploads().unwrap();
        }
        assert!(!db.has_approved_ops().unwrap());
        // A failed wake leaves the question parked. A preview cannot consume it.
        assert!(db.mission_admit("writer", 500).unwrap().is_none());
        db.sync_upload_preview().unwrap();
        assert!(db.mission_admit("writer", 500).unwrap().is_none());
        db.inner
            .lock()
            .unwrap()
            .conn
            .exec_batch("DROP TRIGGER damage")
            .unwrap();
        db.sync_upload_preview().unwrap();
        assert!(db.mission_admit("writer", 500).unwrap().is_some());
        assert!(!db.mission_waiting_for_answer("writer").unwrap());
    }
}

#[test]
fn malformed_metadata_cannot_turn_a_paired_store_into_an_unrestricted_writer() {
    for damage in [
        "UPDATE _vapor_meta SET value=x'ff' WHERE key='sync_account'",
        "INSERT INTO _vapor_meta VALUES('sync_legacy_head',x'ff')",
    ] {
        let db = linked();
        ask(&db, "private");
        assert!(db.has_sendable_ops().unwrap());
        db.inner.lock().unwrap().conn.exec_batch(damage).unwrap();
        assert!(!db.has_sendable_ops().unwrap());
        run(&db, false, true, denied);
    }
}

// Binding an account the review cannot name would leave uploads off with
// no way to approve them. Refuse the bind so the caller reports it.
#[test]
fn an_account_the_review_cannot_name_is_refused_when_binding() {
    for account in [
        "user name",
        "tab\tbed",
        "line\nbreak",
        "caf\u{e9}",
        "",
        &"x".repeat(257),
    ] {
        let db = VaporStore::open_in_memory("host").unwrap();
        let error = db
            .bind_sync_account("https://relay.invalid/", account)
            .unwrap_err();
        assert_eq!(
            error,
            "The relay returned an account ID that Vapor cannot use."
        );
        assert_eq!(db.sync_upload_preview().unwrap().account, None);
    }
    let db = VaporStore::open_in_memory("host").unwrap();
    db.bind_sync_account("https://relay.invalid/", "usr_42.a-b:c@d+e")
        .unwrap();
    assert!(db.sync_upload_preview().unwrap().account.is_some());
}

#[test]
fn a_destination_with_url_credentials_or_a_path_cannot_be_previewed_or_approved() {
    for origin in [
        "https://private@relay.invalid",
        "https://relay.invalid/private",
        "https://relay.invalid?private",
    ] {
        let db = VaporStore::open_in_memory("writer").unwrap();
        db.bind_sync_account(origin, "owner").unwrap();
        let before = db.sync_upload_preview().unwrap();
        assert!(!serde_json::to_string(&before).unwrap().contains("private"));
        assert!(before.account.is_none() && before.origin.is_none());
        assert!(
            db.set_sync_uploads(&before.revision, &[], &[Forum])
                .is_err()
        );
    }
}

#[test]
fn adopted_or_sealed_queues_do_not_spin_a_legacy_scheduler() {
    let db = linked();
    ask(&db, "private");
    assert!(db.has_sendable_ops().unwrap());
    reviewed(&db, denied);
    assert!(!db.has_sendable_ops().unwrap());
    let initial = db.sync_upload_preview().unwrap();
    let other = linked();
    ask(&other, "private");
    assert_ne!(
        other.sync_upload_preview().unwrap().revision,
        initial.revision
    );
    assert!(
        other
            .set_sync_uploads(&initial.revision, &[Forum], &[])
            .is_err()
    );
    choose_uploads(&db, &[Forum], &[]);
    assert!(db.has_sendable_ops().unwrap());
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch("INSERT INTO _vapor_meta VALUES('sync_legacy_off','not-a-number')")
        .unwrap();
    assert!(!db.has_sendable_ops().unwrap());
}

// The model knows only whether each logical record was reviewed, held, or
// replaced. It does not use the implementation's sequence cutoff or SQL view.
#[derive(Default, Clone, Copy)]
struct Model {
    queued: bool,
    deferred: bool,
    held: bool,
    approved: bool,
}

fn check_history(steps: &[(u8, usize, u8)]) {
    use std::collections::BTreeSet;
    let db = linked();
    let id = |i| {
        db.forum_post("p", None, "thread", "agent", "post", i)
            .unwrap()
            .1
            .id
    };
    let (a, b) = (id(1), id(2));
    db.ack_pushed_ops(i64::MAX).unwrap();
    db.sync_upload_preview().unwrap();
    let keys = [
        ("session", "s"),
        ("session", "t"),
        ("forum_post", &a),
        ("forum_post", &b),
        ("account", "a"),
        ("account", "b"),
    ];
    let pk = |i: usize| json!([keys[i].0, keys[i].1, "example"]).to_string();
    let kinds = [Sessions, Forum, Plugins];
    let mut future = [false; 3];
    let mut entries = [Model::default(); 6];
    for (step, &(op, id, choices)) in steps.iter().enumerate() {
        let mut edit = entries[id];
        match op {
            0..=2 => {
                let (kind, key) = keys[id];
                db.patch_record_facet(
                    kind,
                    key,
                    "example",
                    &json!({"revision":step}),
                    step as u64 + 1,
                )
                .unwrap();
                entries[id] = Model {
                    queued: true,
                    deferred: false,
                    approved: future[id / 2] && !edit.held,
                    held: edit.held,
                };
            }
            3 | 4 => {
                // Half the choices use a preview taken before one more edit.
                let stale = (op == 4).then(|| db.sync_upload_preview().unwrap());
                if stale.is_some() {
                    let (kind, key) = keys[id];
                    let value = json!({"late":step});
                    db.patch_record_facet(kind, key, "example", &value, step as u64 + 1)
                        .unwrap();
                    entries[id].queued = true;
                    entries[id].deferred = false;
                }
                let selected = |n: usize| {
                    kinds
                        .into_iter()
                        .enumerate()
                        .filter(|(i, _)| (choices >> (i + n)) & 1 != 0)
                        .map(|(_, k)| k)
                        .collect::<Vec<_>>()
                };
                let (q, f) = (selected(0), selected(3));
                match &stale {
                    Some(view) => db.set_sync_uploads(&view.revision, &q, &f).unwrap(),
                    None => choose_uploads(&db, &q, &f),
                };
                future = kinds.map(|k| f.contains(&k));
                for (i, e) in entries.iter_mut().enumerate() {
                    let kind = &kinds[i / 2];
                    // The late edit was never counted. Only the future set covers it.
                    let late = stale.is_some() && i == id;
                    e.approved = e.queued && q.contains(kind) && (!late || f.contains(kind));
                    e.held = e.queued && !e.approved;
                }
            }
            5 if edit.queued => {
                let seq = db
                    .inner
                    .lock()
                    .unwrap()
                    .conn
                    .query(
                        "SELECT local_seq FROM _vapor_outbox WHERE pk=?1",
                        &[pk(id).into()],
                    )
                    .unwrap()[0]
                    .get_i64(0);
                if edit.deferred {
                    assert!(db.retry_sync_issue(seq).unwrap());
                } else {
                    db.defer_oversize_op(seq).unwrap();
                }
                edit.deferred = !edit.deferred;
                entries[id] = edit;
            }
            6 => {
                db.pause_sync_uploads().unwrap();
                future = [false; 3];
                for e in &mut entries {
                    e.approved = false;
                }
            }
            _ => {
                let expected = entries
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| e.approved && !e.deferred)
                    .map(|(i, _)| pk(i))
                    .collect::<BTreeSet<_>>();
                let reply = reviewed(&db, |method, _, bytes| {
                    assert_eq!(method, "POST");
                    let request: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(request.ops.len(), expected.len());
                    assert_eq!(
                        request
                            .ops
                            .into_iter()
                            .map(|op| op.pk)
                            .collect::<BTreeSet<_>>(),
                        expected
                    );
                    receipt(&bytes)
                });
                assert!(reply.write_error.is_none());
                for e in &mut entries {
                    if e.approved && !e.deferred {
                        *e = Model::default();
                    }
                }
            }
        }
        assert_eq!(
            db.has_approved_ops().unwrap(),
            entries.iter().any(|e| e.approved && !e.deferred)
        );
        let summary = db.sync_upload_preview().unwrap();
        for (i, k) in kinds.into_iter().enumerate() {
            let group = category(&summary, k);
            let pair = &entries[2 * i..2 * i + 2];
            assert_eq!(
                group.queued,
                pair.iter().filter(|e| e.queued).count() as u64
            );
            assert_eq!(
                group.deferred,
                pair.iter().filter(|e| e.deferred).count() as u64
            );
            assert_eq!(
                group.approved,
                pair.iter().filter(|e| e.approved).count() as u64
            );
            assert_eq!(group.future, future[i]);
        }
    }
}

proptest::proptest! {
    // Eight histories keep the timed run short. Set UPLOAD_MODEL_CASES for a longer search.
    #![proptest_config(proptest::test_runner::Config::with_cases(
        std::env::var("UPLOAD_MODEL_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(8)
    ))]
    #[test]
    fn upload_choices_match_an_independent_model(
        steps in proptest::collection::vec((0u8..9,0usize..6,0u8..64),5..16)
    ) {
        check_history(&steps);
    }
}

#[test]
fn rotating_an_identical_choice_stops_a_split_retry_without_acknowledging_the_batch() {
    let db = linked();
    ask(&db, "first");
    ask(&db, "second");
    choose_uploads(&db, &[Forum], &[]);
    let calls = AtomicUsize::new(0);
    let reply = reviewed(&db, |method, _, _| {
        assert_eq!(method, "POST");
        assert_eq!(calls.fetch_add(1, Ordering::SeqCst), 0);
        db.pause_sync_uploads().unwrap();
        choose_uploads(&db, &[Forum], &[]);
        Err("relay returned HTTP 413".into())
    });
    assert!(reply.write_error.is_some());
    assert_eq!(db.outbox_len().unwrap(), 2);
    assert_eq!(db.sync_queue_status().unwrap().deferred, 0);
    reviewed(&db, |_, _, bytes| receipt(&bytes));
    assert_eq!(db.outbox_len().unwrap(), 0);
}

#[test]
fn changed_repaired_or_unrecognized_rows_stay_here() {
    let db = linked();
    ask(&db, "private");
    choose_uploads(&db, &[Forum], &[Sessions, Forum, Plugins]);
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch(
            "UPDATE _vapor_outbox SET envelope_json=replace(envelope_json,'private','changed');
         INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc)
         VALUES('plugin:local','private-table','private-key','upsert','1'),
               ('core','core_record_facets','not-json','upsert','2'),
               ('core','core_record_facets','[\"session\",{},true]','upsert','3'),
               ('core','core_record_facets','[\"forum_post\",\"orphan\",\"n\"]','upsert','4'),
               ('core','core_record_facets',x'00ffee','upsert','5'),
               ('core','core_record_facets',json_array('session',hex(zeroblob(1024)),'example'),'upsert','6'),
               ('plugin:forum','posts','no-post','upsert','7'),
               ('plugin:forum','answer_revisions','no-answer','upsert','8');
         INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc,envelope_json)
         VALUES('plugin:forum','decisions','missing','upsert','9',json_object('answer_revision_id','absent')),
               ('plugin:forum','decisions','invalid','upsert','10',json_object('answer_revision_id',json_array()))",
        )
        .unwrap();
    // The repaired edit left the scheduling index with its approval.
    let indexed = db
        .inner
        .lock()
        .unwrap()
        .conn
        .query("SELECT count(*) FROM _vapor_upload_ready", &[])
        .unwrap()[0]
        .get_i64(0);
    assert_eq!(indexed, 0);
    let shown = db.sync_upload_preview().unwrap();
    assert_eq!(shown.unclassified, 10);
    assert!(!serde_json::to_string(&shown).unwrap().contains("private"));
    assert_eq!(category(&shown, Forum).approved, 0);
    reviewed(&db, denied);
    choose_uploads(&db, &[Sessions, Forum, Plugins], &[]);
    reviewed(&db, |_, _, bytes| {
        let req: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(req.ops.len(), 1);
        assert_eq!(req.ops[0].envelope["question"], "changed");
        receipt(&bytes)
    });
    assert_eq!(db.outbox_len().unwrap(), 10);
}

#[test]
fn an_old_composite_key_cannot_export_a_local_path_as_an_identifier() {
    let db = linked();
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch(
            "INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc) VALUES
         ('core','core_record_facets',json_array('session','/private/work','example'),'upsert','1'),
         ('core','core_record_facets',json_array('account','owner','../private'),'upsert','2'),
         ('core','core_record_facets',json_array('project','private','example'),'upsert','3')",
        )
        .unwrap();
    let view = choose_uploads(&db, &[Sessions, Plugins], &[]);
    assert!(!serde_json::to_string(&view).unwrap().contains("private"));
    reviewed(&db, denied);
    assert!(!db.has_approved_ops().unwrap());
    assert_eq!(db.sync_queue_status().unwrap().deferred, 3);
    for issue in db.sync_issues(3).unwrap() {
        assert!(!issue.retryable);
        assert!(!db.retry_sync_issue(issue.local_seq).unwrap());
    }
}

#[test]
fn a_session_icon_cannot_upload_a_json_object_with_the_same_digest() {
    let db = linked();
    let digest = db.put_blob("application/json", br#""private""#, 1).unwrap();
    db.patch_record_facet(
        "session",
        "s",
        "session-art",
        &json!({"icon_sha256":digest}),
        2,
    )
    .unwrap();
    choose_uploads(&db, &[Sessions], &[]);
    reviewed(&db, denied);
    assert_eq!(db.sync_queue_status().unwrap().deferred, 1);
}

#[test]
fn a_legacy_pointer_cannot_turn_an_approved_row_into_a_read_of_an_unrelated_object() {
    let db = linked();
    let bytes = br#""private""#;
    let digest = db.put_blob("application/json", bytes, 1).unwrap();
    ask(&db, "public");
    let reference =
        json!({"_vapor_blob": {"sha256":digest,"mime":"application/json","bytes":bytes.len()}});
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE _vapor_outbox SET envelope_json=json_set(envelope_json,'$.question',json(?1))",
            &[reference.to_string().into()],
        )
        .unwrap();
    choose_uploads(&db, &[Forum], &[]);
    reviewed(&db, denied);
    assert_eq!(db.sync_queue_status().unwrap().deferred, 1);
}

#[test]
fn future_only_does_not_copy_a_skipped_question_into_a_new_decision_or_publish_a_reply() {
    let db = linked();
    let id = ask(&db, "private-title");
    let (thread, post) = db
        .forum_post("p", None, "private-thread", "agent", "private-post", 1)
        .unwrap();
    db.upsert_task(&crate::tests::sample_task("s", "private-title", 1))
        .unwrap();
    choose_uploads(&db, &[], &[Forum, Sessions]);
    db.forum_answer_question(&id, "author", "new-answer", true, 2)
        .unwrap();
    db.forum_post("p", Some(&thread.id), "", "agent", "new-reply", 2)
        .unwrap();
    for (kind, key) in [("session", "s"), ("forum_post", &post.id)] {
        db.patch_record_facet(kind, key, "example", &json!({"v":1}), 12)
            .unwrap();
    }
    assert!(!db.has_approved_ops().unwrap());
    let view = db.sync_upload_preview().unwrap();
    assert!(view.categories.iter().all(|g| g.approved == 0));
    reviewed(&db, denied);
    let next = ask(&db, "new-question");
    reviewed(&db, |method, _, bytes| {
        assert_eq!(method, "POST");
        let ops = serde_json::from_slice::<SyncPushRequest>(&bytes)
            .unwrap()
            .ops;
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].pk, next);
        receipt(&bytes)
    });
    db.pause_sync_uploads().unwrap();
    choose_uploads(&db, &[], &[Forum]);
    db.forum_post("p", Some(&thread.id), "", "agent", "another-reply", 3)
        .unwrap();
    reviewed(&db, denied);
    let final_view = choose_uploads(&db, &[Forum], &[]);
    assert_eq!(
        category(&final_view, Forum).approved,
        category(&final_view, Forum).queued
    );
    reviewed(&db, |_, _, bytes| receipt(&bytes));
    let unsent = db.pending_outbox_ops(50).unwrap();
    assert_eq!(unsent.len(), 2);
    assert!(unsent.iter().all(|op| op.namespace == "core"));
}

#[test]
fn destination_and_queue_versions_are_part_of_the_decision() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    ask(&db, "private");
    let unbound = db.sync_upload_preview().unwrap();
    assert!(unbound.account.is_none() && unbound.origin.is_none());
    assert!(
        db.set_sync_uploads(&unbound.revision, &[Forum], &[])
            .is_err()
    );
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    assert!(
        db.set_sync_uploads(&unbound.revision, &[Forum], &[])
            .is_err()
    );
    let before = db.sync_upload_preview().unwrap();
    assert_eq!(before.account.as_deref(), Some("owner"));
    assert_eq!(before.origin.as_deref(), Some("https://relay.invalid"));
    assert_eq!(before.revision.len(), 64);
    assert_eq!(before, db.sync_upload_preview().unwrap());
    assert_eq!(category(&before, Forum).queued, 1);
    assert_eq!(category(&before, Forum).approved, 0);
    assert!(category(&before, Forum).bytes > 7);
    let json = serde_json::to_string(&before).unwrap();
    assert!(!json.contains("private") && !json.contains("demo"));
    assert_eq!(
        serde_json::from_str::<UploadPreview>(&json).unwrap(),
        before
    );
    assert!(!db.has_approved_ops().unwrap());
    reviewed(&db, denied);
    run(&db, false, true, denied);
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch(
            "UPDATE _vapor_outbox SET envelope_json=replace(envelope_json,'private','another')",
        )
        .unwrap();
    assert!(
        db.set_sync_uploads(&before.revision, &[Forum], &[])
            .is_err()
    );
    let grant = choose_uploads(&db, &[Forum], &[]);
    assert_eq!(category(&grant, Forum).approved, 1);
    assert!(db.has_approved_ops().unwrap());
    let pause = choose_uploads(&db, &[], &[]);
    assert_ne!(pause.revision, grant.revision);
    assert!(db.set_sync_uploads(&grant.revision, &[Forum], &[]).is_err());
    reviewed(&db, denied);
    assert_eq!(db.outbox_len().unwrap(), 1);
}

#[test]
fn an_edit_queued_after_the_preview_keeps_the_choice_and_waits_for_its_own_review() {
    let db = linked();
    ask(&db, "counted");
    let seen = db.sync_upload_preview().unwrap();
    let counted = category(&seen, Forum).queued;
    ask(&db, "later");
    db.patch_record_facet("session", "s", "example", &json!({"n":1}), 1)
        .unwrap();
    let total = category(&db.sync_upload_preview().unwrap(), Forum).queued;
    assert!(total > counted);

    let grant = db.set_sync_uploads(&seen.revision, &[Forum], &[]).unwrap();
    assert_eq!(category(&grant, Forum).queued, total);
    assert_eq!(category(&grant, Forum).approved, counted);
    assert_eq!(category(&grant, Sessions).approved, 0);
    let sent = AtomicUsize::new(0);
    let reply = reviewed(&db, |_, _, bytes| {
        let request: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
        sent.fetch_add(request.ops.len(), Ordering::SeqCst);
        receipt(&bytes)
    });
    assert!(reply.write_error.is_none());
    assert_eq!(sent.load(Ordering::SeqCst) as u64, counted);
    assert!(!db.has_approved_ops().unwrap());
    let rest = db.sync_upload_preview().unwrap();
    assert_eq!(category(&rest, Forum).queued, total - counted);
    assert_eq!(category(&rest, Forum).approved, 0);

    // The same choice with the future set covers the edit that arrived late.
    ask(&db, "third");
    let both = db
        .set_sync_uploads(&rest.revision, &[Forum], &[Forum])
        .unwrap();
    assert_eq!(
        category(&both, Forum).approved,
        category(&both, Forum).queued
    );
    assert!(category(&both, Forum).queued > total - counted);
}

#[test]
fn a_preview_id_cannot_claim_edits_it_never_counted() {
    let db = linked();
    ask(&db, "counted");
    let seen = db.sync_upload_preview().unwrap();
    let high = i64::from_str_radix(&seen.revision[..16], 16).unwrap();
    for claim in [high + 1, i64::MAX, 0] {
        let forged = format!("{claim:016x}{}", &seen.revision[16..]);
        assert!(db.set_sync_uploads(&forged, &[Forum], &[]).is_err());
    }
    for bad in ["", "g", &seen.revision[1..], &seen.revision.to_uppercase()] {
        assert!(db.set_sync_uploads(bad, &[Forum], &[]).is_err());
    }
    // A repair below the high-water voids the ID. A newer edit does not.
    ask(&db, "later");
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE _vapor_outbox SET envelope_json=envelope_json WHERE local_seq=?1",
            &[high.into()],
        )
        .unwrap();
    assert!(db.set_sync_uploads(&seen.revision, &[Forum], &[]).is_err());
    assert!(!db.has_approved_ops().unwrap());
}

#[test]
fn a_facet_source_uses_one_key_classification() {
    use vapor_os::rusqlite::StatementStatus;

    let db = linked();
    db.patch_record_facet("account", "a", "sample", &json!({"v": 1}), 10)
        .unwrap();
    let preview = db.sync_upload_preview().unwrap();
    assert_eq!(category(&preview, Plugins).queued, 1);

    // An account facet is its own source. Both lookups check the same key.
    // Compare work in this SQLite build, independent of machine speed.
    let inner = std::sync::Arc::into_inner(db.inner)
        .unwrap()
        .into_inner()
        .unwrap();
    let conn = inner.conn.into_companion_connection();
    let read = |sql| {
        let mut statement = conn.prepare(sql).unwrap();
        let key = statement
            .query_one([], |row| row.get::<_, String>(0))
            .unwrap();
        (key, statement.get_status(StatementStatus::VmStep))
    };
    let (record, once) = read("SELECT record FROM _vapor_upload_sources");
    let (source, steps) = read("SELECT source FROM _vapor_upload_sources");
    assert_eq!(record, source);
    assert!(
        steps < 2 * once,
        "{steps} steps for the source, {once} for the record"
    );
}

#[test]
fn writers_only_compile_upload_rules_when_review_needs_them() {
    let db = linked();
    let triggers = || {
        db.inner.lock().unwrap().conn.query(
        "SELECT name FROM sqlite_schema WHERE type='trigger' AND name LIKE 'trg_upload_%' ORDER BY name",
        &[],
    ).unwrap().iter().map(|r| r.get_string(0)).collect::<Vec<_>>()
    };
    assert!(triggers().is_empty());
    ask(&db, "private");
    let view = db.sync_upload_preview().unwrap();
    assert_eq!(triggers(), ["trg_upload_repair", "trg_upload_reuse"]);
    let approved = db
        .set_sync_uploads(&view.revision, &[Forum], &[Forum])
        .unwrap();
    assert_eq!(triggers().len(), 3);
    db.set_sync_uploads(&approved.revision, &[Forum], &[])
        .unwrap();
    assert_eq!(triggers(), ["trg_upload_repair", "trg_upload_reuse"]);
    choose_uploads(&db, &[Forum], &[Forum]);
    db.pause_sync_uploads().unwrap();
    assert_eq!(triggers(), ["trg_upload_repair", "trg_upload_reuse"]);
}

// A store that ran an earlier build keeps its table and compiled objects.
// Each open must replace the views and triggers, and add the column.
#[test]
fn an_earlier_upload_schema_is_replaced_at_open() {
    let conn = crate::SqliteConn::open_in_memory().unwrap();
    crate::migrate(&conn).unwrap();
    conn.exec_batch(
        "DROP VIEW _vapor_mission_answers; DROP TABLE _vapor_upload_grant;
         DROP VIEW _vapor_resolved_answers; DROP TRIGGER trg_claim_title_base;
         CREATE VIEW _vapor_resolved_answers AS SELECT 1 AS stale;
         CREATE TRIGGER trg_claim_title_base BEFORE UPDATE OF title ON plugin_forum__tasks
         BEGIN SELECT 'stale'; END;
         CREATE TABLE _vapor_upload_grant (
            id INTEGER PRIMARY KEY CHECK(id=1), binding TEXT,
            generation TEXT NOT NULL DEFAULT (hex(randomblob(32))),
            changes INTEGER NOT NULL DEFAULT 0, through INTEGER NOT NULL DEFAULT 0,
            queued INTEGER NOT NULL DEFAULT 0, future INTEGER NOT NULL DEFAULT 0);
         INSERT INTO _vapor_upload_grant(id,future) VALUES(1,2);
         INSERT INTO _vapor_meta VALUES('sync_review_required','1');
         CREATE TRIGGER trg_upload_reuse AFTER INSERT ON _vapor_outbox
         BEGIN UPDATE _vapor_upload_grant SET changes=changes+1; END;
         CREATE TRIGGER trg_upload_ready AFTER INSERT ON _vapor_outbox BEGIN SELECT 1; END;
         CREATE VIEW _vapor_upload_sources AS SELECT 1 AS stale;
         CREATE VIEW _vapor_upload_selection AS SELECT 1 AS stale;
         CREATE VIEW _vapor_mission_answers AS SELECT 1 AS stale;
         DELETE FROM _vapor_meta WHERE key='upload_schema';",
    )
    .unwrap();
    // A database this open creates records the version without the replacement.
    let recorded = |conn: &crate::SqliteConn| {
        conn.query(
            "SELECT value FROM _vapor_meta WHERE key='upload_schema'",
            &[],
        )
        .unwrap()
        .first()
        .map(|row| row.get_string(0))
    };
    let created = crate::SqliteConn::open_in_memory().unwrap();
    crate::migrate(&created).unwrap();
    let current = recorded(&created);
    assert!(current.is_some());
    let db = VaporStore::from_conn(conn, "writer").unwrap();
    assert_eq!(recorded(&db.inner.lock().unwrap().conn), current);
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    ask(&db, "counted");
    let seen = db.sync_upload_preview().unwrap();
    ask(&db, "later");
    db.set_sync_uploads(&seen.revision, &[Forum], &[Forum])
        .unwrap();
    ask(&db, "future");
    let view = db.sync_upload_preview().unwrap();
    assert_eq!(
        category(&view, Forum).approved,
        category(&view, Forum).queued
    );
    let guard = db.inner.lock().unwrap();
    let stale = guard
        .conn
        .query(
            "SELECT count(*) FROM sqlite_schema WHERE name LIKE '%upload%' AND sql LIKE '%stale%'
             OR name IN ('_vapor_mission_answers','_vapor_resolved_answers','trg_claim_title_base')
                AND sql LIKE '%stale%'
             OR name='trg_upload_ready' AND sql NOT LIKE '%_vapor_upload_selection%'",
            &[],
        )
        .unwrap()[0]
        .get_i64(0);
    assert_eq!(stale, 0);
}

// A pin written by the previous release keeps working, whatever its shape.
#[test]
fn a_pin_from_an_earlier_release_binds_again_and_keeps_a_replica_sending() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    let pin = json!(["https://relay.invalid/base", "auth0|abc def"]).to_string();
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute(
            "INSERT INTO _vapor_meta VALUES('sync_account',?1)",
            &[pin.as_str().into()],
        )
        .unwrap();
    db.bind_sync_account("https://relay.invalid/base", "auth0|abc def")
        .unwrap();
    assert_eq!(
        db.bind_sync_account("https://relay.invalid/base", "other")
            .unwrap_err(),
        crate::OTHER_SYNC_ACCOUNT
    );
    // A replica that never adopted review sends as the previous release did.
    ask(&db, "private");
    assert!(db.has_sendable_ops().unwrap());
    // Review cannot name this destination, so it reports that and approves nothing.
    let view = db.sync_upload_preview().unwrap();
    assert!(view.account.is_none());
    assert_eq!(
        db.set_sync_uploads(&view.revision, &[Forum], &[])
            .unwrap_err(),
        crate::replication::UPLOADS_UNLINKED
    );
}

#[test]
fn a_new_pin_accepts_printable_identifiers_and_a_named_loopback() {
    for id in ["auth0|abc", "dGVzdA==/x", "acct_0123"] {
        let db = VaporStore::open_in_memory("writer").unwrap();
        db.bind_sync_account("http://localhost:8787", id).unwrap();
        ask(&db, "private");
        let view = db.sync_upload_preview().unwrap();
        assert_eq!(view.account.as_deref(), Some(id));
        assert_eq!(view.origin.as_deref(), Some("http://localhost:8787"));
    }
    for id in ["", "a b", "a\u{1b}[0m", "caf\u{e9}", &"a".repeat(257)] {
        let db = VaporStore::open_in_memory("writer").unwrap();
        assert!(db.bind_sync_account("https://relay.invalid", id).is_err());
    }
}

// A bound host waits for the relay to accept an answer choice. A held Forum
// upload never reaches the relay, so the wait would never end.
#[test]
fn a_held_answer_choice_counts_as_local_until_forum_uploads_are_approved() {
    let db = linked();
    let id = ask(&db, "Which?");
    db.forum_answer_question(&id, "blue", "Use blue", true, 2)
        .unwrap();
    let other: SyncChange = serde_json::from_value(json!({
        "serverSeq":3,"namespace":"plugin:forum","table":"questions","pk":id,"op":"upsert",
        "hlc":HlcStamp::format(4_000_000_000_000, 0, "0123456789abcdef"),
        "envelope":{"project":"demo","id":id,"audience":"owner","author":"agent",
                    "question":"Which?","answer":"Use green","answered_by":"green",
                    "created_at_secs":1,"updated_at_secs":3}
    }))
    .unwrap();
    db.apply_remote_changes(&[other], 1).unwrap();
    let state = db.forum_answer_state("demo", &id).unwrap();
    let green = state.selected_id.clone().unwrap();
    let blue = state
        .revisions
        .iter()
        .find(|r| r.answered_by == "blue")
        .unwrap()
        .id
        .clone();
    let pick = |from: &str, to: &str, time| {
        let version = db.forum_answer_state("demo", &id).unwrap().version;
        db.forum_select_answer("demo", &id, from, &version, to, time)
    };

    // Held: nothing will arrive, so the choice is local and a Mission can read it.
    db.sync_upload_preview().unwrap();
    pick(&green, &blue, 4).unwrap();
    assert_eq!(
        db.mission_question_answer("demo", &id).unwrap().as_deref(),
        Some("Use blue")
    );

    // Approved for upload: the choice waits for the relay, as before review existed.
    choose_uploads(&db, &[Forum], &[Forum]);
    assert_eq!(db.mission_question_answer("demo", &id).unwrap(), None);
    assert_eq!(
        pick(&blue, &green, 5).unwrap_err(),
        "Sync the pending answer before choosing a revision."
    );
    db.pause_sync_uploads().unwrap();
    pick(&blue, &green, 6).unwrap();
}

// A choice approved for upload keeps its Mission waiting for the relay, also
// while a retry is pending. A choice the review holds is local: the Mission
// reads it and is scheduled when the hold begins.
#[test]
fn a_reviewed_store_blocks_a_mission_on_an_approved_choice_and_wakes_it_when_held() {
    let (db, id, pending) = super::waiting_on_answer_choice(4_000_000_010);
    let answer = || db.mission_question_answer("demo", &id).unwrap();
    choose_uploads(&db, &[Forum], &[Forum]);
    assert_eq!(answer(), None);
    // The relay could not confirm the choice. The retry must keep blocking.
    let page = run(&db, false, true, |_, _, _| {
        Ok(json!({"accepted":1,"serverSeq":2}).to_string().into_bytes())
    });
    assert_eq!(page.write_error, None);
    assert!(pending.local_seq > 0);
    assert_eq!(db.sync_queue_status().unwrap().deferred, 1);
    assert_eq!(answer(), None);
    assert!(super::choose(&db, &id, "Blue", 4_000_000_011).is_err());
    assert!(db.mission_admit("writer", 500).unwrap().is_none());

    db.pause_sync_uploads().unwrap();
    assert!(answer().is_some());
    assert!(db.mission_admit("writer", 500).unwrap().is_some());

    // Each way a waiting choice becomes local schedules its Mission.
    for cause in 0..3 {
        let (db, id, _) = super::waiting_on_answer_choice(4_000_000_010);
        if cause > 0 {
            choose_uploads(&db, &[Forum], &[Forum]);
        }
        assert_eq!(db.mission_question_answer("demo", &id).unwrap(), None);
        assert!(db.mission_admit("writer", 500).unwrap().is_none());
        match cause {
            // The first preview adopts review, which holds the queue.
            0 => db.sync_upload_preview().unwrap(),
            1 => db.pause_sync_uploads().unwrap(),
            _ => choose_uploads(&db, &[Sessions], &[]),
        };
        assert!(
            db.mission_admit("writer", 500).unwrap().is_some(),
            "cause {cause}"
        );
    }
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn a_choice_that_cannot_reach_its_relay_releases_the_mission() {
    for change in [
        "INSERT INTO _vapor_meta VALUES('sync_legacy_off','1')",
        r#"UPDATE _vapor_meta SET value='["https://relay.invalid","other"]' WHERE key='sync_account'"#,
        "DELETE FROM _vapor_meta WHERE key='sync_account'",
    ] {
        let (db, id, _) = super::waiting_on_answer_choice(4_000_000_010);
        let approved = choose_uploads(&db, &[Forum], &[Forum]);
        assert!(db.has_approved_ops().unwrap());
        assert!(db.mission_admit("writer", 500).unwrap().is_none());
        db.inner.lock().unwrap().conn.exec_batch(change).unwrap();
        assert!(!db.has_approved_ops().unwrap());
        assert!(
            db.mission_question_answer("demo", &id).unwrap().is_some(),
            "{change}"
        );
        // Neither another preview nor an upload route runs on this path.
        assert!(
            db.mission_admit("writer", 501).unwrap().is_some(),
            "{change}"
        );
        assert!(db.mission_admit("writer", 502).unwrap().is_none());
        assert!(
            db.set_sync_uploads(&approved.revision, &[Forum], &[])
                .is_err()
        );
        super::choose(&db, &id, "Blue", 4_000_000_011).unwrap();
        reviewed(&db, denied);
    }
}

// spec[verify sync.sealed.companion-cutover]
#[cfg(feature = "sealed-sync")]
#[test]
fn a_signed_cutover_releases_a_waiting_selection_exactly_once() {
    use crate::sealed::{
        Reader, Writer,
        fixture::{clock, pair},
    };
    use vapor_device::ServedAt;

    let (chain, a, b) = pair();
    let first = Writer::new(&chain, &a).unwrap();
    let second = Writer::new(&chain, &b).unwrap();
    let ads = [first.advertise(), second.advertise()];
    let cutoff = first.end_legacy(&ads, clock(3), ServedAt(3)).unwrap();
    let sealed = Reader::new(&cutoff, &a).unwrap();
    let (db, _, _) = super::waiting_on_answer_choice(4_000_000_010);
    db.pin_sealed_head(first.reader(), None).unwrap();
    choose_uploads(&db, &[Forum], &[Forum]);
    assert!(db.pin_sealed_head(&sealed, Some("stale")).is_err());
    assert!(db.mission_admit("writer", 500).unwrap().is_none());
    db.pin_sealed_head(&sealed, Some(&first.head())).unwrap();
    assert!(db.mission_admit("writer", 501).unwrap().is_some());
    assert!(db.mission_admit("writer", 502).unwrap().is_none());
    assert!(!db.has_approved_ops().unwrap());
}

// spec[verify forum.migrate.older-devices]
#[test]
fn replacing_a_held_choice_uses_the_last_relay_answer_as_its_base() {
    let (db, id, original) = super::waiting_on_answer_choice(4_000_000_010);
    db.sync_upload_preview().unwrap();
    for (n, color) in ["Blue", "Green", "Blue"].into_iter().enumerate() {
        super::choose(&db, &id, color, 4_000_000_011 + n as u64).unwrap();
        assert_eq!(
            db.mission_question_answer("demo", &id).unwrap().as_deref(),
            Some(color)
        );
    }
    choose_uploads(&db, &[Forum], &[]);
    assert!(db.mission_admit("writer", 500).unwrap().is_none());
    let page = reviewed(&db, |_, _, bytes| {
        let req: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(req.ops.len(), 1);
        let op = &req.ops[0];
        let base = &op.envelope["answer_selection"];
        let original_base = &original.envelope["answer_selection"];
        assert_eq!(base["from_hlc"], original_base["from_hlc"]);
        assert_eq!(base["from"], original_base["from"]);
        assert_eq!(op.envelope["answer"], "Blue");
        Ok(
            json!({"accepted":1,"serverSeq":2,"outcomes":[{"status":"applied",
            "localSeq":op.local_seq,"serverSeq":2,"fence":0}]})
            .to_string()
            .into_bytes(),
        )
    });
    assert_eq!(page.write_error, None);
    assert_eq!(db.sync_queue_status().unwrap().conflicts, 0);
    assert!(db.mission_admit("writer", 501).unwrap().is_some());
    assert!(db.mission_admit("writer", 502).unwrap().is_none());
}

#[test]
fn choosing_after_a_lost_receipt_uses_the_pulled_echo_even_while_held() {
    let (db, id, pending) = super::waiting_on_answer_choice(4_000_000_010);
    choose_uploads(&db, &[Forum], &[Forum]);
    let page = reviewed(&db, |_, _, bytes| {
        let request: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(request.ops, std::slice::from_ref(&pending));
        Err("lost receipt".into())
    });
    assert!(page.write_error.is_some());
    db.pause_sync_uploads().unwrap();
    let before = db.forum_answer_state("demo", &id).unwrap();
    db.apply_remote_changes(&[change(&pending, 2)], 1).unwrap();
    let after = db.forum_answer_state("demo", &id).unwrap();
    assert_eq!(before.selected_id, after.selected_id);
    assert_eq!(before.revisions, after.revisions);
    assert_ne!(before.version, after.version);
    assert_eq!(db.pending_outbox_ops(10).unwrap().len(), 1);
    super::choose(&db, &id, "Blue", 4_000_000_011).unwrap();
    choose_uploads(&db, &[Forum], &[Forum]);
    assert!(db.mission_admit("writer", 501).unwrap().is_none());
    let page = reviewed(&db, |_, _, bytes| {
        let request: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(request.watermark_seq, 2);
        let op = &request.ops[0];
        let base = &op.envelope["answer_selection"];
        assert_eq!(base["from_hlc"], pending.hlc.as_str());
        assert_eq!(base["from"], pending.envelope["answer_revision_id"]);
        Ok(
            json!({"accepted":1,"serverSeq":3,"outcomes":[{"status":"applied",
            "localSeq":op.local_seq,"serverSeq":3,"fence":0}]})
            .to_string()
            .into_bytes(),
        )
    });
    assert_eq!(page.write_error, None);
    assert!(db.mission_admit("writer", 502).unwrap().is_some());
    assert!(db.mission_admit("writer", 503).unwrap().is_none());
}

fn earlier_competing_answer(db: &VaporStore) -> (String, SyncOp) {
    let peer = VaporStore::open_in_memory("peer").unwrap();
    let id = ask(db, "Which?");
    let question = change(&db.pending_outbox_ops(1).unwrap()[0], 1);
    peer.apply_remote_changes(std::slice::from_ref(&question), 1)
        .unwrap();
    db.ack_pushed_ops(i64::MAX).unwrap();
    db.apply_remote_changes(&[question], 1).unwrap();
    db.forum_answer_question(&id, "owner", "Blue", false, 4_000_000_010)
        .unwrap();
    peer.forum_answer_question(&id, "other", "Green", false, 4_000_000_005)
        .unwrap();
    let remote = peer.pending_outbox_ops(10).unwrap();
    let winner = remote.iter().find(|op| op.table == "questions").unwrap();
    let changes = remote
        .iter()
        .enumerate()
        .map(|(i, op)| change(op, i as i64 + 2))
        .collect::<Vec<_>>();
    db.apply_remote_changes(&changes, 1).unwrap();
    assert!(db.forum_answer_state("demo", &id).unwrap().unresolved);
    (id, winner.clone())
}

#[test]
fn an_upgrade_preserves_a_pending_answer_until_the_relay_confirms_its_clock() {
    let dir = crate::TestDir::new("vapor-upgrade-choice");
    let path = dir.join("writer.db");
    let db = VaporStore::open(&path, "writer").unwrap();
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    let (id, _) = earlier_competing_answer(&db);
    // The prior schema persisted both revisions and the pull cursor, but
    // had no separate record of the answer that the relay had accepted.
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch(
            "DROP TABLE _vapor_forum_answer_base;
         DELETE FROM _vapor_meta WHERE key='upload_schema';",
        )
        .unwrap();
    drop(db);

    let db = VaporStore::open(&path, "writer").unwrap();
    let before = db.pending_outbox_ops(10).unwrap();
    assert_eq!(db.sync_watermark_seq().unwrap(), 3);
    db.sync_upload_preview().unwrap();
    assert!(super::choose(&db, &id, "Blue", 4_000_000_011).is_err());
    assert_eq!(db.pending_outbox_ops(10).unwrap(), before);
    reviewed(&db, denied);
    choose_uploads(&db, &[Forum], &[]);
    let page = reviewed(&db, |_, _, bytes| {
        let req: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(req.ops, before);
        assert_eq!(req.ops.len(), 2);
        Ok(json!({"accepted":2,"serverSeq":5,"outcomes":[
            {"status":"applied","localSeq":req.ops[0].local_seq,"serverSeq":4,"fence":0},
            {"status":"applied","localSeq":req.ops[1].local_seq,"serverSeq":5,"fence":0}
        ]})
        .to_string()
        .into_bytes())
    });
    assert_eq!(page.write_error, None);
    super::choose(&db, &id, "Blue", 4_000_000_012).unwrap();
    let choice = db.pending_outbox_ops(1).unwrap().remove(0);
    let base = &choice.envelope["answer_selection"];
    let confirmed = before.iter().find(|op| op.table == "questions").unwrap();
    assert_eq!(base["from_hlc"], confirmed.hlc.as_str());
    assert_eq!(base["from"], confirmed.envelope["answer_revision_id"]);
    reviewed(&db, denied);
}

#[test]
fn choosing_a_held_first_answer_uses_the_pulled_answer_despite_its_earlier_clock() {
    let db = linked();
    db.sync_upload_preview().unwrap();
    let (id, winner) = earlier_competing_answer(&db);
    super::choose(&db, &id, "Blue", 4_000_000_011).unwrap();
    choose_uploads(&db, &[Forum], &[Forum]);
    for attempt in 0..2 {
        let page = reviewed(&db, |_, _, bytes| {
            let req: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
            let mut seq = 3 + attempt;
            let mut accepted = 0;
            let mut outcomes = Vec::new();
            for op in &req.ops {
                if op.table == "questions" {
                    let base = &op.envelope["answer_selection"];
                    assert_eq!(base["from_hlc"], winner.hlc.as_str());
                    assert_eq!(base["from"], winner.envelope["answer_revision_id"]);
                    if attempt == 0 {
                        outcomes.push(json!({"status":"superseded","localSeq":op.local_seq,
                                "serverSeq":3,"fence":0}));
                        continue;
                    }
                }
                seq += 1;
                accepted += 1;
                outcomes.push(json!({"status":"applied","localSeq":op.local_seq,
                        "serverSeq":seq,"fence":0}));
            }
            Ok(
                json!({"accepted":accepted,"serverSeq":seq,"outcomes":outcomes})
                    .to_string()
                    .into_bytes(),
            )
        });
        assert_eq!(page.write_error, None);
        if attempt == 0 {
            assert!(db.forum_answer_state("demo", &id).unwrap().unresolved);
            super::choose(&db, &id, "Blue", 4_000_000_012).unwrap();
        }
    }
    assert_eq!(
        db.mission_question_answer("demo", &id).unwrap().as_deref(),
        Some("Blue")
    );
}

#[test]
fn a_rejected_selection_needs_review_even_when_the_cursor_already_passed_it() {
    let (db, id, pending) = super::waiting_on_answer_choice(4_000_000_010);
    choose_uploads(&db, &[Forum], &[]);
    let page = reviewed(&db, |_, _, _| {
        Ok(
            json!({"accepted":0,"serverSeq":1,"outcomes":[{"status":"superseded",
            "localSeq":pending.local_seq,"serverSeq":1,"fence":0}]})
            .to_string()
            .into_bytes(),
        )
    });
    assert_eq!(page.write_error, None);
    assert!(db.mission_admit("writer", 500).unwrap().is_none());
    assert_eq!(db.unresolved_answers(None, 1).unwrap()[0].question_id, id);
    assert!(db.forum_answer_state("demo", &id).unwrap().unresolved);
    // An explicit local decision remains possible when there is no new
    // page to pull. A pause alone cannot select a winner.
    db.pause_sync_uploads().unwrap();
    assert!(db.mission_admit("writer", 501).unwrap().is_none());
    super::choose(&db, &id, "Green", 4_000_000_012).unwrap();
    assert_eq!(
        db.mission_question_answer("demo", &id).unwrap().as_deref(),
        Some("Green")
    );
    assert!(db.mission_admit("writer", 502).unwrap().is_some());
    assert!(db.mission_admit("writer", 503).unwrap().is_none());
}

#[test]
fn a_new_selection_after_a_winning_pull_does_not_reuse_the_old_base() {
    let (db, id, _, peer) = super::competing_choices(4_000_000_010);
    db.sync_upload_preview().unwrap();
    super::choose(&peer, &id, "Blue", 4_000_000_006).unwrap();
    let winner = peer.pending_outbox_ops(1).unwrap().remove(0);
    db.apply_remote_changes(&[change(&winner, 2)], 1).unwrap();
    assert_eq!(
        db.mission_question_answer("demo", &id).unwrap().as_deref(),
        Some("Blue")
    );
    super::choose(&db, &id, "Green", 4_000_000_011).unwrap();
    let next = db.pending_outbox_ops(1).unwrap().remove(0);
    let base = &next.envelope["answer_selection"];
    assert_eq!(base["from_hlc"], winner.hlc.as_str());
    assert_eq!(base["from"], winner.envelope["answer_revision_id"]);
}

#[test]
fn an_interrupted_wake_recovers_without_another_preview() {
    let (db, _, _) = super::waiting_on_answer_choice(4_000_000_010);
    choose_uploads(&db, &[Forum], &[Forum]);
    assert!(db.mission_admit("writer", 500).unwrap().is_none());
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch(
            "CREATE TEMP TRIGGER damage BEFORE UPDATE OF due ON mission_records
         WHEN NEW.due IS NOT OLD.due AND NEW.waiting_question IS NOT NULL
         BEGIN SELECT raise(ABORT,'damaged'); END;",
        )
        .unwrap();
    db.pause_sync_uploads().unwrap();
    assert!(!db.has_approved_ops().unwrap());
    assert!(db.mission_admit("writer", 500).unwrap().is_none());
    assert!(db.mission_waiting_for_answer("writer").unwrap());
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch("DROP TRIGGER damage")
        .unwrap();
    assert!(db.mission_admit("writer", 501).unwrap().is_some());
    assert!(db.mission_admit("writer", 502).unwrap().is_none());
}

// A pause retires every preview ID, also on a store with no account.
#[test]
fn a_pause_without_an_account_retires_the_preview_id() {
    let db = VaporStore::open_in_memory("writer").unwrap();
    ask(&db, "held");
    let before = db.sync_upload_preview().unwrap().revision;
    assert_ne!(db.pause_sync_uploads().unwrap().revision, before);
    assert!(db.set_sync_uploads(&before, &[], &[]).is_err());
}

// spec[verify forum.compat.v1-routes]
fn late_post() -> (VaporStore, Vec<SyncChange>) {
    let source = VaporStore::open_in_memory("source").unwrap();
    let (_, post) = source
        .forum_post("p", None, "Title", "agent", "first", 1)
        .unwrap();
    let changes = source
        .pending_outbox_ops(10)
        .unwrap()
        .iter()
        .enumerate()
        .map(|(n, op)| change(op, 1 + n as i64))
        .collect();
    let db = linked();
    db.patch_record_facet("forum_post", &post.id, "flag", &json!({"v":1}), 1)
        .unwrap();
    (db, changes)
}

#[test]
fn an_unrecognized_facet_cannot_join_a_preview_when_the_post_arrives() {
    let (db, changes) = late_post();
    let preview = db.sync_upload_preview().unwrap();
    assert_eq!(preview.unclassified, 1);
    assert_eq!(category(&preview, Forum).queued, 0);
    db.apply_remote_changes(&changes, 2).unwrap();
    assert_eq!(
        db.set_sync_uploads(&preview.revision, &[Forum], &[]),
        Err(UPLOADS_CHANGED.into())
    );
    reviewed(&db, denied);
    let next = choose_uploads(&db, &[Forum], &[]);
    assert_eq!(category(&next, Forum).approved, 1);
    assert!(db.has_approved_ops().unwrap());
}

#[test]
fn an_unrecognized_facet_needs_a_fresh_choice_after_the_post_arrives() {
    let (db, changes) = late_post();
    let prior = choose_uploads(&db, &[Forum], &[Forum]);
    assert_eq!(prior.unclassified, 1);
    db.apply_remote_changes(&changes, 2).unwrap();
    let current = db.sync_upload_preview().unwrap();
    assert_eq!(current.unclassified, 0);
    assert_eq!(category(&current, Forum).queued, 1);
    assert_eq!(category(&current, Forum).approved, 0);
    reviewed(&db, denied);
    choose_uploads(&db, &[Forum], &[]);
    assert!(db.has_approved_ops().unwrap());
}

// A reply updates the parent timestamp. Before the first preview that can
// move the thread behind a full page of its own posts in the outbox.
#[test]
fn an_interrupted_or_refused_page_never_sends_a_post_ahead_of_its_thread() {
    for refused in [false, true] {
        let db = linked();
        let (thread, _) = db
            .forum_post("p", None, "Title", "agent", "first", 1)
            .unwrap();
        let total = if refused { 2 } else { 42 };
        for n in 2..=total {
            db.forum_post("p", Some(&thread.id), "", "agent", "later", n)
                .unwrap();
        }
        choose_uploads(&db, &[Forum], &[]);
        let seq = db
            .pending_outbox_ops(100)
            .unwrap()
            .into_iter()
            .find(|op| op.table == "threads")
            .unwrap()
            .local_seq;
        let peer = VaporStore::open_in_memory("peer").unwrap();
        let rejected = AtomicUsize::new(0);
        let send = |start: i64| {
            reviewed(&db, |_, _, bytes| {
                let request: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
                if refused && request.ops.iter().any(|op| op.local_seq == seq) {
                    rejected.fetch_add(1, Ordering::SeqCst);
                    return Err(format!("relay returned HTTP 422 localSeq={seq}"));
                }
                let changes = request
                    .ops
                    .iter()
                    .enumerate()
                    .map(|(n, op)| change(op, start + n as i64))
                    .collect::<Vec<_>>();
                peer.apply_remote_changes(&changes, 1000).unwrap();
                receipt(&bytes)
            });
            let page = peer.forum_snapshot("p").unwrap();
            assert!(
                page.posts.is_empty() || page.threads.len() == 1,
                "received {} posts without a thread",
                page.posts.len()
            );
        };
        send(1);
        if refused {
            assert!(rejected.load(Ordering::SeqCst) > 0);
            assert!(peer.forum_snapshot("p").unwrap().posts.is_empty());
            assert!(!db.has_approved_ops().unwrap());
        } else {
            assert_eq!(peer.forum_snapshot("p").unwrap().threads.len(), 1);
            db.pause_sync_uploads().unwrap();
            reviewed(&db, denied);
            choose_uploads(&db, &[Forum], &[]);
            for next in [101, 201] {
                if db.has_approved_ops().unwrap() {
                    send(next);
                }
            }
            assert_eq!(
                peer.forum_snapshot("p").unwrap().posts.len(),
                total as usize
            );
        }
    }
}

#[test]
fn a_facet_waits_for_a_post_ordered_before_its_thread() {
    let db = linked();
    let (thread, first) = db
        .forum_post("p", None, "Title", "agent", "first", 1)
        .unwrap();
    db.forum_post("p", Some(&thread.id), "", "agent", "second", 2)
        .unwrap();
    db.patch_record_facet("forum_post", &first.id, "example", &json!({"v":1}), 3)
        .unwrap();
    choose_uploads(&db, &[Forum], &[]);
    let sent = std::sync::Mutex::new(Vec::new());
    for _ in 0..2 {
        reviewed(&db, |_, _, bytes| {
            let mut sent = sent.lock().unwrap();
            let request: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
            for op in request.ops {
                if op.table == "core_record_facets" {
                    assert!(
                        sent.contains(&first.id),
                        "post still waiting for its thread"
                    );
                }
                sent.push(op.pk);
            }
            receipt(&bytes)
        });
    }
    assert_eq!(sent.into_inner().unwrap().len(), 4);
}

// The relay refused a source, the packer took it out, and someone
// retried it before the remaining request left the host.
#[test]
fn a_retry_cannot_restore_a_missing_parent_to_an_already_split_page() {
    let db = linked();
    let (_, post) = db
        .forum_post("p", None, "Title", "agent", "first", 1)
        .unwrap();
    db.patch_record_facet("forum_post", &post.id, "example", &json!({"v":1}), 3)
        .unwrap();
    choose_uploads(&db, &[Forum], &[]);
    let permit = crate::replication::uploads::Permit::begin(&db)
        .unwrap()
        .unwrap();
    let page = db.pending_ops(10, true).unwrap();
    assert_eq!(page.len(), 3);
    for index in 0..2 {
        let mut split = page.clone();
        let parent = split.remove(index);
        db.defer_oversize_op(parent.local_seq).unwrap();
        assert!(permit.check(&db, &split).is_err());
        assert!(db.retry_sync_issue(parent.local_seq).unwrap());
        assert!(permit.check(&db, &split).is_err());
        assert!(permit.check_blob(&db, &split[..1], &split[1]).is_err());
        permit.check(&db, &page).unwrap();
        permit.check_blob(&db, &page[..2], &page[2]).unwrap();
    }
}

#[test]
fn a_deferred_thread_holds_its_replies_until_retry() {
    let db = linked();
    let (thread, _) = db
        .forum_post("p", None, "Title", "agent", "first", 1)
        .unwrap();
    choose_uploads(&db, &[Forum], &[Forum]);
    let parent = db
        .pending_outbox_ops(8)
        .unwrap()
        .into_iter()
        .find(|op| op.table == "threads")
        .unwrap()
        .local_seq;
    db.defer_oversize_op(parent).unwrap();
    db.forum_post("p", Some(&thread.id), "", "agent", "second", 2)
        .unwrap();
    assert!(!db.has_approved_ops().unwrap());
    reviewed(&db, denied);
    assert!(db.retry_sync_issue(parent).unwrap());
    let peer = VaporStore::open_in_memory("peer").unwrap();
    reviewed(&db, |_, _, bytes| {
        let request: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
        let changes = request
            .ops
            .iter()
            .enumerate()
            .map(|(n, op)| change(op, 1 + n as i64))
            .collect::<Vec<_>>();
        peer.apply_remote_changes(&changes, 3).unwrap();
        receipt(&bytes)
    });
    assert_eq!(peer.forum_snapshot("p").unwrap().posts.len(), 2);
}

#[test]
fn a_later_reply_keeps_the_reviewed_thread_and_posts_sendable() {
    for late_before_choice in [false, true] {
        let db = linked();
        let peer = VaporStore::open_in_memory("reader").unwrap();
        let (thread, _) = db
            .forum_post("p", None, "Title", "agent", "first", 1)
            .unwrap();
        db.forum_post("p", Some(&thread.id), "", "agent", "reviewed", 2)
            .unwrap();
        let view = db.sync_upload_preview().unwrap();
        let grant = || db.set_sync_uploads(&view.revision, &[Forum], &[]).unwrap();
        if !late_before_choice {
            grant();
        }
        let late = |text, when| {
            db.forum_post("p", Some(&thread.id), "", "agent", text, when)
                .unwrap()
        };
        late("private", 3);
        if late_before_choice {
            grant();
        }
        late("private again", 4);
        assert_eq!(
            db.forum_snapshot("p").unwrap().threads[0].updated_at_secs,
            4
        );
        let send = |seq: i64| {
            let page = reviewed(&db, |_, _, bytes| {
                let request: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
                let changes = request
                    .ops
                    .iter()
                    .enumerate()
                    .map(|(n, op)| change(op, seq + n as i64))
                    .collect::<Vec<_>>();
                peer.apply_remote_changes(&changes, 1000).unwrap();
                receipt(&bytes)
            });
            assert_eq!(page.write_error, None);
        };
        send(1);
        // The second pre-review reply put the thread after its first post.
        // Once the thread is acknowledged that earlier post can follow.
        assert_eq!(peer.forum_snapshot("p").unwrap().threads.len(), 1);
        assert!(db.has_approved_ops().unwrap());
        send(4);
        let delivered = peer.forum_snapshot("p").unwrap();
        assert_eq!(delivered.posts.len(), 2);
        assert_eq!(delivered.threads[0].updated_at_secs, 2);
        assert_eq!(delivered.posts[1].body, "reviewed");
        assert!(!db.has_approved_ops().unwrap());
        reviewed(&db, denied);
        choose_uploads(&db, &[Forum], &[]);
        send(10);
        let delivered = peer.forum_snapshot("p").unwrap();
        assert_eq!(delivered.posts.len(), 4);
        assert_eq!(delivered.threads[0].updated_at_secs, 4);
        assert_eq!(db.outbox_len().unwrap(), 0);
    }
}

// A thread replaced after the choice waits with the future set. Its queued
// post must wait with it, never arrive at the relay without a thread.
#[test]
fn a_queued_reply_waits_for_a_parent_that_left_the_approved_set() {
    let db = linked();
    let (thread, _) = db
        .forum_post("p", None, "Title", "agent", "first", 1)
        .unwrap();
    choose_uploads(&db, &[Forum], &[]);
    assert!(db.has_approved_ops().unwrap());
    db.inner
        .lock()
        .unwrap()
        .conn
        .execute(
            "UPDATE plugin_forum__threads SET title='Renamed' WHERE id=?1",
            &[thread.id.as_str().into()],
        )
        .unwrap();
    let pending = db
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            "SELECT table_name FROM _vapor_upload_dispatch JOIN _vapor_outbox USING(local_seq)",
            &[],
        )
        .unwrap();
    assert!(
        pending.is_empty(),
        "a reply would upload without its thread"
    );
    reviewed(&db, denied);
    choose_uploads(&db, &[Forum], &[]);
    assert!(db.has_approved_ops().unwrap());
}

// spec[verify sync.never.prompt]
// spec[verify sync.facets.readable-blank]
#[test]
fn unselected_categories_cannot_publish_objects_or_starve_approved_rows() {
    let db = linked();
    let (_, post) = db
        .forum_post(
            "private-project",
            None,
            "title",
            "agent",
            &"private".repeat(2000),
            1,
        )
        .unwrap();
    for i in 0..47 {
        ask(&db, &format!("private-{i}"));
    }
    for (kind, id) in [
        ("account", "a"),
        ("forum_post", post.id.as_str()),
        ("session", "s"),
    ] {
        db.patch_record_facet(kind, id, "example", &json!({"notes":"private"}), 100)
            .unwrap();
    }
    let mut task = crate::tests::sample_task("test", "private-title", 1);
    task.prompt = "private-prompt".into();
    db.upsert_task(&task).unwrap();
    let preview = choose_uploads(&db, &[Sessions], &[]);
    assert_eq!(category(&preview, Sessions).approved, 2);
    assert_eq!(category(&preview, Forum).queued, 50);
    assert_eq!(category(&preview, Plugins).queued, 1);
    let prior = db.outbox_len().unwrap();
    reviewed(&db, |method, _, bytes| {
        assert_eq!(method, "POST");
        let request: SyncPushRequest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(request.ops.len(), 2);
        assert!(!String::from_utf8_lossy(&bytes).contains("private"));
        receipt(&bytes)
    });
    assert_eq!(db.outbox_len().unwrap(), prior - 2);
    assert!(!db.has_approved_ops().unwrap());
    reviewed(&db, denied);
}

#[test]
fn a_copy_needs_its_own_review_even_with_the_original_witness() {
    let dir = crate::TestDir::new("vapor-upload-copy");
    let original = dir.join("writer.db");
    let db = VaporStore::open(&original, "writer").unwrap();
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    ask(&db, "private");
    let prior = choose_uploads(&db, &[Forum], &[Forum]);
    assert!(db.has_approved_ops().unwrap());
    drop(db);
    for copied in [false, true] {
        let name = if copied { "both" } else { "only" };
        let path = dir.join(name);
        std::fs::copy(&original, &path).unwrap();
        if copied {
            std::fs::copy(
                dir.join("writer.db.session-views"),
                dir.join(format!("{name}.session-views")),
            )
            .unwrap();
        }
        let db = VaporStore::open(&path, "writer").unwrap();
        assert!(!db.has_sendable_ops().unwrap(), "{name}");
        let view = db.sync_upload_preview().unwrap();
        assert_eq!(category(&view, Forum).approved, 0);
        assert!(!category(&view, Forum).future);
        assert!(
            db.set_sync_uploads(&prior.revision, &[Forum], &[Forum])
                .is_err()
        );
        ask(&db, "after copying");
        reviewed(&db, denied);
        let fresh = choose_uploads(&db, &[Forum], &[]);
        assert_eq!(category(&fresh, Forum).approved, 2);
        assert!(db.has_sendable_ops().unwrap());
    }
    let db = VaporStore::open(&original, "writer").unwrap();
    assert!(db.has_sendable_ops().unwrap());
    assert_eq!(db.sync_upload_preview().unwrap().revision, prior.revision);
}

#[test]
fn a_backup_from_before_review_cannot_resume_automatic_uploads() {
    let dir = crate::TestDir::new("vapor-review-rollback");
    let path = dir.join("writer.db");
    let db = VaporStore::open(&path, "writer").unwrap();
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    ask(&db, "before review");
    assert!(db.has_sendable_ops().unwrap());
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, "writer").unwrap();
    db.pause_sync_uploads().unwrap();
    drop(db);
    std::fs::write(&path, before).unwrap();
    let db = VaporStore::open(&path, "writer").unwrap();
    assert!(!db.has_sendable_ops().unwrap());
    assert_eq!(
        category(&choose_uploads(&db, &[Forum], &[]), Forum).approved,
        1
    );
}

// spec[verify sync.sealed.companion-cutover]
#[cfg(feature = "sealed-sync")]
#[test]
fn restoring_a_pre_cutover_primary_does_not_restore_live_or_durable_writes() {
    use crate::sealed::{
        Reader, Writer,
        fixture::{clock, pair},
    };
    use vapor_device::ServedAt;
    let (chain, a, b) = pair();
    let first = Writer::new(&chain, &a).unwrap();
    let second = Writer::new(&chain, &b).unwrap();
    let ads = [first.advertise(), second.advertise()];
    let cutoff = first.end_legacy(&ads, clock(3), ServedAt(3)).unwrap();
    let sealed = Reader::new(&cutoff, &a).unwrap();
    let dir = crate::TestDir::new("vapor-cutover-rollback");
    let path = dir.join("writer.db");
    let db = VaporStore::open(&path, "writer").unwrap();
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    db.pin_sealed_head(first.reader(), None).unwrap();
    ask(&db, "private");
    choose_uploads(&db, &[Forum], &[Forum]);
    assert!(db.has_approved_ops().unwrap() && db.legacy_content_allowed().unwrap());
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, "writer").unwrap();
    db.pin_sealed_head(&sealed, Some(&first.head())).unwrap();
    drop(db);
    std::fs::write(&path, before).unwrap();
    let db = VaporStore::open(&path, "writer").unwrap();
    assert!(!db.legacy_content_allowed().unwrap());
    assert!(!db.has_sendable_ops().unwrap());
    assert!(db.sync_upload_preview().unwrap().legacy_off);
    reviewed(&db, denied);
    db.pin_sealed_head(&sealed, Some(&first.head())).unwrap();
    assert!(!db.legacy_content_allowed().unwrap());
}

#[test]
fn moving_the_witness_blocks_both_senders_and_new_grants() {
    let dir = crate::TestDir::new("vapor-upload-witness");
    let path = dir.join("writer.db");
    let db = VaporStore::open(&path, "writer").unwrap();
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    ask(&db, "private");
    let prior = choose_uploads(&db, &[Forum], &[Forum]);
    assert!(db.has_approved_ops().unwrap() && db.legacy_content_allowed().unwrap());
    if let Err(e) = std::fs::rename(dir.join("writer.db.session-views"), dir.join("moved")) {
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        return;
    }
    assert!(!db.legacy_content_allowed().unwrap_or(false));
    assert!(!db.has_approved_ops().unwrap_or(false));
    assert!(
        db.set_sync_uploads(&prior.revision, &[Forum], &[Forum])
            .is_err()
    );
}

#[test]
fn restoring_the_primary_in_place_cannot_undo_a_pause() {
    let dir = crate::TestDir::new("vapor-upload-restore");
    let path = dir.join("writer.db");
    let db = VaporStore::open(&path, "writer").unwrap();
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    ask(&db, "private");
    let prior = choose_uploads(&db, &[Forum], &[Forum]);
    drop(db);
    let before = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, "writer").unwrap();
    db.pause_sync_uploads().unwrap();
    drop(db);
    std::fs::write(&path, before).unwrap();
    let db = VaporStore::open(&path, "writer").unwrap();
    assert!(!db.has_approved_ops().unwrap());
    assert!(
        db.set_sync_uploads(&prior.revision, &[Forum], &[Forum])
            .is_err()
    );
    ask(&db, "after restoring");
    reviewed(&db, denied);
    assert_eq!(
        category(&choose_uploads(&db, &[Forum], &[]), Forum).approved,
        2
    );
}

#[test]
fn a_skipped_key_stays_local_across_retry_replacement_and_reopen() {
    let dir = crate::TestDir::new("vapor-uploads");
    let path = dir.join("writer.db");
    let db = VaporStore::open(&path, "writer").unwrap();
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    ask(&db, "private");
    let first = db.pending_outbox_ops(1).unwrap().remove(0);
    db.defer_oversize_op(first.local_seq).unwrap();
    db.patch_record_facet("account", "hidden", "example", &json!({"v":1}), 10)
        .unwrap();
    let decision = choose_uploads(&db, &[], &[Forum, Plugins]);
    assert_eq!(category(&decision, Forum).deferred, 1);
    assert!(category(&decision, Forum).future);
    assert!(db.retry_sync_issue(first.local_seq).unwrap());
    db.patch_record_facet("account", "hidden", "example", &json!({"v":2}), 20)
        .unwrap();
    drop(db);
    let db = VaporStore::open(&path, "writer").unwrap();
    assert!(!db.has_approved_ops().unwrap());
    ask(&db, "approved");
    assert!(db.has_approved_ops().unwrap());
    run(&db, false, true, |_, _, body| {
        let req: SyncPushRequest = serde_json::from_slice(&body).unwrap();
        assert_eq!(req.ops.len(), 1);
        assert_eq!(req.ops[0].envelope["question"], "approved");
        receipt(&body)
    });
    assert!(!db.has_approved_ops().unwrap());
    assert_eq!(db.outbox_len().unwrap(), 2);
    assert_eq!(db.ack_pushed_ops(i64::MAX).unwrap(), 0);
    assert_eq!(db.outbox_len().unwrap(), 2);
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn moving_an_open_database_withdraws_its_legacy_permissions() {
    let dir = crate::TestDir::new("vapor-upload-move");
    let path = dir.join("writer.db");
    let db = VaporStore::open(&path, "writer").unwrap();
    db.bind_sync_account("https://relay.invalid", "owner")
        .unwrap();
    ask(&db, &"approved".repeat(2000));
    choose_uploads(&db, &[Forum], &[]);
    assert!(db.has_approved_ops().unwrap());
    assert!(db.legacy_content_allowed().unwrap());
    let moved = dir.join("detached.db");
    let calls = AtomicUsize::new(0);
    let reply = reviewed(&db, |method, _, _| {
        assert_eq!(method, "PUT");
        assert_eq!(calls.fetch_add(1, Ordering::SeqCst), 0);
        if let Err(e) = std::fs::rename(&path, &moved) {
            // Windows SQLite excludes delete-sharing while open.
            assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
            return Err("cannot move open database".into());
        }
        Ok(vec![])
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(reply.write_error.is_some());
    if moved.exists() {
        assert!(!db.legacy_content_allowed().unwrap_or(false));
        assert!(!db.has_approved_ops().unwrap_or(false));
        assert!(!db.has_sendable_ops().unwrap_or(false));
    }
}

// spec[verify sync.sealed.companion-cutover]
#[test]
fn another_handle_can_pause_or_end_legacy_between_object_and_row() {
    for cutoff in [false, true] {
        let dir = crate::TestDir::new("vapor-upload-pause");
        let path = dir.join("writer.db");
        let db = VaporStore::open(&path, "writer").unwrap();
        db.bind_sync_account("https://relay.invalid", "owner")
            .unwrap();
        let other = VaporStore::open(&path, "writer").unwrap();
        ask(&db, &"approved".repeat(2000));
        choose_uploads(&db, &[Forum], &[Forum]);
        let calls = AtomicUsize::new(0);
        let reply = reviewed(&db, |method, _, _| {
            assert_eq!(method, "PUT");
            assert_eq!(calls.fetch_add(1, Ordering::SeqCst), 0);
            if cutoff {
                other
                    .inner
                    .lock()
                    .unwrap()
                    .conn
                    .exec_batch("INSERT INTO _vapor_meta(key,value) VALUES('sync_legacy_off','1')")
                    .unwrap();
            } else {
                choose_uploads(&other, &[], &[]);
            }
            Ok(vec![])
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(reply.write_error.is_some());
        assert_eq!(db.outbox_len().unwrap(), 1);
        assert!(!db.has_approved_ops().unwrap());
        let preview = db.sync_upload_preview().unwrap();
        assert_eq!(preview.legacy_off, cutoff);
        if cutoff {
            assert!(
                db.set_sync_uploads(&preview.revision, &[Forum], &[])
                    .is_err()
            );
            choose_uploads(&db, &[], &[]);
        }
        run(&db, false, true, denied);
        reviewed(&db, denied);
    }
}
