// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Session facets leave a device blank, by an allow-list, in a session record's bag and in
//! each session facet row; the origin keeps its own values.
use super::*;
use crate::sent_text_tests::{Capture, push_all};
use crate::session_facet_tests::{drain, dump, task};
use serde_json::json;

const MARK: &str = "CANARY-7f3e";
const NOW: u64 = 1_765_000_000_000;

/// The sent form, shared with the relay.
fn fixture() -> Value {
    serde_json::from_str(include_str!("session_facet_blanking.json")).unwrap()
}

fn allowed() -> Value {
    json!({
        "vapor.native_session": {"id": "0f8fad5b-d9cb-469f-a165-70867728950e", "account_id": "work"},
        "vapor.resume": {"id": "r-1", "attempts": 2},
        "vapor.lost": {"at": 1_765_000_000},
        "vapor.trigger": {"id": "tr-1", "fired": 3},
        "vapor.mission": {"id": "m-1", "run": 7},
        "vapor.routing": {"work_class": "code"},
        "vapor.settings": {"config": {"global": 4}, "set_by": "person"},
        // Without a digest: the push would upload its image.
        "session-art": {"fallback_glyph": "\u{f06a9}", "accent_hex": "#3a7bd5"},
    })
}

/// A bag with the mark in every readable place, and every allow-listed namespace.
fn marked_bag() -> Value {
    let mut bag = allowed();
    let more = json!({
        "vapor.landing": {
            "repo": format!("acme/{MARK}"), "pr": 42, "url": format!("https://example.test/{MARK}/pull/42"),
            "phase": "checking", "checks_passed": 3, "checks_total": 5, "detail": format!("draft {MARK}"),
            "merge": true,
        },
        "example/notes": {"text": MARK, "nested": {"deeper": [MARK, 1]}},
    });
    bag.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    bag
}

// spec[verify sync.facets.relay-same]
// spec[verify sync.facets.typed-fields]
#[test]
fn sent_form_matches_the_shared_fixture() {
    let fixture = fixture();
    let names = |value: &Value| -> Vec<String> { serde_json::from_value(value.clone()).unwrap() };
    assert_eq!(names(&fixture["pass"]), scrub::SENT_SESSION_FACETS);
    assert_eq!(
        names(&fixture["landing"]["blank"]),
        scrub::UNSENT_LANDING_FIELDS
    );
    assert_eq!(names(&fixture["landing"]["phases"]), scrub::LANDING_PHASES);
    assert_eq!(
        fixture["session_art"]["fallback_glyph_max_chars"],
        json!(scrub::MAX_ART_GLYPH_CHARS)
    );
    for case in fixture["bags"].as_array().unwrap() {
        let mut bag = case["bag"].clone();
        blank_session_facets(&mut bag);
        assert_eq!(bag, case["sent"], "{}", case["name"]);
        let mut envelope = json!({"id": "t", "facets": case["bag"]});
        blank_task_envelope(&mut envelope);
        assert_eq!(envelope["facets"], case["sent"], "{}", case["name"]);
    }
    for case in fixture["rows"].as_array().unwrap() {
        let namespace = case["namespace"].as_str().unwrap();
        let pk = serde_json::to_string(&["session", "t", namespace]).unwrap();
        let mut envelope = json!({"value": case["value"]});
        blank_sent_envelope("core", "core_record_facets", &pk, &mut envelope);
        assert_eq!(envelope["value"], case["sent"], "{}", case["name"]);
        // Rows of other kinds leave as they are.
        let pk = serde_json::to_string(&["account", "t", namespace]).unwrap();
        let mut envelope = json!({"value": case["value"]});
        blank_sent_envelope("core", "core_record_facets", &pk, &mut envelope);
        assert_eq!(envelope["value"], case["value"]);
    }
}

