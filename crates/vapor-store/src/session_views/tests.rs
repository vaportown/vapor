// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use vapor_proto::{HostId, SyncChange};

const HOST: &str = "host-for-test";
const PROJECT: &str = "vapor";
fn grant(db: &VaporStore) -> SessionViewProfile {
    db.create_session_view(&CreateSessionView {
        host_id: HOST.into(),
        project: PROJECT.into(),
        instance_id: "sessions".into(),
    })
    .unwrap()
    .unwrap()
}
fn task(id: &str, n: u64) -> TaskRecord {
    let mut t = crate::tests::sample_task(id, "private source title", n);
    t.host_id = Some(HostId(HOST.into()));
    t.state = TaskState::Launching;
    t
}
fn prepare(
    db: &VaporStore,
    g: &SessionViewProfile,
    id: &str,
    mode: SessionViewMode,
) -> Option<PreparedSessionView> {
    db.prepare_session_view(
        &PrepareSessionView {
            host_id: HOST.into(),
            grant_id: g.grant_id.clone(),
            task_id: id.into(),
            mode,
            name: Some("Reviewed".into()),
            project_label: None,
        },
        &|_| Ok(true),
    )
    .unwrap()
}
fn admit(db: &VaporStore, g: &SessionViewProfile, p: &PreparedSessionView) -> bool {
    db.admit_session_view(
        &AdmitSessionView {
            host_id: HOST.into(),
            grant_id: g.grant_id.clone(),
            receipt: p.receipt.clone(),
        },
        &|_| Ok(true),
    )
    .unwrap()
}
fn read(
    db: &VaporStore,
    g: &SessionViewProfile,
    offset: u16,
    cursor: Option<String>,
) -> SessionViewResult {
    db.read_session_view(
        &SessionViewRequest {
            locate: None,
            query: SessionViewQuery::SessionsList,
            host_id: HOST.into(),
            grant_id: g.grant_id.clone(),
            offset,
            cursor,
        },
        &g.credential,
        &|_| Ok(true),
    )
    .unwrap()
}
fn rows(r: SessionViewResult) -> (String, Vec<SessionViewRow>, bool) {
    let SessionViewResult::Snapshot {
        cursor,
        rows,
        reset,
        ..
    } = r
    else {
        panic!("expected active reader")
    };
    (cursor, rows, reset)
}

#[test]
fn binds_review_and_row_lifetime_through_reorder_saved_source_and_revival() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let g = grant(&db);
    let mut first = task("one", 10);
    let next = task("two", 20);
    db.create_local_session_task(HOST, &first).unwrap();
    db.create_local_session_task(HOST, &next).unwrap();
    assert!(db.create_local_session_task(HOST, &next).is_err());
    let a = prepare(&db, &g, &first.id, SessionViewMode::Live).unwrap();
    assert!(admit(&db, &g, &a));
    let b = prepare(&db, &g, &next.id, SessionViewMode::Live).unwrap();
    assert!(admit(&db, &g, &b));
    let (cursor, before, _) = rows(read(&db, &g, 0, None));
    assert_eq!(before, [b.row.clone(), a.row.clone()]);
    first.updated_at_secs = 30;
    db.upsert_task(&first).unwrap();
    let (later, after, reset) = rows(read(&db, &g, 1, Some(cursor)));
    assert!(reset);
    assert_eq!(after, [a.row.clone(), b.row.clone()]);
    assert!(rows(read(&db, &g, 49, Some(later))).2);
    first.state = TaskState::Idle;
    db.upsert_task(&first).unwrap();
    let updated = rows(read(&db, &g, 0, None)).1;
    assert_eq!(updated[0].id, a.row.id);
    assert_ne!(updated[0].revision, a.row.revision);
    assert_eq!(updated[1], b.row);
    assert!(
        updated
            .iter()
            .all(|r| r.name == "Reviewed" && r.project.is_none())
    );
    let other = grant(&db);
    assert!(rows(read(&db, &other, 0, None)).1.is_empty());
    db.remove_task("one", 40).unwrap();
    db.upsert_task(&first).unwrap();
    assert!(prepare(&db, &g, &first.id, SessionViewMode::Live).is_none());
    assert_eq!(rows(read(&db, &g, 0, None)).1, [b.row]);
    let saved = prepare(&db, &g, &first.id, SessionViewMode::Saved).unwrap();
    first.state = TaskState::Working;
    db.upsert_task(&first).unwrap();
    assert!(!admit(&db, &g, &saved));
    let saved = prepare(&db, &g, &first.id, SessionViewMode::Saved).unwrap();
    assert!(admit(&db, &g, &saved));
    first.state = TaskState::Waiting;
    db.upsert_task(&first).unwrap();
    assert!(rows(read(&db, &g, 0, None)).1.contains(&saved.row));
    db.remove_task(&first.id, 51).unwrap();
    db.upsert_task(&first).unwrap();
    assert!(!rows(read(&db, &g, 0, None)).1.contains(&saved.row));
    let token = grant(&db).credential;
    assert_eq!(
        db.read_session_view(
            &SessionViewRequest {
                locate: None,
                query: SessionViewQuery::SessionsList,
                host_id: HOST.into(),
                grant_id: g.grant_id.clone(),
                offset: 0,
                cursor: None
            },
            &token,
            &|_| Ok(true)
        )
        .unwrap(),
        SessionViewResult::Unavailable
    );
}

