// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Session facets as `session` rows: the origin host writes and rebuilds, every device
//! ingests, released hosts keep their bag.
use super::*;
use crate::tests::sample_task;
use serde_json::json;
use vapor_proto::HostId;

const NOW: u64 = 1_765_000_000_000;

pub(crate) fn task(id: &str, host: &str, facets: Value) -> TaskRecord {
    let mut task = sample_task(id, "facets", 10);
    task.host_id = Some(HostId(host.into()));
    task.facets = serde_json::from_value(facets).unwrap();
    task
}

/// Every queued op of `db`, as the relay hands them on from sequence `seq`, acked.
pub(crate) fn drain(db: &VaporStore, seq: &mut i64) -> Vec<SyncChange> {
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
    // Both namespaces leave as `{}`, which a row accepts; the values stay on the origin.
    assert_eq!(rows(&phone, "t"), ["art", "where"]);
    assert_eq!(bag(&phone, "t"), ["art", "where"]);
    assert_eq!(
        phone.record_facet("session", "t", "art").unwrap(),
        Some(json!({}))
    );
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

fn meta(db: &VaporStore, sql: &str) {
    let guard = db.inner.lock().unwrap();
    guard.conn.execute(sql, &[]).unwrap();
}

/// Rows of `table` as text, ordered, for comparing two stores.
pub(crate) fn dump(db: &VaporStore, sql: &str) -> Vec<String> {
    let guard = db.inner.lock().unwrap();
    let rows = guard.conn.query(sql, &[]).unwrap();
    rows.iter()
        .map(|row| {
            (0..row.0.len())
                .map(|i| format!("{:?}", row.0[i]))
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

/// `origin` and `other` hold session `t` of `origin` with rows `a` and the given bag.
fn shared(facets: Value) -> (VaporStore, VaporStore, i64) {
    let origin = VaporStore::open_in_memory("mac-o").unwrap();
    let other = VaporStore::open_in_memory("mac-n").unwrap();
    for db in [&origin, &other] {
        db.session_facets_dry_run().unwrap();
    }
    origin.upsert_task(&task("t", "mac-o", facets)).unwrap();
    let mut seq = 0;
    other
        .apply_remote_changes(&drain(&origin, &mut seq), NOW)
        .unwrap();
    (origin, other, seq)
}

#[test]
fn own_bag_only_values_survive_a_newer_bag_from_another_device() {
    let (origin, other, mut seq) =
        shared(json!({"a": {"n": 1}, "where": {"dir": "/Users/dev/src/app"}}));
    origin
        .upsert_task(&task(
            "t",
            "mac-o",
            json!({"a": {"n": 1}, "where": {"dir": "/Users/dev/src/other"}}),
        ))
        .unwrap();
    let ours = drain(&origin, &mut seq);
    // Before pulling, the other device writes its older copy with one more namespace.
    let mut copy = other.get_task("t").unwrap().unwrap();
    copy.facets.insert("c".into(), json!({"n": 3}));
    other.upsert_task(&copy).unwrap();
    let theirs = drain(&other, &mut seq);
    let report = origin.apply_remote_changes(&theirs, NOW).unwrap();
    assert_eq!(report.rebuilt, ["t"]);
    let kept = origin.get_task("t").unwrap().unwrap().facets;
    assert_eq!(kept["where"], json!({"dir": "/Users/dev/src/other"}));
    assert_eq!(bag(&origin, "t"), ["a", "where"]);
    // The origin's bag goes out again at a newer stamp, and the other device takes it.
    let resent = drain(&origin, &mut seq);
    assert_eq!(resent.len(), 1);
    other.apply_remote_changes(&ours, NOW).unwrap();
    other.apply_remote_changes(&resent, NOW).unwrap();
    assert_eq!(bag(&other, "t"), ["a", "where"]);
    // Elsewhere the namespaces arrive blank.
    assert_eq!(
        other.get_task("t").unwrap().unwrap().facets["where"],
        json!({})
    );
}

#[test]
fn removal_while_rows_are_off_stays_removed() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    db.session_facets_dry_run().unwrap();
    db.upsert_task(&task("t", "mac-a", json!({"a": {"n": 1}, "x": {"n": 2}})))
        .unwrap();
    db.set_session_facets(Some(false)).unwrap();
    db.upsert_task(&task("t", "mac-a", json!({"a": {"n": 1}})))
        .unwrap();
    assert_eq!(rows(&db, "t"), ["a", "x"]);
    // Turning rows on reruns the dry run, which counts the row the bag lacks.
    db.set_session_facets(Some(true)).unwrap();
    let report: facets::SessionFacetsReport = {
        let guard = db.inner.lock().unwrap();
        let rows = guard
            .conn
            .query(
                "SELECT value FROM _vapor_meta WHERE key='sync.session_facets.dry_run'",
                &[],
            )
            .unwrap();
        serde_json::from_str(&rows[0].get_string(0)).unwrap()
    };
    assert_eq!(report.rows_missing_from_bag, [("x".to_owned(), 1)].into());
    let mut next = task("t", "mac-a", json!({"a": {"n": 1}}));
    next.title = "renamed".into();
    db.upsert_task(&next).unwrap();
    assert_eq!(rows(&db, "t"), ["a"]);
    assert_eq!(bag(&db, "t"), ["a"]);
}

#[test]
fn removal_under_a_released_build_stays_removed() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    db.session_facets_dry_run().unwrap();
    db.upsert_task(&task("t", "mac-a", json!({"a": {"n": 1}, "x": {"n": 2}})))
        .unwrap();
    // A released build knows neither key and writes the bag as one column.
    meta(
        &db,
        "DELETE FROM _vapor_meta WHERE key LIKE 'sync.session_facets%'",
    );
    db.upsert_task(&task("t", "mac-a", json!({"a": {"n": 1}})))
        .unwrap();
    // Upgraded again: the dry run at start counts the row, and the next write removes it.
    let report = db.session_facets_dry_run().unwrap();
    assert_eq!(report.rows_missing_from_bag, [("x".to_owned(), 1)].into());
    let mut next = task("t", "mac-a", json!({"a": {"n": 1}}));
    next.title = "renamed".into();
    db.upsert_task(&next).unwrap();
    assert_eq!(rows(&db, "t"), ["a"]);
    assert_eq!(bag(&db, "t"), ["a"]);
}

#[test]
fn another_devices_row_never_replaces_an_own_row() {
    let (origin, other, mut seq) = shared(json!({"a": {"n": 1}}));
    other
        .patch_record_facet("session", "t", "a", &json!({}), NOW + 5)
        .unwrap();
    let report = origin
        .apply_remote_changes(&drain(&other, &mut seq), NOW)
        .unwrap();
    assert!(report.rebuilt.is_empty());
    assert_eq!(
        origin.record_facet("session", "t", "a").unwrap(),
        Some(json!({"n": 1}))
    );
    assert_eq!(
        origin.get_task("t").unwrap().unwrap().facets["a"],
        json!({"n": 1})
    );
}

#[test]
fn tombstone_from_another_device_removes_its_namespace() {
    let (origin, other, mut seq) = shared(json!({"a": {"n": 1}}));
    other
        .patch_record_facet("session", "t", "c", &json!({"n": 3}), NOW + 5)
        .unwrap();
    origin
        .apply_remote_changes(&drain(&other, &mut seq), NOW)
        .unwrap();
    assert_eq!(bag(&origin, "t"), ["a", "c"]);
    other
        .patch_record_facet("session", "t", "c", &Value::Null, NOW + 6)
        .unwrap();
    let report = origin
        .apply_remote_changes(&drain(&other, &mut seq), NOW)
        .unwrap();
    assert_eq!(report.rebuilt, ["t"]);
    assert_eq!(bag(&origin, "t"), ["a"]);
}

#[test]
fn a_row_namespace_turned_refused_stays_in_the_bag() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    db.session_facets_dry_run().unwrap();
    db.upsert_task(&task("t", "mac-a", json!({"w": {"n": 1}})))
        .unwrap();
    assert_eq!(rows(&db, "t"), ["w"]);
    let home = json!({"dir": "/Users/dev/src/app"});
    db.upsert_task(&task("t", "mac-a", json!({"w": home.clone()})))
        .unwrap();
    assert!(rows(&db, "t").is_empty());
    assert_eq!(db.get_task("t").unwrap().unwrap().facets["w"], home);
    // A later rebuild keeps it too.
    let mut next = task("t", "mac-a", json!({"w": home.clone()}));
    next.title = "renamed".into();
    db.upsert_task(&next).unwrap();
    assert_eq!(db.get_task("t").unwrap().unwrap().facets["w"], home);
}

#[test]
fn rows_off_store_matches_one_without_the_feature() {
    let other = VaporStore::open_in_memory("mac-n").unwrap();
    other.session_facets_dry_run().unwrap();
    other
        .upsert_task(&task("t", "mac-a", json!({"a": {"n": 1}})))
        .unwrap();
    other
        .upsert_task(&task("f", "mac-n", json!({"x": {"n": 2}})))
        .unwrap();
    other
        .patch_record_facet("session", "t", "b", &json!({"n": 3}), NOW)
        .unwrap();
    let mut seq = 0;
    let page = drain(&other, &mut seq);
    let released: Vec<SyncChange> = page
        .iter()
        .filter(|ch| ch.table != "core_record_facets")
        .cloned()
        .collect();
    assert!(released.len() < page.len());
    let off = VaporStore::open_in_memory("mac-a").unwrap();
    let without = VaporStore::open_in_memory("mac-a").unwrap();
    off.set_session_facets(Some(false)).unwrap();
    off.apply_remote_changes(&page, NOW).unwrap();
    without.apply_remote_changes(&released, NOW).unwrap();
    for sql in [
        "SELECT * FROM core_record_facets ORDER BY 1,2,3",
        "SELECT * FROM core_tasks ORDER BY id",
        "SELECT * FROM _vapor_session_rebuild",
        "SELECT namespace,table_name,pk,op,hlc,changed_cols_json,envelope_json FROM _vapor_outbox",
    ] {
        assert_eq!(dump(&off, sql), dump(&without, sql), "{sql}");
    }
}

#[test]
fn failed_rebuild_keeps_the_page_and_stays_queued() {
    let (origin, other, mut seq) = shared(json!({"a": {"n": 1}}));
    meta(
        &origin,
        r#"UPDATE core_tasks SET record_json='{"id":"t","host_id":"mac-o"}' WHERE id='t'"#,
    );
    other
        .patch_record_facet("session", "t", "c", &json!({"n": 3}), NOW + 5)
        .unwrap();
    let report = origin
        .apply_remote_changes(&drain(&other, &mut seq), NOW)
        .unwrap();
    assert_eq!(report.rebuild_failed, ["t"]);
    assert_eq!(rows(&origin, "t"), ["a", "c"]);
    assert_eq!(
        dump(&origin, "SELECT id FROM _vapor_session_rebuild"),
        ["Text(\"t\")"]
    );
}

#[test]
fn rows_rebuild_after_clock_bound_and_held_applies() {
    use crate::sync_clock::{DeviceNowMs, ReceivedChange, RelayHello, RelayTimeMs};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let bound = |at: u64| RelayHello {
        features: [crate::sync_clock::CLOCK_BOUND_FEATURE.to_owned()].into(),
        relay_time: Some(RelayTimeMs::from_relay(at)),
    };
    let (origin, other, mut seq) = shared(json!({"a": {"n": 1}}));
    other
        .patch_record_facet("session", "t", "b", &json!({"n": 2}), now)
        .unwrap();
    let page: Vec<ReceivedChange> = drain(&other, &mut seq)
        .into_iter()
        .map(Into::into)
        .collect();
    let report = origin
        .apply_received_changes(&bound(now), &page, DeviceNowMs::from_device(now))
        .unwrap();
    assert_eq!(report.applied.rebuilt, ["t"]);
    assert_eq!(bag(&origin, "t"), ["a", "b"]);
    // Held while the relay's time is far behind, then released by a hello without it.
    other
        .patch_record_facet("session", "t", "c", &json!({"n": 3}), now + 1)
        .unwrap();
    let page: Vec<ReceivedChange> = drain(&other, &mut seq)
        .into_iter()
        .map(Into::into)
        .collect();
    let held = origin
        .apply_received_changes(
            &bound(now - 3_600_000),
            &page,
            DeviceNowMs::from_device(now),
        )
        .unwrap();
    assert_eq!(held.held, 1);
    let report = origin
        .apply_received_changes(&RelayHello::default(), &[], DeviceNowMs::from_device(now))
        .unwrap();
    assert_eq!(report.applied.rebuilt, ["t"]);
    assert_eq!(bag(&origin, "t"), ["a", "b", "c"]);
}

#[test]
fn bag_only_values_survive_a_blank_row_and_a_tombstone_from_another_device() {
    // Written before rows were on: the values live only in the origin's bag.
    let origin = VaporStore::open_in_memory("mac-o").unwrap();
    let other = VaporStore::open_in_memory("mac-n").unwrap();
    origin
        .upsert_task(&task("t", "mac-o", json!({"a": {"n": 1}, "b": {"n": 2}})))
        .unwrap();
    let mut seq = 0;
    other
        .apply_remote_changes(&drain(&origin, &mut seq), NOW)
        .unwrap();
    origin.session_facets_dry_run().unwrap();
    other.session_facets_dry_run().unwrap();
    other
        .patch_record_facet("session", "t", "a", &json!({}), NOW + 5)
        .unwrap();
    other
        .patch_record_facet("session", "t", "b", &Value::Null, NOW + 6)
        .unwrap();
    let report = origin
        .apply_remote_changes(&drain(&other, &mut seq), NOW)
        .unwrap();
    assert!(report.rebuilt.is_empty());
    assert!(rows(&origin, "t").is_empty());
    let kept = origin.get_task("t").unwrap().unwrap().facets;
    assert_eq!(
        serde_json::to_value(kept).unwrap(),
        json!({"a": {"n": 1}, "b": {"n": 2}})
    );
}