#[test]
fn blanking_twice_equals_once() {
    let fixture = fixture();
    let mut bags: Vec<Value> = fixture["bags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case["bag"].clone())
        .collect();
    bags.push(marked_bag());
    for bag in bags {
        let mut once = json!({"id": "t", "title": "x", "facets": bag});
        blank_task_envelope(&mut once);
        let mut twice = once.clone();
        blank_task_envelope(&mut twice);
        assert_eq!(once, twice);
    }
    for case in fixture["rows"].as_array().unwrap() {
        let pk =
            serde_json::to_string(&["session", "t", case["namespace"].as_str().unwrap()]).unwrap();
        let mut once = json!({"value": case["value"]});
        blank_sent_envelope("core", "core_record_facets", &pk, &mut once);
        let mut twice = once.clone();
        blank_sent_envelope("core", "core_record_facets", &pk, &mut twice);
        assert_eq!(once, twice);
    }
}

/// Every byte this store holds queued to send.
fn queued(db: &VaporStore) -> String {
    let mut bytes = dump(db, "SELECT * FROM _vapor_outbox").join("\n");
    bytes.push_str(&dump(db, "SELECT envelope_json FROM core_tasks").join("\n"));
    bytes
}

/// Every op this store sends next, and every byte of its pushes.
fn leaving(db: &VaporStore, capture: &Capture) -> String {
    let mut bytes = serde_json::to_string(&db.pending_outbox_ops(400).unwrap()).unwrap();
    push_all(db, capture);
    for body in capture.bodies.lock().unwrap().iter() {
        bytes.push_str(&String::from_utf8_lossy(body));
    }
    bytes
}

// spec[verify sync.facets.readable-blank]
#[test]
fn marked_facets_never_leave_through_sync() {
    for rows_on in [false, true] {
        let db = VaporStore::open_in_memory("mac-a").unwrap();
        if rows_on {
            db.session_facets_dry_run().unwrap();
        }
        let capture = Capture::default();
        // First send, a change, an outbox row an older build queued readable, and a removal.
        db.upsert_task(&task("t", "mac-a", marked_bag())).unwrap();
        let mut changed = marked_bag();
        changed["example/notes"]["text"] = json!(format!("{MARK} again"));
        db.upsert_task(&task("t", "mac-a", changed.clone()))
            .unwrap();
        let at_rest = queued(&db);
        assert!(!at_rest.contains(MARK), "rows on: {rows_on}");
        assert!(at_rest.contains("example/notes"));
        {
            let guard = db.inner.lock().unwrap();
            guard
                .conn
                .execute(
                    "INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc,changed_cols_json,envelope_json)
                     VALUES('core','core_record_facets','[\"session\",\"t\",\"old/notes\"]','upsert',?1,'[\"value\"]',?2)",
                    &[
                        HlcStamp::format(NOW, 0, "00000000000000aa").as_str().into(),
                        json!({"value": {"text": MARK}}).to_string().into(),
                    ],
                )
                .unwrap();
        }
        let sent = leaving(&db, &capture);
        assert!(!sent.contains(MARK), "rows on: {rows_on}");
        assert!(sent.contains("vapor.landing") && sent.contains("example/notes"));
        // Nothing stored here changed: the origin shows its own values.
        let stored = db.get_task("t").unwrap().unwrap();
        assert_eq!(serde_json::to_value(&stored.facets).unwrap(), changed);
        if rows_on {
            assert_eq!(
                db.record_facet("session", "t", "vapor.landing").unwrap(),
                Some(changed["vapor.landing"].clone())
            );
        }
    }
}

// spec[verify sync.facets.allow-list]
#[test]
fn allow_listed_namespaces_arrive_whole() {
    let origin = VaporStore::open_in_memory("mac-a").unwrap();
    let phone = VaporStore::open_in_memory("phone").unwrap();
    for db in [&origin, &phone] {
        db.session_facets_dry_run().unwrap();
    }
    origin
        .upsert_task(&task("t", "mac-a", marked_bag()))
        .unwrap();
    let mut seq = 0;
    phone
        .apply_remote_changes(&drain(&origin, &mut seq), NOW)
        .unwrap();
    let shown = phone.get_task("t").unwrap().unwrap();
    for (namespace, value) in allowed().as_object().unwrap() {
        assert_eq!(&shown.facets[namespace], value, "{namespace}");
        // Where the origin keeps a row, the row arrives whole too.
        let row = origin.record_facet("session", "t", namespace).unwrap();
        assert_eq!(phone.record_facet("session", "t", namespace).unwrap(), row);
    }
    assert_eq!(shown.facets["example/notes"], json!({}));
    // The landing keeps its number, phase, and counts; nothing links anywhere.
    let landing = shown.landing().unwrap();
    assert_eq!(
        (landing.pr, landing.checks_passed, landing.checks_total),
        (42, 3, 5)
    );
    assert_eq!(
        (
            landing.repo.as_str(),
            landing.url.as_str(),
            landing.detail.as_str()
        ),
        ("", "", "")
    );
}

#[test]
fn released_host_decodes_a_blanked_record() {
    let mut envelope = serde_json::to_value(task("t", "mac-a", marked_bag())).unwrap();
    blank_task_envelope(&mut envelope);
    let decoded: TaskRecord = serde_json::from_value(envelope).unwrap();
    assert_eq!(
        decoded.facets.len(),
        marked_bag().as_object().unwrap().len()
    );
    assert_eq!(decoded.landing().unwrap().url, "");
    // A landing sent as `{}` reads as no landing.
    let mut bare = decoded.clone();
    bare.facets
        .insert(vapor_proto::LANDING_FACET.into(), json!({}));
    assert_eq!(bare.landing(), None);
}

/// `changes` as they come back: the same sent form at a newer stamp, as when the relay
/// or another device sends it again.
fn sent_again(changes: &[SyncChange], seq: &mut i64) -> Vec<SyncChange> {
    changes
        .iter()
        .map(|change| {
            *seq += 1;
            let hlc = HlcStamp::format(NOW * 2 + *seq as u64, 0, "00000000000000bb");
            let mut again = change.clone();
            again.server_seq = *seq;
            again.col_hlcs = again
                .col_hlcs
                .keys()
                .map(|col| (col.clone(), hlc.clone()))
                .collect();
            again.hlc = hlc;
            again
        })
        .collect()
}

// spec[verify sync.facets.origin-keeps]
#[test]
fn origin_keeps_its_values_against_its_blank_sent_back() {
    for rows_on in [false, true] {
        let db = VaporStore::open_in_memory("mac-a").unwrap();
        if rows_on {
            db.session_facets_dry_run().unwrap();
        }
        db.upsert_task(&task("t", "mac-a", marked_bag())).unwrap();
        let mut seq = 0;
        let sent = drain(&db, &mut seq);
        assert_eq!(
            sent.iter()
                .any(|change| change.table == "core_record_facets"),
            rows_on
        );
        // The echo at its own stamp, then the same blanks newer: both carriers.
        db.apply_remote_changes(&sent, NOW).unwrap();
        db.apply_remote_changes(&sent_again(&sent, &mut seq), NOW)
            .unwrap();
        let shown = db.get_task("t").unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(&shown.facets).unwrap(),
            marked_bag(),
            "rows on: {rows_on}"
        );
        if rows_on {
            for (namespace, value) in marked_bag().as_object().unwrap() {
                // `vapor.settings` holds a `config` key, which a row refuses: bag only.
                let expected = (namespace != "vapor.settings").then_some(value);
                assert_eq!(
                    db.record_facet("session", "t", namespace).unwrap().as_ref(),
                    expected
                );
            }
        }
        // Removed here, then written again elsewhere with the blanks: the values come back.
        db.remove_task("t", 20).unwrap();
        let record: Vec<SyncChange> = sent
            .iter()
            .filter(|change| change.table == "core_tasks")
            .cloned()
            .collect();
        db.apply_remote_changes(&sent_again(&record, &mut seq), NOW)
            .unwrap();
        let shown = db.get_task("t").unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(&shown.facets).unwrap(),
            marked_bag(),
            "rows on: {rows_on}"
        );
    }
}

