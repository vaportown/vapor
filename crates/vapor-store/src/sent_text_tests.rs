// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a session record carries off its host, and what a host keeps of its own records.
use super::*;
use crate::replication::{ReplicaTransport, exchange};
use crate::tests::sample_task;
use proptest::prelude::*;
use serde_json::json;
use vapor_proto::{AttentionKind, HostId, TaskAttention, TaskState};

const FIXTURE: &str = include_str!("../../vapor-proto/fixtures/task-envelope-blanked.json");

/// Marker text placed in every field that must not leave the host readable.
const MARKERS: &[&str] = &[
    "mark-prompt",
    "mark-cwd",
    "mark-project",
    "mark-title",
    "mark-headline",
    "mark-rex",
    "mark-window",
    "mark-block",
    "mark-question",
];

fn marked_task(id: &str, host: &str) -> TaskRecord {
    let mut task = sample_task(id, "mark-title", 10);
    task.prompt = "mark-prompt: fix the build".into();
    task.cwd = "/srv/mark-cwd".into();
    task.project = "mark-project".into();
    task.headline = "mark-headline".into();
    task.rex_session = "mark-rex".into();
    task.rex_window = Some("mark-window".into());
    task.rex_block = Some("mark-block".into());
    task.host_id = Some(HostId(host.into()));
    task
}

fn readable(body: &[u8]) -> Option<&'static str> {
    let text = String::from_utf8_lossy(body);
    MARKERS.iter().copied().find(|marker| text.contains(marker))
}

/// Captures push bodies and acknowledges them, as the relay would.
#[derive(Default)]
pub(crate) struct Capture {
    pub(crate) bodies: Mutex<Vec<Vec<u8>>>,
    calls: Mutex<Vec<String>>,
}

impl ReplicaTransport for Capture {
    fn call(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        _mime: &str,
    ) -> impl Future<Output = Result<Vec<u8>, String>> + Send {
        self.calls.lock().unwrap().push(format!("{method} {path}"));
        let reply = if method == "POST" && path == "/api/relay/v1/sync/push" {
            let request: vapor_proto::SyncPushRequest = serde_json::from_slice(&body).unwrap();
            let mut bodies = self.bodies.lock().unwrap();
            bodies.push(body);
            let ack = json!({"accepted": request.ops.len(), "serverSeq": bodies.len()});
            Ok(serde_json::to_vec(&ack).unwrap())
        } else {
            Err(format!("unexpected {method} {path}"))
        };
        std::future::ready(reply)
    }
}

pub(crate) fn push_all(db: &VaporStore, capture: &Capture) {
    let mut future = std::pin::pin!(exchange(capture, db, "device", false, true));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let std::task::Poll::Ready(page) = future.as_mut().poll(&mut context) else {
        panic!("the capture answers at once");
    };
    assert_eq!(page.unwrap().write_error, None);
    assert_eq!(db.outbox_len().unwrap(), 0);
}

fn change(seq: i64, task: &TaskRecord, hlc: HlcStamp, fence: i64, cols: &[&str]) -> SyncChange {
    let mut envelope = serde_json::to_value(task).unwrap();
    scrub::blank_task_envelope(&mut envelope);
    SyncChange {
        server_seq: seq,
        namespace: "core".into(),
        table: "core_tasks".into(),
        pk: task.id.clone(),
        op: "upsert".into(),
        hlc,
        fence,
        changed_cols: cols.iter().map(|c| (*c).to_owned()).collect(),
        col_hlcs: BTreeMap::new(),
        envelope,
        device_id: None,
    }
}

fn row_hlc(db: &VaporStore, id: &str) -> HlcStamp {
    let inner = db.inner.lock().unwrap();
    let rows = inner
        .conn
        .query(
            "SELECT hlc FROM core_tasks WHERE id=?1",
            &[SqlVal::from(id)],
        )
        .unwrap();
    HlcStamp(rows[0].get_string(0))
}

