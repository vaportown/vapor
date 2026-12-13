// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::{
    SqlVal, SyncChange, SyncOp, VaporStore, scrub_text_secrets,
    sent_text_tests::{Capture, push_all},
    tests::sample_task,
};
use serde_json::json;
use vapor_proto::{HostId, RESUME_FACET, SyncPushRequest, TaskState};

const ID: &str = "task-1800000000-1";
const MAX: &str = "task-1800000000-18446744073709551615";
const ZERO: &str = "task-1800000000-0";
const RESUMED: &str = "task-1800000000-1-resume-1800000001";

fn change(mut op: SyncOp) -> SyncChange {
    let clocks = op
        .envelope
        .as_object_mut()
        .unwrap()
        .remove("_col_hlcs")
        .unwrap();
    SyncChange {
        server_seq: op.local_seq,
        namespace: op.namespace,
        table: op.table,
        pk: op.pk,
        op: op.op,
        hlc: op.hlc,
        fence: op.fence,
        changed_cols: op.changed_cols.into_keys().collect(),
        col_hlcs: serde_json::from_value(clocks).unwrap(),
        envelope: op.envelope,
        device_id: None,
    }
}

// spec[verify sync.compat.released-apps+2]
// spec[verify sync.never.prompt]
#[test]
fn a_replica_can_apply_each_launch_and_its_resume_under_the_original_keys() {
    let host = VaporStore::open_in_memory("host-a").unwrap();
    let peer = VaporStore::open_in_memory("host-b").unwrap();
    let again = "task-1800000000-1-resume-1800000002";
    let cases = [
        (ID, None),
        (MAX, None),
        (ZERO, None),
        (RESUMED, Some(ID)),
        (again, Some(RESUMED)),
    ];
    for (id, from) in cases {
        let mut task = sample_task(id, ID, 10);
        task.host_id = Some(HostId("host-a".into()));
        task.state = TaskState::Launching;
        if let Some(from) = from {
            task.facets
                .insert(RESUME_FACET.into(), json!({"from":from}));
            host.upsert_task(&task).unwrap();
        } else {
            host.create_local_session_task("host-a", &task).unwrap();
        }
    }
    let mismatches = host
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            "SELECT id FROM core_tasks WHERE json_extract(envelope_json, '$.id') IS NOT id
             UNION ALL SELECT pk FROM _vapor_outbox WHERE table_name='core_tasks'
             AND json_extract(envelope_json, '$.id') IS NOT pk",
            &[],
        )
        .unwrap();
    assert!(mismatches.is_empty());
    let capture = Capture::default();
    push_all(&host, &capture);
    let bodies = capture.bodies.lock().unwrap();
    assert_eq!(bodies.len(), 1);
    let SyncPushRequest { ops, .. } = serde_json::from_slice(&bodies[0]).unwrap();
    assert_eq!(ops.len(), cases.len());
    let masked = scrub_text_secrets(ID).0;
    assert_ne!(masked, ID);
    for op in &ops {
        assert_eq!(op.envelope["id"], op.pk);
        assert_eq!(op.changed_cols["id"], op.pk);
        // The same bytes are an identifier in the key and private text in the title.
        assert_eq!(op.envelope["title"], super::scrub::UNKNOWN_HOST_TITLE);
        assert_eq!(op.changed_cols["title"], super::scrub::UNKNOWN_HOST_TITLE);
        assert_eq!(op.envelope["title_pinned"], false);
        assert_eq!(op.envelope["prompt"], "");
    }
    let changes: Vec<_> = ops.into_iter().map(change).collect();
    peer.apply_remote_changes(&changes, 10_000).unwrap();
    for (id, from) in cases {
        let task = peer.get_task(id).unwrap().unwrap();
        assert_eq!(task.id, id);
        if let Some(from) = from {
            assert_eq!(task.facets[RESUME_FACET]["from"], from);
        }
    }
}

fn replace_queued_id(db: &VaporStore, pk: &str, value: &str) {
    let inner = db.inner.lock().unwrap();
    inner
        .conn
        .execute(
            "UPDATE _vapor_outbox SET envelope_json=json_set(envelope_json,'$.id',?2,
                '$.title','Private title from an older client','$.title_pinned',json('true'))
             WHERE table_name='core_tasks' AND pk=?1",
            &[SqlVal::from(pk), SqlVal::from(value)],
        )
        .unwrap();
}

// spec[verify sync.compat.released-apps+2]
#[test]
fn an_older_queued_record_recovers_only_its_own_masked_id() {
    let db = VaporStore::open_in_memory("host-a").unwrap();
    for id in [ID, MAX, ZERO, RESUMED] {
        let mut task = sample_task(id, "work", 10);
        if id == RESUMED {
            task.facets.insert(
                RESUME_FACET.into(),
                json!({"from":scrub_text_secrets(ID).0}),
            );
        }
        db.upsert_task(&task).unwrap();
        replace_queued_id(&db, id, &scrub_text_secrets(id).0);
    }
    let ops = db.pending_outbox_ops(8).unwrap();
    assert_eq!(ops.len(), 4);
    for op in ops {
        assert_eq!(op.envelope["id"], op.pk);
        assert_eq!(op.changed_cols["id"], op.pk);
        assert_eq!(op.envelope["title"], super::scrub::UNKNOWN_HOST_TITLE);
        assert_eq!(op.envelope["title_pinned"], false);
        assert_eq!(op.changed_cols["title"], super::scrub::UNKNOWN_HOST_TITLE);
        if op.pk == RESUMED {
            assert_eq!(
                op.envelope["facets"][RESUME_FACET]["from"],
                scrub_text_secrets(ID).0
            );
        }
    }
    replace_queued_id(&db, ID, MAX);
    let op = db
        .pending_outbox_ops(8)
        .unwrap()
        .into_iter()
        .find(|op| op.pk == ID)
        .unwrap();
    assert_eq!(op.envelope["id"], scrub_text_secrets(MAX).0);
    let peer = VaporStore::open_in_memory("host-b").unwrap();
    assert!(peer.apply_remote_changes(&[change(op)], 10_000).is_err());
}

#[test]
fn noncanonical_ids_and_unrelated_resume_text_keep_the_normal_scrub() {
    let db = VaporStore::open_in_memory("host-a").unwrap();
    for id in [
        "task-1800000000-01",
        "task-01800000000-1",
        "task-1800000000-18446744073709551616",
        "task-1800000000-1-extra",
        "task-1800000000-1-resume-01",
        "task-1800000000-1-resume-18446744073709551616",
        "task-1800000000-1-resume-2-resume-3",
        "task-1800000000-1-resume-",
        "task-1800000000-name",
    ] {
        db.upsert_task(&sample_task(id, "work", 10)).unwrap();
    }
    let mut task = sample_task(RESUMED, "work", 10);
    task.facets
        .insert(RESUME_FACET.into(), json!({"from":MAX,"note":ID}));
    db.upsert_task(&task).unwrap();
    let ops = db.pending_outbox_ops(16).unwrap();
    assert_eq!(ops.len(), 10);
    for op in ops {
        if op.pk == RESUMED {
            let facet = &op.envelope["facets"][RESUME_FACET];
            assert_eq!(facet["from"], scrub_text_secrets(MAX).0);
            assert_eq!(facet["note"], scrub_text_secrets(ID).0);
        } else {
            let masked = scrub_text_secrets(&op.pk).0;
            assert_ne!(masked, op.pk);
            assert_eq!(op.envelope["id"], masked);
        }
    }
}
