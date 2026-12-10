// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Session facets as `session` rows: the origin host writes and rebuilds, every device
//! ingests, released hosts keep their bag.
use super::*;
use crate::tests::sample_task;
use serde_json::json;
use vapor_proto::HostId;

const NOW: u64 = 1_765_000_000_000;

fn task(id: &str, host: &str, facets: Value) -> TaskRecord {
    let mut task = sample_task(id, "facets", 10);
    task.host_id = Some(HostId(host.into()));
    task.facets = serde_json::from_value(facets).unwrap();
    task
}

/// Every queued op of `db`, as the relay hands them on from sequence `seq`, acked.
fn drain(db: &VaporStore, seq: &mut i64) -> Vec<SyncChange> {
    let ops = db.pending_outbox_ops(40).unwrap();
    if let Some(last) = ops.last() {
        db.ack_pushed_ops(last.local_seq).unwrap();
    }
    ops.into_iter()
        .map(|op| {
            *seq += 1;
            let mut envelope = op.envelope;
            let col_hlcs = envelope
                .as_object_mut()
                .and_then(|fields| fields.remove("_col_hlcs"))
                .map(|clocks| serde_json::from_value(clocks).unwrap())
                .unwrap_or_default();
            SyncChange {
                server_seq: *seq,
                namespace: op.namespace,
                table: op.table,
                pk: op.pk,
                op: op.op,
                hlc: op.hlc,
                fence: op.fence,
                changed_cols: op.changed_cols.into_keys().collect(),
                col_hlcs,
                envelope,
                device_id: None,
            }
        })
        .collect()
}

fn rows(db: &VaporStore, id: &str) -> Vec<String> {
    let id = id.to_owned();
    let bags = db.record_facets("session", std::iter::once(&id)).unwrap();
    bags.get(&id)
        .map(|bag| bag.keys().cloned().collect())
        .unwrap_or_default()
}

fn bag(db: &VaporStore, id: &str) -> Vec<String> {
    db.get_task(id)
        .unwrap()
        .unwrap()
        .facets
        .into_keys()
        .collect()
}

fn session_ops(db: &VaporStore, table: &str) -> usize {
    db.pending_outbox_ops(40)
        .unwrap()
        .iter()
        .filter(|op| op.table == table)
        .count()
}

#[test]
fn released_bag_namespaces_survive_concurrent_rows() {
    // The origin runs a released build: no dry run, so its bag merges as one column.
    let origin = VaporStore::open_in_memory("mac-o").unwrap();
    let newer = VaporStore::open_in_memory("mac-n").unwrap();
    let phone = VaporStore::open_in_memory("phone").unwrap();
    for db in [&newer, &phone] {
        db.session_facets_dry_run().unwrap();
    }
    assert!(!origin.session_facets_enabled().unwrap());
    origin
        .upsert_task(&task("t", "mac-o", json!({"a": {"n": 1}})))
        .unwrap();
    let mut seq = 0;
    let mut relay = drain(&origin, &mut seq);
    newer.apply_remote_changes(&relay, NOW).unwrap();
    assert_eq!(rows(&newer, "t"), ["a"]);
    // Meanwhile a new build writes row b for the same session.
    newer
        .patch_record_facet("session", "t", "b", &json!({"n": 2}), NOW)
        .unwrap();
    relay.extend(drain(&newer, &mut seq));
    phone.apply_remote_changes(&relay, NOW).unwrap();
    // The origin upgrades and pulls everything: row b makes it rebuild its bag.
    origin.session_facets_dry_run().unwrap();
    let report = origin.apply_remote_changes(&relay, NOW).unwrap();
    assert_eq!(report.rebuilt, ["t"]);
    assert_eq!(bag(&origin, "t"), ["a", "b"]);
    let rebuilt = drain(&origin, &mut seq);
    assert_eq!(rebuilt.len(), 1);
    for db in [&newer, &phone] {
        db.apply_remote_changes(&rebuilt, NOW).unwrap();
        assert_eq!(rows(db, "t"), ["a", "b"]);
        assert_eq!(bag(db, "t"), ["a", "b"]);
    }
}

#[test]
fn facet_ingest_writes_no_outbox_on_foreign_record() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    db.session_facets_dry_run().unwrap();
    let other = VaporStore::open_in_memory("mac-b").unwrap();
    other
        .upsert_task(&task("f", "mac-b", json!({"a": {"n": 1}})))
        .unwrap();
    let mut seq = 0;
    let first = drain(&other, &mut seq);
    other
        .upsert_task(&task("f", "mac-b", json!({"b": {"n": 2}})))
        .unwrap();
    other
        .patch_record_facet("session", "f", "c", &json!({"n": 3}), NOW + 1)
        .unwrap();
    let second = drain(&other, &mut seq);
    for page in [first, second] {
        let report = db.apply_remote_changes(&page, NOW).unwrap();
        assert!(report.rebuilt.is_empty());
    }
    // Rows for every namespace seen, none removed; the record keeps the bag that won.
    assert_eq!(rows(&db, "f"), ["a", "b", "c"]);
    assert_eq!(bag(&db, "f"), ["b"]);
    assert_eq!(db.outbox_len().unwrap(), 0);
}

