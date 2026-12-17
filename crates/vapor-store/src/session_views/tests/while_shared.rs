// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use crate::session_views::paired::PairedViewLifetime;
use vapor_proto::session_views::paired::PairedSessionAudience;

fn phone() -> PairedSessionAudience {
    PairedSessionAudience {
        issuer: PAIRED_ISSUER.into(),
        audience: PAIRED_AUDIENCE.into(),
        account_id: "person".into(),
        host_id: HOST.into(),
        host_device_id: "mac".into(),
        device_id: "phone".into(),
    }
}

fn create(db: &VaporStore, temporary: bool) -> String {
    // A reusable view may have exactly the same labels as the one the Mac creates.
    let request = CreateSessionView {
        host_id: HOST.into(),
        project: PROJECT.into(),
        instance_id: "sessions".into(),
    };
    if temporary {
        db.create_paired_session_view_with_lifetime(
            &request,
            &phone(),
            PairedViewLifetime::WhileShared,
        )
    } else {
        db.create_paired_session_view(&request, &phone())
    }
    .unwrap()
    .unwrap()
    .grant_id
}

fn add(db: &VaporStore, view: &str, id: &str) -> PreparedSessionView {
    db.prepare_session_view(
        &PrepareSessionView {
            host_id: HOST.into(),
            grant_id: view.into(),
            task_id: id.into(),
            name: Some("Reviewed".into()),
            mode: SessionViewMode::Live,
            project_label: None,
        },
        &|_| Ok(true),
    )
    .unwrap()
    .unwrap()
}

fn accept(db: &VaporStore, view: &str, row: &PreparedSessionView) {
    assert!(
        db.admit_session_view(
            &AdmitSessionView {
                host_id: HOST.into(),
                grant_id: view.into(),
                receipt: row.receipt.clone(),
            },
            &|_| Ok(true)
        )
        .unwrap()
    );
}

fn removal(view: &str, row: &PreparedSessionView) -> ForgetSessionViewRow {
    ForgetSessionViewRow {
        host_id: HOST.into(),
        grant_id: view.into(),
        row_id: row.row.id.clone(),
    }
}

fn count(db: &VaporStore, view: &str) -> Option<u16> {
    match db
        .read_paired_session_view(
            &SessionViewRequest {
                query: SessionViewQuery::SessionsList,
                host_id: HOST.into(),
                grant_id: view.into(),
                offset: 0,
                cursor: None,
                locate: None,
            },
            &phone(),
            &|_| Ok(true),
        )
        .unwrap()
    {
        SessionViewResult::Unavailable => None,
        SessionViewResult::Snapshot { total, .. } => Some(total),
    }
}

fn sql(db: &VaporStore, statement: &str) {
    db.inner.lock().unwrap().conn.exec_batch(statement).unwrap();
}

#[test]
fn repeated_sharing_reclaims_only_the_marked_view_and_keeps_other_reviews() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    for name in ["one", "two", "three"] {
        db.create_local_session_task(HOST, &task(name, 1)).unwrap();
    }
    let reusable = create(&db, false);
    let original = add(&db, &reusable, "one");
    accept(&db, &reusable, &original);
    assert!(
        db.forget_session_view_row(&removal(&reusable, &original))
            .unwrap()
    );
    assert_eq!(count(&db, &reusable), Some(0));
    let original = add(&db, &reusable, "one");
    accept(&db, &reusable, &original);

    for _ in 0..4 {
        let view = create(&db, true);
        let first = add(&db, &view, "one");
        accept(&db, &view, &first);
        let second = add(&db, &view, "two");
        accept(&db, &view, &second);
        let pending = add(&db, &view, "three");
        assert!(
            !db.forget_session_view_row(&removal(&view, &original))
                .unwrap()
        );
        let mut foreign = removal(&view, &first);
        foreign.host_id = "other".into();
        assert!(!db.forget_session_view_row(&foreign).unwrap());
        assert_eq!(count(&db, &view), Some(2));
        assert!(db.forget_session_view_row(&removal(&view, &first)).unwrap());
        assert_eq!(count(&db, &view), Some(1));
        assert!(
            db.forget_session_view_row(&removal(&view, &second))
                .unwrap()
        );
        assert_eq!(count(&db, &view), Some(0));
        accept(&db, &view, &pending);
        let last = removal(&view, &pending);
        assert!(db.forget_session_view_row(&last).unwrap());
        assert!(!db.forget_session_view_row(&last).unwrap());
        assert_eq!(count(&db, &view), None);
        assert_eq!(count(&db, &reusable), Some(1));
    }
    let guard = db.inner.lock().unwrap();
    let totals = guard
        .conn
        .query(
            "SELECT (SELECT count(*) FROM _vapor_view_grants),
     (SELECT count(*) FROM _vapor_view_paired),(SELECT count(*) FROM _vapor_view_while_shared)",
            &[],
        )
        .unwrap();
    assert_eq!(
        (
            totals[0].get_i64(0),
            totals[0].get_i64(1),
            totals[0].get_i64(2)
        ),
        (1, 1, 0)
    );
}

#[test]
fn last_forget_rolls_back_on_failure_and_survives_a_restart_and_lost_reply() {
    let dir = std::env::temp_dir().join(format!(
        "vapor-while-shared-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("store.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    db.create_local_session_task(HOST, &task("one", 1)).unwrap();
    let view = create(&db, true);
    let first = add(&db, &view, "one");
    accept(&db, &view, &first);
    let request = removal(&view, &first);
    sql(
        &db,
        "CREATE TEMP TRIGGER interrupt_removal BEFORE DELETE ON _vapor_view_grants
        BEGIN SELECT raise(ABORT,'synthetic failure'); END;",
    );
    assert!(db.forget_session_view_row(&request).is_err());
    assert_eq!(count(&db, &view), Some(1));
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(count(&db, &view), Some(1));
    assert!(db.forget_session_view_row(&request).unwrap());
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(count(&db, &view), None);
    let replacement = create(&db, true);
    let row = add(&db, &replacement, "one");
    accept(&db, &replacement, &row);
    assert!(!db.forget_session_view_row(&request).unwrap());
    assert_eq!(count(&db, &replacement), Some(1));
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}