#[test]
fn explicit_local_host_from_sync_does_not_authorize_live_and_project_moves_retire_source() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let g = grant(&db);
    let mut t = task("sync-claim", 100);
    let ch:SyncChange=serde_json::from_value(serde_json::json!({"serverSeq":1,"namespace":"core","table":"core_tasks","pk":t.id,"op":"upsert",
      "hlc":"20000000000000001-abcdef0000000001","fence":2,"envelope":t})).unwrap();
    db.apply_remote_changes(&[ch], 1).unwrap();
    assert!(db.get_task(&t.id).unwrap().is_some());
    assert!(prepare(&db, &g, &t.id, SessionViewMode::Live).is_none());
    t.id = "locally-issued".into();
    db.create_local_session_task(HOST, &t).unwrap();
    let pending = prepare(&db, &g, &t.id, SessionViewMode::Live).unwrap();
    t.project = "outside".into();
    db.upsert_task(&t).unwrap();
    t.project = PROJECT.into();
    db.upsert_task(&t).unwrap();
    assert!(!admit(&db, &g, &pending));
    assert!(prepare(&db, &g, &t.id, SessionViewMode::Live).is_none());
    assert!(prepare(&db, &g, &t.id, SessionViewMode::Saved).is_some());
}

#[test]
fn copying_only_an_in_memory_primary_does_not_copy_its_grants() {
    let original = VaporStore::open_in_memory(HOST).unwrap();
    let authority = grant(&original);
    let restored = {
        let source = original.inner.lock().unwrap();
        let primary = SqliteConn::open_in_memory()
            .unwrap()
            .copy_from(&source.conn)
            .unwrap();
        VaporStore::with_conn(primary, HOST, source.fts5_enabled)
    };
    assert!(
        original
            .session_view_reader(HOST, &authority.credential)
            .unwrap()
    );
    assert!(
        !restored
            .session_view_reader(HOST, &authority.credential)
            .unwrap()
    );
    let fresh = grant(&restored);
    assert!(
        restored
            .session_view_reader(HOST, &fresh.credential)
            .unwrap()
    );
}