// spec[verify sync.compat.released-apps]
#[test]
fn released_task_record_decodes_blanked_envelope() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let required = |kind: &str| -> Vec<String> {
        serde_json::from_value(fixture["required"][kind].clone()).unwrap()
    };
    let db = VaporStore::open_in_memory("phone").unwrap();
    for (seq, case) in fixture["cases"].as_array().unwrap().iter().enumerate() {
        let mut sent = case["record"].clone();
        scrub::blank_task_envelope(&mut sent);
        assert_eq!(sent, case["sent"], "{}", case["name"]);
        for key in required("task") {
            assert!(sent.get(&key).is_some_and(|v| !v.is_null()), "{key}");
        }
        if let Some(attention) = sent.get("attention") {
            for key in required("attention") {
                assert!(attention.get(&key).is_some(), "attention {key}");
            }
        }
        let decoded: TaskRecord = serde_json::from_value(sent.clone()).unwrap();
        assert!(decoded.prompt.is_empty() && decoded.cwd.is_empty());

        // A device holding a readable copy takes the blanks through the merge.
        let mut held: TaskRecord = serde_json::from_value(case["record"].clone()).unwrap();
        held.updated_at_secs -= 1;
        let stamp = |ms| HlcStamp::format(ms, 0, "6b6c1d1c0f5e2a11");
        let mut first = change(2 * seq as i64 + 1, &held, stamp(1_000), 0, &[]);
        first.envelope = serde_json::to_value(&held).unwrap();
        let mut second = change(2 * seq as i64 + 2, &decoded, stamp(2_000), 0, &[]);
        second.envelope = sent;
        db.apply_remote_changes(&[first], 0).unwrap();
        db.apply_remote_changes(&[second], 0).unwrap();
        let merged = db.get_task(&decoded.id).unwrap().unwrap();
        assert_eq!(merged.prompt, "");
        assert_eq!(merged.title, decoded.title);
    }
}

// spec[verify sync.never.prompt]
#[test]
fn wire_capture_sends_no_prompt_folder_or_question() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let capture = Capture::default();

    // An outbox row queued by a build that sent the record readable.
    let old = marked_task("old", "mac-a");
    db.upsert_task(&old).unwrap();
    {
        let inner = db.inner.lock().unwrap();
        let readable = serde_json::to_string(&old).unwrap();
        inner
            .conn
            .execute(
                "UPDATE _vapor_outbox SET envelope_json=?1, changed_cols_json='[\"prompt\",\"cwd\"]'",
                &[SqlVal::from(readable)],
            )
            .unwrap();
    }
    push_all(&db, &capture);

    // Dispatch, rename, archive, and raise attention.
    let mut task = marked_task("new", "mac-a");
    db.upsert_task(&task).unwrap();
    push_all(&db, &capture);
    task.title = "mark-title renamed".into();
    task.title_pinned = false;
    db.upsert_task(&task).unwrap();
    push_all(&db, &capture);
    task.state = TaskState::Exited;
    db.upsert_task(&task).unwrap();
    task.attention = Some(TaskAttention {
        kind: AttentionKind::Question,
        message: "mark-question: which database?".into(),
        since_secs: 11,
    });
    task.state = TaskState::Waiting;
    db.upsert_task(&task).unwrap();
    push_all(&db, &capture);

    let bodies = capture.bodies.lock().unwrap();
    assert_eq!(bodies.len(), 4);
    for body in bodies.iter() {
        assert_eq!(readable(body), None);
        assert!(String::from_utf8_lossy(body).contains(scrub::UNKNOWN_HOST_TITLE));
    }
    // The host keeps its own record readable.
    assert_eq!(db.get_task("new").unwrap().unwrap(), task);
}

