// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A recorded sequence of local writes, pushes, and pulls, and a text dump of everything a
//! sync peer or the person can observe after each step: the ops a push would send, the
//! replicated rows, the parked rows, the clock, the watermark, and each step's report or
//! error. `released-replay.txt` holds the dump the released code produced for it, with one
//! change to the pushed session records. The prompt, folder, project, headline, and terminal
//! session names are empty. Each title is neutral with an inactive pin flag
//! (`scrub::blank_task_envelope`). Every replicated row and report is as released. To regenerate it, run this module's `replay` with
//! `apply_remote_changes` as the pull step and write the returned text to that file.
use crate::tests::sample_task;
use crate::{ApplySyncReport, VaporStore};
use serde_json::json;
use vapor_proto::SyncChange;

const T: u64 = 1_765_000_000_000;
const REMOTE: &str = "000000000000000b";

pub(crate) type Apply<'a> =
    &'a dyn Fn(&VaporStore, &[SyncChange], u64) -> Result<ApplySyncReport, String>;

fn stamp(ms: u64, counter: u16) -> String {
    format!("{ms:013}{counter:04}-{REMOTE}")
}

fn task(id: &str, title: &str, updated_at: u64) -> vapor_proto::TaskRecord {
    let mut task = sample_task(id, title, updated_at);
    task.cwd = "/work/demo".into();
    task
}

fn task_change(seq: i64, id: &str, title: &str, hlc: &str, fence: i64) -> SyncChange {
    let mut task = task(id, title, 20);
    task.prompt = format!("remote {title}");
    serde_json::from_value(json!({
        "serverSeq": seq, "namespace": "core", "table": "core_tasks", "pk": id,
        "op": "upsert", "hlc": hlc, "fence": fence,
        "envelope": serde_json::to_value(task).unwrap(),
    }))
    .unwrap()
}

fn delete_change(seq: i64, id: &str, hlc: &str, fence: i64) -> SyncChange {
    serde_json::from_value(json!({
        "serverSeq": seq, "namespace": "core", "table": "core_tasks", "pk": id,
        "op": "delete", "hlc": hlc, "fence": fence, "envelope": {},
    }))
    .unwrap()
}

fn dump(store: &VaporStore, out: &mut String, step: &str, result: &str) {
    out.push_str(&format!("## {step}\nresult: {result}\n"));
    let pending = store.pending_outbox_ops(40).unwrap();
    out.push_str(&format!(
        "push: {}\n",
        serde_json::to_string(&pending).unwrap()
    ));
    if let Some(last) = pending.last() {
        store.ack_pushed_ops(last.local_seq).unwrap();
    }
    let guard = store.inner.lock().unwrap();
    for (label, sql) in [
        (
            "task",
            "SELECT id || ' ' || record_json || ' ' || field_hlcs_json || ' ' || hlc || ' fence=' || fence || ' deleted=' || deleted FROM core_tasks ORDER BY id",
        ),
        (
            "parked",
            "SELECT namespace || ' ' || table_name || ' ' || pk || ' seq=' || server_seq || ' ' || hlc || ' fence=' || fence || ' ' || op || ' ' || envelope_json || ' ' || col_hlcs FROM _vapor_sync_envelopes ORDER BY namespace, table_name, pk",
        ),
        (
            "forum",
            "SELECT id || ' ' || title || ' ' || status || ' ' || hlc || ' ' || envelope_json FROM plugin_forum__threads ORDER BY id",
        ),
        (
            "forum-field",
            "SELECT table_name || ' ' || pk || ' ' || field || ' ' || value_json || ' ' || stamp FROM _vapor_forum_fields ORDER BY table_name, pk, field",
        ),
        (
            "meta",
            "SELECT key || '=' || value FROM _vapor_meta WHERE key IN ('clock','sync_watermark_seq') ORDER BY key",
        ),
    ] {
        for row in guard.conn.query(sql, &[]).unwrap() {
            out.push_str(&format!("{label}: {}\n", row.get_string(0)));
        }
    }
}