#[test]
fn database_rollback_and_missing_external_witness_fail_closed_but_clean_restart_works() {
    let dir = std::env::temp_dir().join(format!(
        "vapor-view-restore-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("store.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let g = grant(&db);
    db.create_local_session_task(HOST, &task("first", 2))
        .unwrap();
    let p = prepare(&db, &g, "first", SessionViewMode::Live).unwrap();
    assert!(admit(&db, &g, &p));
    drop(db);
    let witness = dir.join("store.db.session-views");
    let saved_bytes = std::fs::read(&path).unwrap();
    let saved_witness = std::fs::read(&witness).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(rows(read(&db, &g, 0, None)).1, [p.row]);
    assert!(
        db.revoke_session_view(&RevokeSessionView {
            host_id: HOST.into(),
            grant_id: g.grant_id.clone()
        })
        .unwrap()
    );
    drop(db);
    std::fs::write(&path, &saved_bytes).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(read(&db, &g, 0, None), SessionViewResult::Unavailable);
    let fresh = grant(&db);
    drop(db);
    std::fs::remove_file(dir.join("store.db.session-views")).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(read(&db, &fresh, 0, None), SessionViewResult::Unavailable);
    drop(db);
    // Restoring the matching older pair is indistinguishable from that installation.
    // A full restore must exclude the backed-up witness *before* opening the store.
    std::fs::write(&path, &saved_bytes).unwrap();
    std::fs::write(&witness, &saved_witness).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(rows(read(&db, &g, 0, None)).1.len(), 1);
    drop(db);

    std::fs::rename(&witness, dir.join("offline-backup-witness")).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(read(&db, &g, 0, None), SessionViewResult::Unavailable);
    let new_grant = grant(&db);
    assert!(prepare(&db, &new_grant, "first", SessionViewMode::Live).is_none());
    assert!(prepare(&db, &new_grant, "first", SessionViewMode::Saved).is_some());
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reading_from_unlinked_open_file_cannot_repaint_old_authority() {
    let dir = std::env::temp_dir().join(format!(
        "vapor-view-move-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("live.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let g = grant(&db);
    assert!(db.session_view_reader(HOST, &g.credential).unwrap());
    if let Err(e) = std::fs::rename(&path, dir.join("withdrawn.db")) {
        // Windows SQLite excludes delete-sharing while the handle is open.
        assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    assert_eq!(read(&db, &g, 0, None), SessionViewResult::Unavailable);
    assert!(!db.session_view_reader(HOST, &g.credential).unwrap());
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_computed_window_must_recheck_the_grant_after_a_concurrent_withdrawal() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let g = grant(&db);
    let task = task("pending-frame", 10);
    db.create_local_session_task(HOST, &task).unwrap();
    let p = prepare(&db, &g, &task.id, SessionViewMode::Live).unwrap();
    assert!(admit(&db, &g, &p));
    let request = SessionViewRequest {
        locate: None,
        query: SessionViewQuery::SessionsList,
        host_id: g.host_id.clone(),
        grant_id: g.grant_id.clone(),
        offset: 0,
        cursor: None,
    };
    let (cursor, page, _) = rows(read(&db, &g, 0, None));
    assert_eq!(page, [p.row]);
    assert!(
        db.session_view_cursor_current(&request, &g.credential, &cursor)
            .unwrap()
    );
    db.remove_task(&task.id, 99).unwrap();
    assert!(
        !db.session_view_cursor_current(&request, &g.credential, &cursor)
            .unwrap()
    );
    let (next, empty, _) = rows(read(&db, &g, 0, None));
    assert!(empty.is_empty());
    db.revoke_session_view(&RevokeSessionView {
        host_id: g.host_id.clone(),
        grant_id: g.grant_id.clone(),
    })
    .unwrap();
    assert!(
        !db.session_view_cursor_current(&request, &g.credential, &next)
            .unwrap()
    );
}

#[test]
fn a_reviewed_row_is_located_across_pages_and_real_writers_cannot_exceed_the_membership_cap() {
    let dir = std::env::temp_dir().join(format!(
        "vapor-view-race-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("test.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let g = grant(&db);
    let mut first = task("first", 1);
    db.create_local_session_task(HOST, &first).unwrap();
    let selected = prepare(&db, &g, "first", SessionViewMode::Live).unwrap();
    assert!(admit(&db, &g, &selected));
    // Batch the 253 middle filler members in one transaction so setup does not
    // pay 759 multi-database master-journal commits before the two-connection race.
    {
        let origin = format!("h:{HOST}");
        let guard = db.inner.lock().unwrap();
        guard
            .conn
            .with_tx(|tx| {
                for i in 1..254_u64 {
                    let id = format!("record-{i}");
                    let inc = format!("{i:032x}");
                    tx.execute_cached(
                        "INSERT INTO _vapor_view_sources(task,incarnation,live,project,origin,state,updated)
                         VALUES(?1,?2,1,?3,?4,'launching',?5)",
                        &[
                            id.as_str().into(),
                            inc.as_str().into(),
                            PROJECT.into(),
                            origin.as_str().into(),
                            (i + 1).into(),
                        ],
                    )?;
                    tx.execute_cached(
                        "INSERT INTO _vapor_view_members(id,grant_id,task,incarnation,mode,name,project_label,status,revision,updated,receipt)
                         VALUES(?1,?2,?3,?4,'live','Reviewed',NULL,'launching',?5,?6,NULL)",
                        &[
                            format!("r-{i:032x}").into(),
                            g.grant_id.as_str().into(),
                            id.as_str().into(),
                            inc.as_str().into(),
                            format!("v-{i:032x}").into(),
                            (i + 1).into(),
                        ],
                    )?;
                }
                Ok(())
            })
            .unwrap();
    }
    for i in 254..257 {
        let t = task(&format!("record-{i}"), i + 1);
        db.create_local_session_task(HOST, &t).unwrap();
        if i < 255 {
            let p = prepare(&db, &g, &t.id, SessionViewMode::Live).unwrap();
            assert!(admit(&db, &g, &p));
        }
    }
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let racers = [255, 256].map(|n| {
        let db = VaporStore::open(&path, HOST).unwrap();
        let g = g.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            prepare(&db, &g, &format!("record-{n}"), SessionViewMode::Live)
                .is_some_and(|p| admit(&db, &g, &p))
        })
    });
    assert_eq!(
        racers
            .into_iter()
            .map(|r| usize::from(r.join().unwrap()))
            .sum::<usize>(),
        1
    );
    let request = SessionViewRequest {
        query: SessionViewQuery::SessionsList,
        host_id: g.host_id.clone(),
        grant_id: g.grant_id.clone(),
        offset: 0,
        cursor: None,
        locate: Some(SessionViewTarget {
            id: selected.row.id.clone(),
            revision: selected.row.revision.clone(),
        }),
    };
    let locate = |request: &SessionViewRequest| {
        db.read_session_view(request, &g.credential, &|_| Ok(true))
            .unwrap()
    };
    let SessionViewResult::Snapshot {
        offset,
        total,
        rows,
        ..
    } = locate(&request)
    else {
        panic!("exact last page")
    };
    assert_eq!((offset, total, rows.len()), (250, 256, 6));
    assert_eq!(rows.last(), Some(&selected.row));
    first.updated_at_secs = 999;
    db.upsert_task(&first).unwrap();
    let SessionViewResult::Snapshot { offset, rows, .. } = locate(&request) else {
        panic!("moved first page")
    };
    assert_eq!(offset, 0);
    assert_eq!(rows.first(), Some(&selected.row));
    first.state = TaskState::Working;
    db.upsert_task(&first).unwrap();
    assert_eq!(locate(&request), SessionViewResult::Unavailable);
    let mut missing = request.clone();
    missing.locate.as_mut().unwrap().id = "r-00000000000000000000000000000000".into();
    assert_eq!(locate(&missing), SessionViewResult::Unavailable);
    let plan = db
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            &format!("EXPLAIN QUERY PLAN {MEMBER_PAGE}"),
            &[
                g.grant_id.as_str().into(),
                PROJECT.into(),
                format!("h:{HOST}").into(),
                "d:local".into(),
            ],
        )
        .unwrap();
    let plan = plan
        .iter()
        .map(|r| r.get_string(3))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("idx_vapor_view_order")
            && plan.contains("SEARCH s USING PRIMARY KEY")
            && !plan.contains("SCAN")
            && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn aliases_require_current_disclosure_policy_when_reviewed_admitted_and_read() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let g = grant(&db);
    let t = task("alias-guard", 1);
    db.create_local_session_task(HOST, &t).unwrap();
    let filtered = |text: &str| Ok(!text.contains("blue-marker"));
    let inputs = PrepareSessionView {
        host_id: g.host_id.clone(),
        grant_id: g.grant_id.clone(),
        task_id: t.id,
        mode: SessionViewMode::Live,
        name: Some("reviewed".into()),
        project_label: Some("blue-marker".into()),
    };
    assert!(
        db.prepare_session_view(&inputs, &filtered)
            .unwrap()
            .is_none()
    );
    let ready = db
        .prepare_session_view(&inputs, &|_| Ok(true))
        .unwrap()
        .unwrap();
    let accept = AdmitSessionView {
        host_id: g.host_id.clone(),
        grant_id: g.grant_id.clone(),
        receipt: ready.receipt,
    };
    assert!(!db.admit_session_view(&accept, &filtered).unwrap());
    assert!(db.admit_session_view(&accept, &|_| Ok(true)).unwrap());
    let ask = SessionViewRequest {
        query: SessionViewQuery::SessionsList,
        host_id: g.host_id,
        grant_id: g.grant_id,
        offset: 0,
        cursor: None,
        locate: None,
    };
    assert_eq!(
        db.read_session_view(&ask, &g.credential, &filtered)
            .unwrap(),
        SessionViewResult::Unavailable
    );
}

#[test]
fn unrecognized_witness_stays_untouched_and_the_general_store_remains_usable() {
    let dir = std::env::temp_dir().join(format!(
        "vapor-view-foreign-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("test.db");
    let other = dir.join("test.db.session-views");
    let foreign = SqliteConn::open_file(&other).unwrap();
    foreign.exec_batch("PRAGMA application_id=42; PRAGMA user_version=7; CREATE TABLE data(id INTEGER PRIMARY KEY); INSERT INTO data VALUES(1)").unwrap();
    drop(foreign);
    let before = std::fs::read(&other).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    db.upsert_task(&task("ordinary", 1)).unwrap();
    assert!(db.get_task("ordinary").unwrap().is_some());
    let result = db.create_session_view(&CreateSessionView {
        host_id: HOST.into(),
        project: PROJECT.into(),
        instance_id: "panel".into(),
    });
    assert!(result.is_err());
    drop(db);
    assert_eq!(std::fs::read(other).unwrap(), before);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_replica_cannot_supply_or_replace_a_local_launch_attachment() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let request = serde_json::from_value(serde_json::json!({
        "prompt":"review", "host_id":HOST, "route":{"choice":"auto", "ultra":false},
        "receipt":{"id":"0123456789abcdef0123456789abcdef", "action":"start"}
    }))
    .unwrap();
    let key = DispatchKey::for_request(&request).unwrap().unwrap();
    let mut local = task("task-123-1", 2);
    local.prompt = "review".into();
    local.rex_block = None;
    db.create_local_dispatch(HOST, &local, Some(&key)).unwrap();
    let sync = |seq: u64| {
        let change: SyncChange = serde_json::from_value(serde_json::json!({
            "serverSeq":seq, "namespace":"core", "table":"core_tasks", "pk":local.id,
            "op":"upsert", "hlc":vapor_proto::HlcStamp::format(4000 * seq, 0, "abcdef0000000001"),
            "fence":seq+1, "envelope":{
                "id":local.id, "session_id":"replica-session", "rex_block":"replica-pane",
                "title_pinned":true, "title":format!("Reviewed {seq}")
            },
            "changedCols":["session_id","rex_block","title_pinned","title"]
        }))
        .unwrap();
        db.apply_remote_changes(&[change], seq).unwrap();
    };
    sync(1);
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    local.session_id = Some(vapor_proto::SessionId("local-wrapper".into()));
    local.updated_at_secs = 3;
    db.upsert_task_fenced(&local, 2, 6_000).unwrap();
    sync(2);
    let DispatchLookup::Confirmed(record) = db.local_dispatch(HOST, &key).unwrap() else {
        panic!("the local wrapper is attached")
    };
    assert_eq!(record.session_id, local.session_id);
    assert_eq!(record.rex_block, None);
    assert_eq!(record.title, local.title);
}

#[test]
fn a_provider_receipt_identifies_the_requested_provider_after_rotation() {
    // spec[ref writing.send.once-per-request]
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let key = |provider: Option<&str>, action: &str| {
        let mut body = serde_json::json!({
            "prompt":"review", "host_id":HOST,
            "route":{"choice":"auto","ultra":false},
            "receipt":{"id":"0123456789abcdef0123456789abcdef","action":action}
        });
        if let Some(provider) = provider {
            body["provider"] = serde_json::json!(provider);
        }
        let request = serde_json::from_value(body).unwrap();
        DispatchKey::for_request(&request).unwrap().unwrap()
    };
    let mut local = task("task-123-1", 2);
    local.prompt = "review".into();
    local.provider = vapor_proto::ProviderKind::Codex;
    local.rex_block = None;
    // A host upgrade must recognize a request recorded before provider receipts.
    assert_eq!(
        key(None, "check").fingerprint,
        "af39b9819832df22db3811f1bcbe88e2fe06404a992d26a320727c48df6a45a4"
    );
    let original = key(Some("codex"), "start");
    db.create_local_dispatch(HOST, &local, Some(&original))
        .unwrap();
    local.rex_block = Some("block-1".into());
    local.updated_at_secs += 1;
    db.upsert_task_fenced(&local, 2, 6_000).unwrap();
    assert!(matches!(db.local_dispatch(HOST, &original).unwrap(),
        DispatchLookup::Confirmed(task) if task.provider == local.provider));
    local.provider = vapor_proto::ProviderKind::Claude;
    local.updated_at_secs += 1;
    db.upsert_task_fenced(&local, 3, 7_000).unwrap();
    for action in ["check", "start"] {
        assert!(
            matches!(db.local_dispatch(HOST, &key(Some("codex"), action)).unwrap(),
            DispatchLookup::Confirmed(task) if task.provider == local.provider)
        );
        for provider in [None, Some("claude"), Some("antigravity")] {
            assert!(matches!(
                db.local_dispatch(HOST, &key(provider, action)).unwrap(),
                DispatchLookup::Different
            ));
        }
    }
}

#[test]
fn a_dispatch_receipt_and_its_task_commit_together_and_outlive_removal() {
    use vapor_proto::dispatch::RoutedDispatchRequest;
    let request = |prompt: &str| {
        let req: RoutedDispatchRequest = serde_json::from_value(serde_json::json!({
            "prompt":prompt, "host_id":HOST, "route":{"choice":"auto", "ultra":false},
            "receipt":{"id":"0123456789abcdef0123456789abcdef", "action":"start"}
        }))
        .unwrap();
        DispatchKey::for_request(&req).unwrap().unwrap()
    };
    let key = request("first");
    let dir = std::env::temp_dir().join(format!(
        "vapor-launch-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("store.db");
    drop(VaporStore::open(&path, HOST).unwrap());
    let before = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    let mut initial = task("task-123-1", 2);
    initial.prompt = "first".to_string();
    initial.rex_block = None;
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Missing
    ));
    db.create_local_dispatch(HOST, &initial, Some(&key))
        .unwrap();
    let mut other = initial.clone();
    other.id = "task-123-2".into();
    assert!(db.create_local_dispatch(HOST, &other, Some(&key)).is_err());
    assert!(
        db.get_task(&other.id).unwrap().is_none(),
        "a losing insert must roll back"
    );
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    assert!(matches!(
        db.local_dispatch(HOST, &request("second")).unwrap(),
        DispatchLookup::Different
    ));
    assert!(db.local_dispatch("another", &key).is_err());
    // An interrupted writer may have stored an optional identifier without
    // a usable target. Never promote that partial attachment to a receipt.
    for (n, (pane, session)) in [
        (Some("   "), None),
        (None, Some("")),
        (None, Some(" \n")),
        (Some("block:1\r"), Some("id\0")),
    ]
    .into_iter()
    .enumerate()
    {
        let mut incomplete = initial.clone();
        incomplete.updated_at_secs = 3 + n as u64;
        incomplete.rex_block = pane.map(str::to_owned);
        incomplete.session_id = session.map(|s| vapor_proto::SessionId(s.into()));
        db.upsert_task(&incomplete).unwrap();
        assert!(
            matches!(
                db.local_dispatch(HOST, &key).unwrap(),
                DispatchLookup::Unconfirmed
            ),
            "case {n} returned an unusable launch"
        );
    }
    initial.rex_block = Some("block:1".to_string());
    initial.updated_at_secs = 10;
    db.upsert_task(&initial).unwrap();
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    let DispatchLookup::Confirmed(confirmed) = db.local_dispatch(HOST, &key).unwrap() else {
        panic!("the receipt must survive restart");
    };
    assert_eq!(confirmed.id, initial.id);
    assert_eq!(confirmed.rex_block, initial.rex_block);
    db.remove_task(&initial.id, 50).unwrap();
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    initial.updated_at_secs = 60;
    db.upsert_task(&initial).unwrap();
    assert!(matches!(
        db.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    assert!(db.create_local_dispatch(HOST, &other, Some(&key)).is_err());
    assert!(db.get_task(&other.id).unwrap().is_none());
    drop(db);

    // Restoring the primary database cannot authorize a second pane.
    std::fs::write(&path, before).unwrap();
    let restored = VaporStore::open(&path, HOST).unwrap();
    assert!(matches!(
        restored.local_dispatch(HOST, &key).unwrap(),
        DispatchLookup::Unconfirmed
    ));
    assert!(
        restored
            .create_local_dispatch(HOST, &other, Some(&key))
            .is_err()
    );
    assert!(restored.get_task(&other.id).unwrap().is_none());
    drop(restored);
    std::fs::remove_dir_all(dir).unwrap();
}

mod while_shared;
