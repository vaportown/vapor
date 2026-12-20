// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The released client's `core_tasks` merge, run on each difference the fixture names in a
//! `releasedClient` case, so the text there stays true. Each test states what the released
//! path does and checks the fixture's cloud result for the same shape differs.
use super::*;
use crate::VaporStore;
use crate::tests::sample_task;
use serde_json::{Value, json};
use vapor_proto::SyncChange;

const FIXTURE: &[u8] = include_bytes!("../../../vapor-proto/fixtures/sync-merge-v1.json");

fn s(ms: u64) -> String {
    format!("{:013}0000-000000000000000b", 1_765_000_000_000 + ms)
}

fn upsert(seq: i64, ms: u64, fence: i64, edit: impl FnOnce(&mut Value)) -> SyncChange {
    let mut envelope = serde_json::to_value(sample_task("row-1", "t10", 1)).unwrap();
    edit(&mut envelope);
    let col_hlcs = envelope
        .as_object_mut()
        .unwrap()
        .remove("_col_hlcs")
        .unwrap_or(json!({}));
    serde_json::from_value(json!({
        "serverSeq": seq, "namespace": "core", "table": "core_tasks", "pk": "row-1",
        "op": "upsert", "hlc": s(ms), "fence": fence, "envelope": envelope, "colHlcs": col_hlcs,
    }))
    .unwrap()
}

fn delete(seq: i64, ms: u64, fence: i64) -> SyncChange {
    serde_json::from_value(json!({
        "serverSeq": seq, "namespace": "core", "table": "core_tasks", "pk": "row-1",
        "op": "delete", "hlc": s(ms), "fence": fence, "envelope": {},
    }))
    .unwrap()
}

fn run(changes: &[SyncChange]) -> (Option<Value>, String, i64, bool) {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    store.apply_remote_changes(changes, 1).unwrap();
    let guard = store.inner.lock().unwrap();
    let rows = guard
        .conn
        .query(
            "SELECT record_json, hlc, fence, deleted FROM core_tasks WHERE id='row-1'",
            &[],
        )
        .unwrap();
    let row = rows.first().unwrap();
    (
        serde_json::from_str(&row.get_string(0)).ok(),
        row.get_string(1),
        row.get_i64(2),
        row.get_i64(3) == 1,
    )
}

fn cloud(name: &str) -> Value {
    // The expected answers are immutable. Each test still gets a fresh store.
    static EXPECTED: std::sync::LazyLock<Json> =
        std::sync::LazyLock::new(|| Json::parse(std::str::from_utf8(FIXTURE).unwrap()).unwrap());
    let key = |k: &str| Utf16::new(k);
    let Some(Json::Array(cases)) = EXPECTED.as_object().unwrap().get(&key("cases")) else {
        panic!("cases")
    };
    let case = cases
        .iter()
        .filter_map(Json::as_object)
        .find(|c| c.get(&key("name")) == Some(&Json::String(Utf16::new(name))))
        .unwrap_or_else(|| panic!("no case {name}"));
    assert!(case.contains_key(&key("releasedClient")), "{name}");
    serde_json::from_str(&case[&key("expect")].to_text()).unwrap()
}

#[test]
fn a_higher_fence_wins_only_for_the_claim_fields() {
    let (record, ..) = run(&[
        upsert(1, 10, 1, |_| {}),
        upsert(2, 5, 2, |e| e["title"] = json!("t05")),
    ]);
    assert_eq!(record.unwrap()["title"], "t10");
    assert_eq!(
        cloud("fence-advance/upsert-older-stamp-wins")["state"]["envelope"]["title"],
        "t05"
    );
}

#[test]
fn a_stale_fence_still_applies_later_unfenced_fields() {
    let (record, ..) = run(&[
        upsert(1, 10, 1, |_| {}),
        upsert(2, 30, 0, |e| e["title"] = json!("t99")),
    ]);
    assert_eq!(record.unwrap()["title"], "t99");
    for name in [
        "fence-stale/upsert-refused-whole",
        "fence-stale/fence-absent-counts-as-zero",
    ] {
        assert_eq!(cloud(name)["reason"], "stale_fence");
    }
}

#[test]
fn equal_stamps_keep_the_local_value() {
    let (record, ..) = run(&[
        upsert(1, 10, 1, |_| {}),
        upsert(2, 10, 1, |e| e["title"] = json!("u10")),
    ]);
    assert_eq!(record.unwrap()["title"], "t10");
    assert_eq!(
        cloud("equal-stamp/larger-incoming-wins")["state"]["envelope"]["title"],
        "u10"
    );
}