// spec[verify sync.never.prompt]
#[test]
fn task_writes_reuse_the_statement_and_release_bindings_after_commit_or_rollback() {
    use vapor_os::rusqlite::StatementStatus;

    for reject in [false, true] {
        let db = VaporStore::open_in_memory("host").unwrap();
        let first = marked_task("first", "host");
        db.upsert_task(&first).unwrap();
        let pending = db.pending_outbox_ops(8).unwrap();
        if reject {
            // Install the fault after the first write, so the cached statement must
            // account for the new trigger. FAIL leaves rollback to the transaction.
            db.inner
                .lock()
                .unwrap()
                .conn
                .exec_batch(
                    "CREATE TEMP TRIGGER reject_queue AFTER INSERT ON _vapor_outbox
                 BEGIN SELECT RAISE(FAIL,'rejected'); END;",
                )
                .unwrap();
        }
        let mut update = first.clone();
        update.prompt.push_str(" again");
        let result = db.upsert_task(&update);
        if reject {
            assert!(result.unwrap_err().contains("rejected"));
            assert_eq!(db.get_task("first").unwrap(), Some(first));
            assert_eq!(db.pending_outbox_ops(8).unwrap(), pending);
        } else {
            result.unwrap();
            assert_eq!(db.get_task("first").unwrap(), Some(update));
            let queued = db.pending_outbox_ops(8).unwrap();
            assert_eq!(queued.len(), 1);
            assert_eq!(readable(&serde_json::to_vec(&queued).unwrap()), None);
        }

        // A fresh statement has zero runs. The one returned to this connection
        // retains its program and releases every value bound by the writer.
        let inner = Arc::into_inner(db.inner).unwrap().into_inner().unwrap();
        let conn = inner.conn.into_companion_connection();
        let stmt = conn.prepare_cached(TASK_UPSERT).unwrap();
        assert!(stmt.get_status(StatementStatus::Run) >= 2);
        let sql = stmt.expanded_sql().unwrap();
        assert_eq!(sql.matches("NULL").count(), stmt.parameter_count());
        assert_eq!(readable(sql.as_bytes()), None);
    }
}

#[test]
fn queued_outbox_bytes_hold_no_session_text() {
    // What waits in the outbox is blanked when it is written, not only when it is sent.
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let mut task = marked_task("queued", "mac-a");
    task.attention = Some(TaskAttention {
        kind: AttentionKind::Question,
        message: "mark-question".into(),
        since_secs: 1,
    });
    db.upsert_task(&task).unwrap();
    let inner = db.inner.lock().unwrap();
    for sql in [
        "SELECT envelope_json FROM _vapor_outbox",
        "SELECT envelope_json FROM core_tasks",
    ] {
        let rows = inner.conn.query(sql, &[]).unwrap();
        assert_eq!(rows.len(), 1);
        let bytes = rows[0].get_string(0);
        assert_eq!(readable(bytes.as_bytes()), None, "{sql}: {bytes}");
        assert!(bytes.contains(scrub::UNKNOWN_HOST_TITLE));
    }
}

#[test]
fn outbox_written_by_older_build_is_blanked_at_send() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let old = marked_task("old", "mac-a");
    db.upsert_task(&old).unwrap();
    {
        let inner = db.inner.lock().unwrap();
        inner
            .conn
            .execute(
                "UPDATE _vapor_outbox SET envelope_json=?1, changed_cols_json='[\"prompt\",\"title\"]'",
                &[SqlVal::from(serde_json::to_string(&old).unwrap())],
            )
            .unwrap();
    }
    let op = db.pending_outbox_ops(1).unwrap().remove(0);
    assert_eq!(op.envelope["prompt"], "");
    assert_eq!(op.envelope["title"], scrub::UNKNOWN_HOST_TITLE);
    assert_eq!(op.changed_cols["prompt"], "");
    assert_eq!(op.changed_cols["title"], scrub::UNKNOWN_HOST_TITLE);
    assert_eq!(readable(&serde_json::to_vec(&op).unwrap()), None);
}

#[test]
fn foreign_record_written_here_sends_no_readable_copy() {
    // A readable copy of another host's session, pulled before this change or from a
    // host on an older build, then renamed and archived on this device.
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let mut foreign = marked_task("foreign", "mac-b");
    let stamp = HlcStamp::format(1_000, 0, &hlc::normalize_device_hex16("mac-b"));
    let mut copy = change(1, &foreign, stamp, 0, &[]);
    copy.envelope = serde_json::to_value(&foreign).unwrap();
    db.apply_remote_changes(&[copy], 0).unwrap();
    assert_eq!(
        db.get_task("foreign").unwrap().unwrap().prompt,
        foreign.prompt
    );
    assert_eq!(db.outbox_len().unwrap(), 0);
    foreign.title = "mark-title again".into();
    foreign.state = TaskState::Exited;
    db.upsert_task(&foreign).unwrap();
    let capture = Capture::default();
    push_all(&db, &capture);
    let bodies = capture.bodies.lock().unwrap();
    assert_eq!(readable(&bodies[0]), None);
    let sent: vapor_proto::SyncPushRequest = serde_json::from_slice(&bodies[0]).unwrap();
    assert_eq!(sent.ops[0].envelope["title"], scrub::UNKNOWN_HOST_TITLE);
    assert_eq!(sent.ops[0].envelope["state"], "exited");
}