fn landing(phase: &str) -> Value {
    json!({
        "repo": "acme/ledger-app", "pr": 42, "url": "https://example.test/acme/ledger-app/pull/42",
        "phase": phase, "checks_passed": 5, "checks_total": 5, "detail": "draft", "merge": true,
    })
}

#[test]
fn stale_landing_from_another_device_keeps_the_origin_text() {
    for rows_on in [false, true] {
        let origin = VaporStore::open_in_memory("mac-a").unwrap();
        let other = VaporStore::open_in_memory("mac-b").unwrap();
        if rows_on {
            origin.session_facets_dry_run().unwrap();
            other.session_facets_dry_run().unwrap();
        }
        origin
            .upsert_task(&task(
                "t",
                "mac-a",
                json!({"vapor.landing": landing("checking")}),
            ))
            .unwrap();
        let mut seq = 0;
        other
            .apply_remote_changes(&drain(&origin, &mut seq), NOW)
            .unwrap();
        // The origin moves on; the other device has not pulled that yet.
        origin
            .upsert_task(&task(
                "t",
                "mac-a",
                json!({"vapor.landing": landing("merged")}),
            ))
            .unwrap();
        // The other device writes its copy of the bag for another reason.
        let mut copy = other.get_task("t").unwrap().unwrap();
        copy.facets.insert("vapor.lost".into(), json!({"at": 1}));
        other.upsert_task(&copy).unwrap();
        let theirs: Vec<SyncChange> = drain(&other, &mut seq)
            .into_iter()
            .filter(|change| change.table == "core_tasks")
            .collect();
        // Newer than anything the origin wrote.
        origin
            .apply_remote_changes(&sent_again(&theirs, &mut seq), NOW)
            .unwrap();
        let kept = &origin.get_task("t").unwrap().unwrap().facets["vapor.landing"];
        for key in ["repo", "url", "detail"] {
            assert_eq!(
                kept[key],
                landing("merged")[key],
                "rows on: {rows_on}, {key}"
            );
        }
    }
}