#[test]
fn a_field_without_its_own_stamp_needs_a_strictly_later_row_stamp() {
    let (record, ..) = run(&[
        upsert(1, 10, 1, |_| {}),
        upsert(2, 10, 1, |e| e["headline"] = json!("Zzz")),
    ]);
    assert_eq!(record.unwrap()["headline"], "Working");
    assert_eq!(
        cloud("untracked/equal-row-stamp-larger-wins")["state"]["envelope"]["note"],
        "o10"
    );
    // A later row stamp wins even over a stamped field; the cloud skips an unstamped write to
    // a field it already tracks.
    let (record, ..) = run(&[
        upsert(1, 10, 1, |_| {}),
        upsert(2, 30, 1, |e| e["title"] = json!("t30")),
    ]);
    assert_eq!(record.unwrap()["title"], "t30");
    assert_eq!(
        cloud("untracked/tracked-column-not-retracked")["state"]["envelope"]["title"],
        "t10"
    );
}

#[test]
fn a_delete_at_a_higher_fence_takes_its_own_older_stamp_as_the_row_stamp() {
    let (_, hlc, fence, deleted) = run(&[upsert(1, 10, 1, |_| {}), delete(2, 5, 2)]);
    assert!(deleted);
    assert_eq!((hlc, fence), (s(5), 2));
    let state = &cloud("fence-advance/delete-older-stamp-clears-every-field")["state"];
    assert_eq!(state["deleted"], true);
    assert_ne!(state["hlc"].as_str().unwrap()[..13], s(5)[..13]);
}

#[test]
fn an_older_delete_at_the_same_fence_is_skipped_whole() {
    let (record, _, _, deleted) = run(&[
        upsert(1, 25, 1, |e| e["_col_hlcs"] = json!({"title": s(10)})),
        delete(2, 15, 1),
    ]);
    assert!(!deleted);
    assert_eq!(record.unwrap()["title"], "t10");
    let state = &cloud("delete-clock/older-delete-same-fence-clears-older-fields-only")["state"];
    assert!(state["envelope"].get("title").is_none());
}

#[test]
fn a_later_upsert_on_a_deleted_row_restores_every_field() {
    let (record, _, _, deleted) = run(&[
        upsert(1, 10, 1, |_| {}),
        delete(2, 20, 1),
        upsert(3, 30, 1, |e| {
            e["headline"] = json!("h15");
            e["_col_hlcs"] = json!({"headline": s(15)});
        }),
    ]);
    assert!(!deleted);
    assert_eq!(record.unwrap()["headline"], "h15");
    let state = &cloud("delete-clock/row-stamp-above-field-stamp-below")["state"];
    assert!(state["envelope"].get("status").is_none());
}

#[test]
fn a_null_value_removes_the_field() {
    let (record, ..) = run(&[
        upsert(1, 10, 1, |e| e["model"] = json!("m1")),
        upsert(2, 30, 1, |e| e["model"] = Value::Null),
    ]);
    assert!(record.unwrap().get("model").is_none());
    assert_eq!(
        cloud("values/null-is-stored")["state"]["envelope"]["title"],
        Value::Null
    );
}

#[test]
fn fields_starting_with_an_underscore_are_skipped() {
    let (record, ..) = run(&[
        upsert(1, 10, 1, |_| {}),
        upsert(2, 30, 1, |e| e["_private"] = json!(1)),
    ]);
    assert!(record.unwrap().get("_private").is_none());
    assert_eq!(
        cloud("names/underscore-and-empty-field-names-merge")["state"]["envelope"]["_private"],
        json!(1)
    );
}

fn forum_task(seq: i64, ms: u64, fence: i64, title: &str, status: &str) -> SyncChange {
    serde_json::from_value(json!({
        "serverSeq": seq, "namespace": "plugin:forum", "table": "tasks", "pk": "row-1",
        "op": "upsert", "hlc": s(ms), "fence": fence,
        "envelope": {"id": "row-1", "project": "p", "title": title, "status": status,
            "fence": fence, "updated_at_secs": 1},
    }))
    .unwrap()
}

fn run_forum(changes: &[SyncChange]) -> (String, String) {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    store.apply_remote_changes(changes, 1).unwrap();
    let guard = store.inner.lock().unwrap();
    let rows = guard
        .conn
        .query(
            "SELECT title, status FROM plugin_forum__tasks WHERE id='row-1'",
            &[],
        )
        .unwrap();
    let row = rows.first().unwrap();
    (row.get_string(0), row.get_string(1))
}

#[test]
fn a_forum_task_at_a_stale_fence_still_applies_its_later_title() {
    assert_eq!(
        run_forum(&[
            forum_task(1, 20, 2, "a", "open"),
            forum_task(2, 30, 1, "b", "done"),
        ]),
        ("b".into(), "open".into())
    );
    let cloud = cloud("forum/tasks-stale-fence-refused-whole");
    assert_eq!(cloud["reason"], "stale_fence");
    assert_eq!(cloud["state"]["envelope"]["title"], "a");
}

#[test]
fn a_forum_tie_compares_utf8_bytes() {
    assert_eq!(
        run_forum(&[
            forum_task(1, 10, 1, "a", "\u{FF61}"),
            forum_task(2, 10, 1, "a", "\u{1F600}"),
        ]),
        ("a".into(), "\u{1F600}".into())
    );
    assert_eq!(
        cloud("forum/equal-stamp-utf16-order")["state"]["envelope"]["status"],
        "\u{FF61}"
    );
}