#[test]
fn large_prompt_blob_is_never_uploaded() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let mut task = marked_task("large", "mac-a");
    task.prompt = format!("mark-prompt {}", "long ".repeat(4_000));
    db.upsert_task(&task).unwrap();
    // A build that sent the prompt kept its blob and a readable outbox row.
    let raw = serde_json::to_vec(&task.prompt).unwrap();
    assert!(raw.len() > 8192);
    db.put_blob("application/json", &raw, 1).unwrap();
    {
        let inner = db.inner.lock().unwrap();
        inner
            .conn
            .execute(
                "UPDATE _vapor_outbox SET envelope_json=?1",
                &[SqlVal::from(serde_json::to_string(&task).unwrap())],
            )
            .unwrap();
    }
    let capture = Capture::default();
    push_all(&db, &capture);
    task.headline = "next".into();
    db.upsert_task(&task).unwrap();
    push_all(&db, &capture);
    let calls = capture.calls.lock().unwrap();
    assert_eq!(*calls, ["POST /api/relay/v1/sync/push"; 2]);
    for body in capture.bodies.lock().unwrap().iter() {
        assert_eq!(readable(body), None);
        assert!(!String::from_utf8_lossy(body).contains("_vapor_blob"));
    }
}

#[test]
fn unpinned_title_is_sent_as_session_on_another_computer() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    db.upsert_task(&marked_task("t", "mac-a")).unwrap();
    let mut pinned = marked_task("p", "mac-a");
    pinned.title = "Typed".into();
    pinned.title_pinned = true;
    db.upsert_task(&pinned).unwrap();
    let ops = db.pending_outbox_ops(2).unwrap();
    assert_eq!(ops[0].envelope["title"], "Session on another computer");
    assert_eq!(ops[1].envelope["title"], "Typed");
}

// spec[verify sync.own-record.kept]
#[test]
fn own_record_ignores_relay_blank_at_any_stamp() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let mut owned = marked_task("owned", "mac-a");
    owned.attention = Some(TaskAttention {
        kind: AttentionKind::Question,
        message: "mark-question".into(),
        since_secs: 1,
    });
    let mut legacy = marked_task("legacy", "mac-a");
    legacy.host_id = None;
    db.upsert_task(&owned).unwrap();
    db.upsert_task(&legacy).unwrap();
    let other = hlc::normalize_device_hex16("mac-b");
    let mut seq = 0;
    for local in [&owned, &legacy] {
        let equal = row_hlc(&db, &local.id);
        let higher = HlcStamp::format(9_000_000_000_000, 0, &other);
        let stamps = [
            (HlcStamp::format(1, 0, &other), 0),
            (equal.clone(), 0),
            (higher.clone(), 0),
            (higher, 99),
        ];
        for (stamp, fence) in stamps {
            for cols in [
                &[][..],
                &[
                    "prompt",
                    "cwd",
                    "project",
                    "title",
                    "rex_session",
                    "rex_window",
                    "rex_block",
                    "headline",
                    "attention",
                ][..],
            ] {
                // A blank, and a changed value, from another device.
                let mut changed = local.clone();
                changed.prompt = "another prompt".into();
                changed.cwd = "/srv/elsewhere".into();
                changed.title = "another title".into();
                changed.headline = "another headline".into();
                changed.attention = None;
                for (incoming, blank) in [(local, true), (&changed, true), (&changed, false)] {
                    seq += 1;
                    let mut ch = change(seq, incoming, stamp.clone(), fence, cols);
                    if !blank {
                        ch.envelope = serde_json::to_value(incoming).unwrap();
                    }
                    db.apply_remote_changes(&[ch], 0).unwrap();
                    let kept = db.get_task(&local.id).unwrap().unwrap();
                    assert_eq!(
                        (&kept.prompt, &kept.cwd, &kept.project, &kept.title),
                        (&local.prompt, &local.cwd, &local.project, &local.title)
                    );
                    assert_eq!(
                        (&kept.rex_session, &kept.rex_window, &kept.rex_block),
                        (&local.rex_session, &local.rex_window, &local.rex_block)
                    );
                    assert_eq!(
                        (&kept.headline, &kept.attention),
                        (&local.headline, &local.attention)
                    );
                }
            }
        }
    }
    // The rest of the merge still applies to an own record.
    let mut done = owned.clone();
    done.state = TaskState::Exited;
    seq += 1;
    let later = HlcStamp::format(9_100_000_000_000, 0, &other);
    db.apply_remote_changes(&[change(seq, &done, later, 99, &["state", "prompt"])], 0)
        .unwrap();
    let kept = db.get_task("owned").unwrap().unwrap();
    assert_eq!((kept.state, kept.prompt), (TaskState::Exited, owned.prompt));
}