#[test]
fn landing_for_another_pull_request_replaces_the_origin_text() {
    // Rows off: the bag carries the landing. Each pair is (origin's pr, incoming pr).
    for (own_pr, their_pr) in [(Some(42), Some(43)), (None, None), (Some(42), None)] {
        let with_pr = |pr: Option<i64>, phase: &str| {
            let mut value = landing(phase);
            match pr {
                Some(pr) => value["pr"] = json!(pr),
                None => {
                    value.as_object_mut().unwrap().remove("pr");
                }
            }
            value
        };
        let origin = VaporStore::open_in_memory("mac-a").unwrap();
        let other = VaporStore::open_in_memory("mac-b").unwrap();
        origin
            .upsert_task(&task(
                "t",
                "mac-a",
                json!({"vapor.landing": with_pr(own_pr, "checking")}),
            ))
            .unwrap();
        let mut seq = 0;
        other
            .apply_remote_changes(&drain(&origin, &mut seq), NOW)
            .unwrap();
        let mut copy = other.get_task("t").unwrap().unwrap();
        copy.facets
            .insert("vapor.landing".into(), with_pr(their_pr, "merged"));
        other.upsert_task(&copy).unwrap();
        let theirs: Vec<SyncChange> = drain(&other, &mut seq)
            .into_iter()
            .filter(|change| change.table == "core_tasks")
            .collect();
        origin
            .apply_remote_changes(&sent_again(&theirs, &mut seq), NOW)
            .unwrap();
        let taken = &origin.get_task("t").unwrap().unwrap().facets["vapor.landing"];
        let case = format!("{own_pr:?} then {their_pr:?}");
        assert_eq!(taken["phase"], "merged", "{case}");
        assert_eq!(
            taken.get("pr"),
            their_pr.map(|pr| json!(pr)).as_ref(),
            "{case}"
        );
        for key in ["repo", "url", "detail"] {
            assert_eq!(taken[key], "", "{case}, {key}");
        }
    }
}

