// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use MemoryWriteResult::{Conflict, Saved};

const HOST: &str = "desk";
const PROJECT: &str = "release/guide";

fn write(id: &str, reference: &str, body: MemoryBody) -> MemoryWrite {
    MemoryWrite {
        project: PROJECT.into(),
        scope: "cli".into(),
        operation_id: id.into(),
        reference: reference.into(),
        expected_revision: 0,
        reported_at: None,
        effective_at: Some(2),
        body,
    }
}
fn observed(text: &str, source: MemorySource) -> MemoryBody {
    MemoryBody::Observation {
        text: text.into(),
        source,
    }
}
fn propose(references: &[(&str, Relation)]) -> MemoryBody {
    MemoryBody::Claim {
        proposition: "guide-first-step".into(),
        statement: "First step succeeds on Linux".into(),
        evidence: references
            .iter()
            .map(|(r, relation)| MemoryEdge {
                observation: (*r).into(),
                relation: *relation,
            })
            .collect(),
    }
}
fn person(db: &VaporStore, w: &MemoryWrite, now: u64) -> MemoryWriteResult {
    db.write_field_memory(HOST, None, w, || now, &|_| Ok(true))
        .unwrap()
}
fn query(reference: &str) -> MemoryRead {
    MemoryRead {
        project: PROJECT.into(),
        reference: reference.into(),
        known_through: None,
        purpose: None,
        effective_at: None,
    }
}
fn read(db: &VaporStore, q: &MemoryRead) -> Option<MemoryEntry> {
    db.read_field_memory(HOST, None, q, || 30, &|_| Ok(true))
        .unwrap()
}
#[test]
fn replay_reopens_and_two_derived_observations_share_an_original() {
    let dir =
        std::env::temp_dir().join(format!("vapor-field-memory-reopen-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("memory.db");
    let open = || VaporStore::open(&path, "desk").unwrap();
    let db = open();
    let first = write(
        "first",
        "observation/linux",
        observed("Linux succeeded", MemorySource::Firsthand),
    );
    let restricted_operation = MemoryWrite {
        operation_id: "restricted-operation".into(),
        ..first.clone()
    };
    assert_eq!(
        db.write_field_memory(HOST, None, &restricted_operation, || 5, &|s| Ok(
            !s.contains("restricted-operation")
        ))
        .unwrap(),
        MemoryWriteResult::Unavailable
    );
    let receipt = person(&db, &first, 5);
    assert!(matches!(receipt, Saved { .. }));
    drop(db);
    let db = open();
    assert_eq!(person(&db, &first, 10), receipt);
    let renamed = MemoryWrite {
        operation_id: "renamed".into(),
        reference: "observation/linux-again".into(),
        ..first.clone()
    };
    assert!(matches!(person(&db, &renamed, 10), Saved { .. }));
    let original_witnesses = read(&db, &query("observation/linux#r1")).unwrap().witnesses;
    assert_eq!(original_witnesses.len(), 1);
    assert_eq!(
        read(&db, &query("observation/linux-again#r1"))
            .unwrap()
            .witnesses,
        original_witnesses
    );
    let root = "observation/linux#r1";
    let summary = write(
        "summary",
        "observation/summary",
        observed(
            "The guide worked",
            MemorySource::Observation {
                reference: root.into(),
            },
        ),
    );
    assert!(matches!(person(&db, &summary, 11), Saved { .. }));
    let mut claim = write(
        "review",
        "claim/guide",
        propose(&[
            (root, Relation::Supports),
            ("observation/summary#r1", Relation::Supports),
        ]),
    );
    let Saved { receipt } = person(&db, &claim, 12) else {
        panic!("missing committed claim")
    };
    assert_eq!(
        read(&db, &query("claim/guide")).unwrap().witnesses,
        original_witnesses
    );
    claim.operation_id = "another-edit".into();
    assert_eq!(
        person(&db, &claim, 13),
        Conflict {
            current: Some("claim/guide#r1".into())
        }
    );
    claim.expected_revision = 1;
    claim.effective_at = Some(9);
    claim.body = MemoryBody::Withdraw {
        reason: "The guide covered only Linux".into(),
    };
    assert!(matches!(person(&db, &claim, 15), Saved { .. }));
    let mut before = query("claim/guide");
    before.known_through = Some(receipt.sequence);
    assert!(matches!(
        read(&db, &before).unwrap().body,
        MemoryBody::Claim { .. }
    ));
    before.known_through = None;
    before.effective_at = Some(8);
    assert_eq!(read(&db, &before).unwrap().receipt, receipt);
    assert!(matches!(
        read(&db, &query("claim/guide")).unwrap().body,
        MemoryBody::Withdraw { .. }
    ));
    // Even a withdrawal or past answer cannot reveal a newly protected premise.
    for q in [before, query("claim/guide")] {
        assert!(
            db.read_field_memory(HOST, None, &q, || 30, &|s| Ok(
                !s.contains("Linux succeeded")
            ))
            .unwrap()
            .is_none()
        );
    }
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restored_primary_without_its_witness_quarantines_history_and_fences_old_writes() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let first = write(
        "saw-locally",
        "observation/saw",
        observed("Synthetic guide", MemorySource::Firsthand),
    );
    assert!(matches!(person(&db, &first, 5), Saved { .. }));
    let copy = {
        let locked = db.inner.lock().unwrap();
        let primary = SqliteConn::open_in_memory()
            .unwrap()
            .copy_from(&locked.conn)
            .unwrap();
        VaporStore::with_conn(primary, HOST, locked.fts5_enabled)
    };
    assert!(read(&db, &query("observation/saw")).is_some());
    assert!(read(&copy, &query("observation/saw")).is_none());
    assert_eq!(person(&copy, &first, 9), MemoryWriteResult::Unavailable);
    let fresh = write(
        "fresh",
        "observation/fresh",
        observed("Review after restore", MemorySource::Firsthand),
    );
    assert!(matches!(person(&copy, &fresh, 10), Saved { .. }));
}

#[test]
fn explicit_pins_match_only_current_authorized_text_and_typed_backlinks() {
    use vapor_proto::field_evidence::EvidenceSearch;
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let original = write(
        "root",
        "observation/linux",
        observed("Platform GRAY", MemorySource::Firsthand),
    );
    let root = "observation/linux#r1";
    let derived = write(
        "derived",
        "claim/linux",
        propose(&[(root, Relation::Supports)]),
    );
    for w in [&original, &derived] {
        assert!(matches!(person(&db, w, 5), Saved { .. }));
    }
    let run = |q: &serde_json::Value, check: &TextCheck<'_>| {
        let q: EvidenceSearch = serde_json::from_value(q.clone()).unwrap();
        db.search_field_memory(HOST, None, &q, || 10, check)
            .unwrap()
    };
    let mut q = serde_json::json!({"project":PROJECT,"pins":["observation/linux#r1","claim/linux#r1","observation/missing#r1"],"text":"gRay"});
    let all = |_: &str| Ok(true);
    let page = run(&q, &all).unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].receipt.reference, root);
    assert_eq!(page.next_offset, Some(2));
    q["text"] = serde_json::Value::Null;
    q["links_to"] = serde_json::json!({"observation":root,"relation":"supports"});
    let page = run(&q, &all).unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].receipt.reference, "claim/linux#r1");
    let blocked = |s: &str| Ok(!s.contains("Platform GRAY"));
    let revoked = run(&q, &blocked).unwrap();
    assert!(revoked.rows.is_empty());
    assert_eq!(revoked.next_offset, Some(2));
    q["links_to"]["relation"] = serde_json::json!("challenges");
    assert!(run(&q, &all).unwrap().rows.is_empty());
    q["offset"] = serde_json::json!(2);
    let last = run(&q, &all).unwrap();
    assert!(last.rows.is_empty());
    assert_eq!(last.next_offset, None);
    q["pins"] = serde_json::json!(["observation/linux", "claim/linux#r1"]);
    assert!(run(&q, &all).is_none());
}