fn show<T: serde::Serialize>(result: &Result<T, String>) -> String {
    match result {
        Ok(value) => serde_json::to_string(value).unwrap(),
        Err(error) => format!("error {error}"),
    }
}

/// Runs the sequence with `apply` as the pull step and returns the dump.
pub(crate) fn replay(apply: Apply<'_>) -> String {
    let store = VaporStore::open_in_memory("host-a").unwrap();
    let mut out = String::new();

    let local = store.upsert_task_fenced(&task("t1", "first", 10), 0, T);
    dump(&store, &mut out, "local write t1", &show(&local));
    let local = local.unwrap();

    // A new row, an equal stamp with another title, a higher fence with an older stamp, an
    // unknown table, and a stamp one hour ahead.
    let page = [
        task_change(1, "t2", "second", &stamp(T + 500, 0), 0),
        task_change(2, "t1", "remote equal", &local.0, 0),
        task_change(3, "t2", "fenced older", &stamp(T + 100, 0), 1),
        serde_json::from_value(json!({
            "serverSeq": 4, "namespace": "plugin:notes", "table": "notes", "pk": "n1",
            "op": "upsert", "hlc": stamp(T + 600, 0), "fence": 0, "envelope": {"body": "hi"},
            "colHlcs": {"body": stamp(T + 600, 0)},
        }))
        .unwrap(),
        task_change(5, "t3", "far ahead", &stamp(T + 3_600_000, 7), 0),
    ];
    dump(
        &store,
        &mut out,
        "pull 1-5",
        &show(&apply(&store, &page, T + 1_000)),
    );

    let local = store.upsert_task_fenced(&task("t1", "after far", 11), 0, T + 2_000);
    dump(
        &store,
        &mut out,
        "local write after far stamp",
        &show(&local),
    );

    // A delete at the higher fence, a later write at a stale fence, and a replayed sequence.
    let page = [
        delete_change(6, "t2", &stamp(T + 2_500, 0), 1),
        task_change(7, "t2", "stale fence", &stamp(T + 2_600, 0), 0),
        task_change(3, "t2", "replayed", &stamp(T + 100, 0), 1),
    ];
    dump(
        &store,
        &mut out,
        "pull 6-7",
        &show(&apply(&store, &page, T + 3_000)),
    );

    // A Forum thread, and a delete of the parked row.
    let page = [
        serde_json::from_value(json!({
            "serverSeq": 8, "namespace": "plugin:forum", "table": "threads", "pk": "th1",
            "op": "upsert", "hlc": stamp(T + 3_500, 0), "fence": 0,
            "envelope": {"id": "th1", "project": "demo", "title": "a thread", "status": "open",
                "created_by": "agent", "created_at_secs": 1, "updated_at_secs": 2},
            "colHlcs": {"title": stamp(T + 3_400, 0)},
        }))
        .unwrap(),
        serde_json::from_value(json!({
            "serverSeq": 9, "namespace": "plugin:notes", "table": "notes", "pk": "n1",
            "op": "delete", "hlc": stamp(T + 3_600, 0), "fence": 0, "envelope": {},
        }))
        .unwrap(),
    ];
    dump(
        &store,
        &mut out,
        "pull 8-9",
        &show(&apply(&store, &page, T + 3_700)),
    );

    // A stamp at the packed maximum.
    let page = [task_change(
        10,
        "t4",
        "at maximum",
        &stamp(9_999_999_999_999, 9_999),
        0,
    )];
    dump(
        &store,
        &mut out,
        "pull 10",
        &show(&apply(&store, &page, T + 4_000)),
    );

    let local = store.upsert_task_fenced(&task("t1", "after maximum", 12), 0, T + 5_000);
    dump(&store, &mut out, "local write after maximum", &show(&local));

    let page = [task_change(
        11,
        "t5",
        "after maximum",
        &stamp(T + 5_500, 0),
        0,
    )];
    dump(
        &store,
        &mut out,
        "pull 11",
        &show(&apply(&store, &page, T + 6_000)),
    );
    out
}