#[test]
fn facets_dry_run_lists_refused_values() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let local = json!({"art": {"n": 1}, "where": {"dir": "/Users/dev/src/app"}});
    db.upsert_task(&task("t", "mac-a", local)).unwrap();
    db.upsert_task(&task("u", "mac-a", json!({}))).unwrap();
    db.patch_record_facet("session", "u", "gone", &json!({"n": 1}), NOW)
        .unwrap();
    let queued = db.outbox_len().unwrap();
    let report = db.session_facets_dry_run().unwrap();
    assert_eq!(
        report,
        facets::SessionFacetsReport {
            bags: 1,
            namespaces: 2,
            would_become_rows: 1,
            refused: [("where".to_owned(), 1)].into(),
            rows_present: 1,
            rows_missing_from_bag: [("gone".to_owned(), 1)].into(),
        }
    );
    assert_eq!(db.outbox_len().unwrap(), queued);
    // Once on, a refused value stays in the bag and never becomes a row.
    assert!(db.session_facets_enabled().unwrap());
    db.upsert_task(&task(
        "t",
        "mac-a",
        json!({"art": {"n": 2}, "where": {"dir": "/Users/dev/src/other"}}),
    ))
    .unwrap();
    assert_eq!(rows(&db, "t"), ["art"]);
    assert_eq!(bag(&db, "t"), ["art", "where"]);
    let phone = VaporStore::open_in_memory("phone").unwrap();
    phone.session_facets_dry_run().unwrap();
    let mut seq = 0;
    phone
        .apply_remote_changes(&drain(&db, &mut seq), NOW)
        .unwrap();
    assert_eq!(rows(&phone, "t"), ["art"]);
    assert_eq!(bag(&phone, "t"), ["art", "where"]);
}

#[test]
fn origin_rows_ignore_its_bag_pulled_back() {
    // A bag of this host's record coming back from the relay, newer and different, is
    // not ingested into its rows; the rebuild reads the stored rows.
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    db.session_facets_dry_run().unwrap();
    db.upsert_task(&task("t", "mac-a", json!({"a": {"n": 1}})))
        .unwrap();
    let mut seq = 0;
    let mut back = drain(&db, &mut seq);
    let row = back.iter_mut().find(|ch| ch.table == "core_tasks").unwrap();
    row.envelope["facets"] = json!({"a": {}});
    row.hlc = HlcStamp::format(NOW * 2, 0, "00000000000000bb");
    row.col_hlcs.insert("facets".into(), row.hlc.clone());
    db.apply_remote_changes(&back, NOW).unwrap();
    let a = db.record_facet("session", "t", "a").unwrap();
    assert_eq!(a, Some(json!({"n": 1})));
    assert_eq!(
        db.get_task("t").unwrap().unwrap().facets["a"],
        json!({"n": 1})
    );
}

#[test]
fn origin_writes_facets_as_session_rows_and_removals_as_tombstones() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    db.upsert_task(&task("t", "mac-a", json!({"a": {"n": 1}})))
        .unwrap();
    // Off: the bag is one column, as on released builds.
    assert_eq!(session_ops(&db, "core_record_facets"), 0);
    db.session_facets_dry_run().unwrap();
    db.upsert_task(&task("t", "mac-a", json!({"a": {"n": 1}, "b": {"n": 2}})))
        .unwrap();
    assert_eq!(rows(&db, "t"), ["b"]);
    db.upsert_task(&task("t", "mac-a", json!({"a": {"n": 1}})))
        .unwrap();
    assert!(rows(&db, "t").is_empty());
    let ops = db.pending_outbox_ops(40).unwrap();
    let row_ops: Vec<_> = ops
        .iter()
        .filter(|op| op.table == "core_record_facets")
        .map(|op| op.op.as_str())
        .collect();
    assert_eq!(row_ops, ["delete"]);
    assert_eq!(bag(&db, "t"), ["a"]);
    // Another host's record written here makes no row.
    db.upsert_task(&task("f", "mac-b", json!({"z": {"n": 1}})))
        .unwrap();
    assert!(rows(&db, "f").is_empty());
    db.set_session_facets(Some(false)).unwrap();
    assert!(!db.session_facets_enabled().unwrap());
}