#[test]
fn relevance_orders_only_current_admitted_pins_across_input_windows() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let save = |name: &str, text: &str| {
        let w = write(
            name,
            &format!("observation/{name}"),
            observed(text, MemorySource::Firsthand),
        );
        assert!(matches!(person(&db, &w, 5), Saved { .. }));
    };
    save("first", "A fern grew.");
    save("tie", "A FERN grew.");
    save("repeat", "Fern beside a fern.");
    save("whole", "fErN");
    let pins =
        ["first", "tie", "hidden", "repeat", "whole"].map(|name| format!("observation/{name}#r1"));
    let read_page = |offset, order| {
        let params = serde_json::json!({"project":PROJECT,"pins":pins,"order":order,"text":"Fern","offset":offset});
        let q = serde_json::from_value(params).unwrap();
        let page = db
            .search_field_memory(HOST, None, &q, || 10, &|s| Ok(!s.contains("hidden")))
            .unwrap()
            .unwrap();
        assert!(q.accepts(&page));
        serde_json::to_value(page).unwrap()
    };
    let pages = || [0, 2, 4].map(|offset| read_page(offset, "relevance"));
    let ranked = pages();
    let refs = |page: &serde_json::Value| {
        page["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["receipt"]["reference"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(refs(&ranked[0]), [&pins[4], &pins[3]].map(String::as_str));
    assert_eq!(refs(&ranked[1]), [&pins[0], &pins[1]].map(String::as_str));
    assert!(refs(&ranked[2]).is_empty());
    assert_eq!(ranked[0]["next_offset"], 2);
    assert_eq!(ranked[1]["next_offset"], 4);
    assert!(ranked[2]["next_offset"].is_null());
    save("hidden", "fern");
    save("unrequested", "fern");
    assert_eq!(pages(), ranked);
    assert_eq!(
        refs(&read_page(0, "pins")),
        [&pins[0], &pins[1]].map(String::as_str)
    );
}