#[test]
fn foreign_record_takes_blanks() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let other = hlc::normalize_device_hex16("mac-b");
    let mut foreign = marked_task("foreign", "mac-b");
    let mut legacy = marked_task("legacy-b", "mac-b");
    legacy.host_id = None;
    let mut seq = 0;
    for task in [&mut foreign, &mut legacy] {
        task.title_pinned = false;
        let readable_copy = {
            seq += 1;
            let mut ch = change(seq, task, HlcStamp::format(1_000, 0, &other), 0, &[]);
            ch.envelope = serde_json::to_value(&*task).unwrap();
            ch
        };
        seq += 1;
        let blanks = change(seq, task, HlcStamp::format(2_000, 0, &other), 0, &[]);
        db.apply_remote_changes(&[readable_copy, blanks], 0)
            .unwrap();
        let held = db.get_task(&task.id).unwrap().unwrap();
        assert_eq!(held.prompt, "");
        assert_eq!(held.cwd, "");
        assert_eq!(held.project, "");
        assert_eq!(held.rex_session, "");
        assert_eq!((held.rex_window, held.rex_block), (None, None));
        assert_eq!(held.title, scrub::UNKNOWN_HOST_TITLE);
        assert_eq!(held.headline, "");
    }
}

/// What another device sends for `task` after writing it there, as the relay delivers it.
fn written_elsewhere(other: &VaporStore, task: &TaskRecord, seq: i64) -> SyncChange {
    other.upsert_task(task).unwrap();
    let op = other.pending_outbox_ops(1).unwrap().remove(0);
    other.ack_pushed_ops(op.local_seq).unwrap();
    let mut envelope = op.envelope;
    let col_hlcs = serde_json::from_value(envelope["_col_hlcs"].take()).unwrap();
    SyncChange {
        server_seq: seq,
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
}

#[test]
fn own_headline_and_question_survive_a_resume_settled_elsewhere() {
    // A legacy record (no host id) of this host. Another device that resumed it settles
    // it there, writing headline, state, and attention at newer stamps.
    let host = VaporStore::open_in_memory("mac-a").unwrap();
    let elsewhere = VaporStore::open_in_memory("mac-b").unwrap();
    let mut task = marked_task("legacy", "mac-a");
    task.host_id = None;
    task.state = TaskState::Waiting;
    task.attention = Some(TaskAttention {
        kind: AttentionKind::Question,
        message: "mark-question".into(),
        since_secs: 1,
    });
    host.upsert_task(&task).unwrap();
    let first = host.pending_outbox_ops(1).unwrap().remove(0);
    let mut seq = 1;
    elsewhere
        .apply_remote_changes(
            &[SyncChange {
                server_seq: seq,
                namespace: first.namespace,
                table: first.table,
                pk: first.pk,
                op: first.op,
                hlc: first.hlc,
                fence: first.fence,
                changed_cols: vec![],
                col_hlcs: serde_json::from_value(first.envelope["_col_hlcs"].clone()).unwrap(),
                envelope: first.envelope,
                device_id: None,
            }],
            0,
        )
        .unwrap();
    let mut settled = elsewhere.get_task("legacy").unwrap().unwrap();
    settled.headline = "Resumed as another session".into();
    settled.state = TaskState::Exited;
    settled.attention = None;
    settled.updated_at_secs += 1;
    seq += 1;
    let change = written_elsewhere(&elsewhere, &settled, seq);
    host.apply_remote_changes(&[change], 0).unwrap();
    let kept = host.get_task("legacy").unwrap().unwrap();
    assert_eq!(kept.state, TaskState::Exited);
    assert_eq!(
        (kept.headline, kept.attention),
        (task.headline, task.attention)
    );
}

#[test]
fn own_title_ignores_the_neutral_title_even_pinned() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let owned = marked_task("owned", "mac-a");
    db.upsert_task(&owned).unwrap();
    let other = hlc::normalize_device_hex16("mac-b");
    let mut pinned = owned.clone();
    pinned.title = scrub::UNKNOWN_HOST_TITLE.into();
    pinned.title_pinned = true;
    for (seq, cols) in [(1, &[][..]), (2, &["title", "title_pinned"][..])] {
        let stamp = HlcStamp::format(9_000_000_000_000 + seq as u64, 0, &other);
        db.apply_remote_changes(&[change(seq, &pinned, stamp, 0, cols)], 0)
            .unwrap();
        let kept = db.get_task("owned").unwrap().unwrap();
        assert_eq!(
            (kept.title.as_str(), kept.title_pinned),
            ("mark-title", false)
        );
    }
    // A title a person pinned elsewhere is taken.
    pinned.title = "Typed elsewhere".into();
    let stamp = HlcStamp::format(9_100_000_000_000, 0, &other);
    db.apply_remote_changes(&[change(3, &pinned, stamp, 0, &[])], 0)
        .unwrap();
    let kept = db.get_task("owned").unwrap().unwrap();
    assert_eq!(
        (kept.title.as_str(), kept.title_pinned),
        ("Typed elsewhere", true)
    );
}