/// What an older build left: readable queued copies of every record, and no record of
/// the rewrite. Written as that build wrote them, without queueing anything.
fn as_an_older_build_left_it(db: &VaporStore) {
    let guard = db.inner.lock().unwrap();
    let conn = &guard.conn;
    conn.execute(
        "UPDATE _vapor_sync_suppress SET suppress = 1 WHERE id = 1",
        &[],
    )
    .unwrap();
    for id in ["sent", "t"] {
        let readable = serde_json::to_string(&task(id, "mac-a", marked_bag())).unwrap();
        conn.execute(
            "UPDATE core_tasks SET envelope_json=?2 WHERE id=?1",
            &[id.into(), readable.as_str().into()],
        )
        .unwrap();
        conn.execute(
            "UPDATE _vapor_outbox SET envelope_json=?2 WHERE table_name='core_tasks' AND pk=?1",
            &[id.into(), readable.as_str().into()],
        )
        .unwrap();
    }
    conn.execute(
        "UPDATE _vapor_sync_suppress SET suppress = 0 WHERE id = 1",
        &[],
    )
    .unwrap();
}

/// The values this store keeps as its own: records, bags and stored facet rows.
fn kept(db: &VaporStore) -> Vec<String> {
    let mut rows = dump(
        db,
        "SELECT id, record_json, facets_json FROM core_tasks ORDER BY id",
    );
    rows.extend(dump(
        db,
        "SELECT * FROM core_record_facets ORDER BY kind, entity_id, namespace",
    ));
    rows
}

// spec[verify sync.facets.queued-rewritten]
#[test]
fn queued_bytes_an_older_build_wrote_are_rewritten_at_open() {
    for rows_on in [false, true] {
        let path = std::env::temp_dir().join(format!(
            "vapor-sent-form-{}-{}-{rows_on}.db",
            std::process::id(),
            NOW
        ));
        let _ = std::fs::remove_file(&path);
        let (values, ops) = {
            let db = VaporStore::open(&path, "mac-a").unwrap();
            if rows_on {
                db.session_facets_dry_run().unwrap();
            }
            // One record already sent and acknowledged, one still queued.
            db.upsert_task(&task("sent", "mac-a", marked_bag()))
                .unwrap();
            drain(&db, &mut 0);
            db.upsert_task(&task("t", "mac-a", marked_bag())).unwrap();
            as_an_older_build_left_it(&db);
            meta_sql(
                &db,
                "INSERT INTO _vapor_outbox(namespace,table_name,pk,op,hlc,changed_cols_json,envelope_json)
                 VALUES('core','core_record_facets','[\"session\",\"t\",\"old/notes\"]','upsert','1',
                 '[\"value\"]',?1)",
                &json!({"value": {"text": MARK}}).to_string(),
            );
            meta_sql(
                &db,
                "DELETE FROM _vapor_meta WHERE key=?1",
                "sync.sent_form",
            );
            assert!(queued(&db).contains(MARK));
            (kept(&db), db.outbox_len().unwrap())
        };
        let db = VaporStore::open(&path, "mac-a").unwrap();
        assert!(!queued(&db).contains(MARK), "rows on: {rows_on}");
        // The pass queues nothing: the acknowledged record stays sent.
        assert_eq!(db.outbox_len().unwrap(), ops, "rows on: {rows_on}");
        assert_eq!(kept(&db), values, "rows on: {rows_on}");
        assert_eq!(
            serde_json::to_value(db.get_task("t").unwrap().unwrap().facets).unwrap(),
            marked_bag()
        );
        assert_eq!(
            one(
                &db,
                "SELECT value FROM _vapor_meta WHERE key='sync.sent_form'"
            ),
            SENT_FORM_VERSION
        );
        assert_eq!(
            one(
                &db,
                "SELECT CAST(suppress AS TEXT) FROM _vapor_sync_suppress"
            ),
            "0"
        );
        // Marked done: a later open leaves queued bytes as they are.
        as_an_older_build_left_it(&db);
        drop(db);
        let db = VaporStore::open(&path, "mac-a").unwrap();
        assert!(queued(&db).contains(MARK), "rows on: {rows_on}");
        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}

fn one(db: &VaporStore, sql: &str) -> String {
    let guard = db.inner.lock().unwrap();
    guard.conn.query(sql, &[]).unwrap()[0].get_string(0)
}

fn meta_sql(db: &VaporStore, sql: &str, value: &str) {
    let guard = db.inner.lock().unwrap();
    guard.conn.execute(sql, &[value.into()]).unwrap();
}