#[test]
fn unpin_on_another_device_reaches_the_owning_host() {
    let host = VaporStore::open_in_memory("mac-a").unwrap();
    let elsewhere = VaporStore::open_in_memory("mac-b").unwrap();
    let task = marked_task("owned", "mac-a");
    host.upsert_task(&task).unwrap();
    let first = host.pending_outbox_ops(1).unwrap().remove(0);
    let col_hlcs = serde_json::from_value(first.envelope["_col_hlcs"].clone()).unwrap();
    elsewhere
        .apply_remote_changes(
            &[SyncChange {
                server_seq: 1,
                namespace: first.namespace,
                table: first.table,
                pk: first.pk,
                op: first.op,
                hlc: first.hlc,
                fence: first.fence,
                changed_cols: vec![],
                col_hlcs,
                envelope: first.envelope,
                device_id: None,
            }],
            0,
        )
        .unwrap();
    let pin_unpin = |copy: &mut TaskRecord, typed: Option<&str>, seq: i64| {
        // Pin on the other device, as it shows the record or with a typed title, then unpin.
        if let Some(title) = typed {
            copy.title = title.into();
        }
        copy.title_pinned = true;
        copy.updated_at_secs += 1;
        host.apply_remote_changes(&[written_elsewhere(&elsewhere, copy, seq)], 0)
            .unwrap();
        let pinned = host.get_task("owned").unwrap().unwrap();
        copy.title_pinned = false;
        copy.updated_at_secs += 1;
        host.apply_remote_changes(&[written_elsewhere(&elsewhere, copy, seq + 1)], 0)
            .unwrap();
        (pinned, host.get_task("owned").unwrap().unwrap())
    };
    let mut copy = elsewhere.get_task("owned").unwrap().unwrap();
    assert_eq!(copy.title, scrub::UNKNOWN_HOST_TITLE);
    // Pinning the neutral title changes nothing on the host; the unpin keeps its own title.
    let (pinned, unpinned) = pin_unpin(&mut copy, None, 2);
    assert_eq!(
        (pinned.title.as_str(), pinned.title_pinned),
        ("mark-title", false)
    );
    assert_eq!(
        (unpinned.title.as_str(), unpinned.title_pinned),
        ("mark-title", false)
    );
    // A typed pin is taken, and so is the unpin that follows: automatic naming resumes.
    let (pinned, unpinned) = pin_unpin(&mut copy, Some("Typed on B"), 4);
    assert_eq!(
        (pinned.title.as_str(), pinned.title_pinned),
        ("Typed on B", true)
    );
    assert_eq!(
        (unpinned.title.as_str(), unpinned.title_pinned),
        ("Typed on B", false)
    );
}

#[test]
fn deleted_own_record_written_again_elsewhere_keeps_its_text() {
    let db = VaporStore::open_in_memory("mac-a").unwrap();
    let other = hlc::normalize_device_hex16("mac-b");
    let mut owned = marked_task("owned", "mac-a");
    owned.attention = Some(TaskAttention {
        kind: AttentionKind::Question,
        message: "mark-question".into(),
        since_secs: 1,
    });
    let mut legacy = marked_task("legacy", "mac-a");
    legacy.host_id = None;
    for (seq, task) in [(1, &owned), (2, &legacy)] {
        db.upsert_task(task).unwrap();
        db.remove_task(&task.id, 20).unwrap();
        let mut revived = task.clone();
        revived.state = TaskState::Exited;
        // Later than the removal, which follows the clock past each applied stamp.
        let stamp = HlcStamp::format(9_000_000_000_000 + seq as u64 * 10_000_000_000, 0, &other);
        db.apply_remote_changes(&[change(seq, &revived, stamp, 0, &[])], 0)
            .unwrap();
        let back = db.get_task(&task.id).unwrap().unwrap();
        assert_eq!(back, revived);
    }
    // The revived legacy row stays this host's.
    let stamp = HlcStamp::format(9_100_000_000_000, 0, &other);
    db.apply_remote_changes(&[change(3, &legacy, stamp, 0, &[])], 0)
        .unwrap();
    assert_eq!(
        db.get_task("legacy").unwrap().unwrap().prompt,
        legacy.prompt
    );
}

fn any_task() -> impl Strategy<Value = TaskRecord> {
    let text = || ".{0,24}";
    (
        (text(), text(), text(), text(), text(), text()),
        (
            proptest::option::of(text()),
            proptest::option::of(text()),
            proptest::option::of(text()),
            any::<bool>(),
        ),
    )
        .prop_map(
            |((prompt, title, cwd, project, rex, headline), (window, block, question, pinned))| {
                let mut task = sample_task("t", &title, 1);
                (task.prompt, task.cwd, task.project) = (prompt, cwd, project);
                (task.rex_session, task.headline) = (rex, headline);
                (task.rex_window, task.rex_block, task.title_pinned) = (window, block, pinned);
                task.attention = question.map(|message| TaskAttention {
                    kind: AttentionKind::Question,
                    message,
                    since_secs: 1,
                });
                task
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    #[test]
    fn sent_envelope_keeps_every_required_key_and_blanks_text(task in any_task()) {
        let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
        let mut scrubbed = serde_json::to_value(&task).unwrap();
        scrub_secrets(&mut scrubbed);
        let mut sent = scrubbed.clone();
        scrub::blank_task_envelope(&mut sent);
        for key in fixture["required"]["task"].as_array().unwrap() {
            prop_assert!(sent.get(key.as_str().unwrap()).is_some_and(|v| !v.is_null()));
        }
        for key in scrub::UNSENT_TASK_TEXT {
            prop_assert_eq!(&sent[*key], "");
        }
        prop_assert!(sent["rex_window"].is_null() && sent["rex_block"].is_null());
        if task.attention.is_some() {
            prop_assert_eq!(&sent["attention"]["message"], "");
        }
        let title = if task.title_pinned {
            scrubbed["title"].clone()
        } else {
            json!(scrub::UNKNOWN_HOST_TITLE)
        };
        prop_assert_eq!(&sent["title"], &title);
        let decoded: TaskRecord = serde_json::from_value(sent).unwrap();
        prop_assert_eq!(decoded.state, task.state);
    }
}
