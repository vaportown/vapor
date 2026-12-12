// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
use super::*;
use crate::forum_quotes::{FieldKind, FieldOrigin, QuoteSurface};
use crate::fuel_field::*;

#[test]
fn field_confirmation_reopens_only_the_original_mark_under_current_grants() {
    use FieldFuelState::{Prepared, Saved, Unavailable};
    let root = std::env::temp_dir().join(format!("vapor-field-fuel-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("vapor.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let task = pass(&db, 100, Some(455_000));
    let session = sessions(&db);
    let member = reviewed(&db, &session, &task);
    let check = |_: &str| Ok(true);
    let prepared = db
        .prepare_fuel_window(
            &ReviewFuelWindow {
                host_id: HOST.into(),
                sessions_grant_id: session.grant_id.clone(),
                rows: vec![member.clone()],
                window: FuelWindow {
                    start_secs: 100,
                    bucket_secs: 20,
                    buckets: 2,
                },
            },
            &check,
        )
        .unwrap()
        .unwrap();
    db.admit_fuel_window(
        &AdmitFuelWindow {
            host_id: HOST.into(),
            sessions_grant_id: session.grant_id.clone(),
            grant_id: prepared.grant_id.clone(),
            receipt: prepared.receipt,
        },
        &check,
    )
    .unwrap()
    .unwrap();
    let point = &prepared.series.marks[0];
    let selection = FieldFuelSelection {
        request_id: format!("{:032x}", 9),
        source: FuelMarkReference {
            host_id: HOST.into(),
            project: "vapor".into(),
            grant_id: prepared.grant_id.clone(),
            mark_id: point.id.clone(),
            revision: point.revision.clone(),
        },
        comment: "Review this measured point".into(),
        surface: QuoteSurface {
            view_id: "fuel-chart".into(),
            instance_id: "session-panel".into(),
            revision: 3,
            component_id: "marks".into(),
            field: Some(FieldOrigin {
                kind: FieldKind::Session,
                id: "conversation".into(),
            }),
        },
    };
    let search = FieldFuelSearch {
        host_id: HOST.into(),
        project: "vapor".into(),
        q: "0.455".into(),
        origin_session_id: Some("conversation".into()),
        before: None,
    };
    let state = |db: &VaporStore, receipt: Option<&str>| {
        db.field_fuel_state(HOST, &selection.request_id, receipt, &check)
            .unwrap()
    };
    let begin = |db: &VaporStore| {
        db.prepare_field_fuel(selection.clone(), &check)
            .unwrap()
            .unwrap()
    };
    let proposed = begin(&db);
    assert_eq!(begin(&db).receipt, proposed.receipt);
    assert_eq!(proposed.mark, *point);
    assert!(
        db.prepare_field_fuel(
            FieldFuelSelection {
                comment: "different".into(),
                ..selection.clone()
            },
            &check
        )
        .unwrap()
        .is_none()
    );
    assert_eq!(state(&db, None), Prepared);
    assert!(
        db.search_field_fuel(&search, &check)
            .unwrap()
            .unwrap()
            .items
            .is_empty()
    );
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(state(&db, Some(&proposed.receipt)), Unavailable);
    assert_eq!(state(&db, None), Unavailable);
    let approved = begin(&db);
    assert_ne!(approved.receipt, proposed.receipt);
    assert_eq!(state(&db, Some(&proposed.receipt)), Unavailable);
    assert_eq!(state(&db, Some(&approved.receipt)), Saved);
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(state(&db, None), Saved);
    assert_eq!(state(&db, Some(&approved.receipt)), Saved);
    let items = db
        .search_field_fuel(&search, &check)
        .unwrap()
        .unwrap()
        .items;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].selection, selection);
    assert_eq!(items[0].mark, *point);
    let roundtrip: FieldFuelItem =
        serde_json::from_slice(&serde_json::to_vec(&items[0]).unwrap()).unwrap();
    assert_eq!(roundtrip.selection, selection);
    assert!(
        db.search_field_fuel(&search, &|s| Ok(!s.contains("measured point")))
            .unwrap()
            .unwrap()
            .items
            .is_empty()
    );
    let mut other = search.clone();
    other.origin_session_id = Some("another".into());
    assert!(
        db.search_field_fuel(&other, &check)
            .unwrap()
            .unwrap()
            .items
            .is_empty()
    );
    let second = FieldFuelSelection {
        request_id: format!("{:032x}", 10),
        ..selection.clone()
    };
    let pending = db
        .prepare_field_fuel(second.clone(), &check)
        .unwrap()
        .unwrap();
    assert!(
        db.forget_session_view_row(&ForgetSessionViewRow {
            host_id: HOST.into(),
            grant_id: session.grant_id,
            row_id: member.id
        })
        .unwrap()
    );
    assert_eq!(
        db.field_fuel_state(HOST, &second.request_id, Some(&pending.receipt), &check)
            .unwrap(),
        Unavailable
    );
    assert_eq!(state(&db, None), Unavailable);
    assert!(
        db.search_field_fuel(&search, &check)
            .unwrap()
            .unwrap()
            .items
            .is_empty()
    );
    assert!(db.forget_field_fuel(HOST, &selection.request_id).unwrap());
    assert_eq!(state(&db, Some(&approved.receipt)), Unavailable);
    assert!(
        db.revoke_fuel_window(&RevokeFuelWindow {
            host_id: HOST.into(),
            grant_id: prepared.grant_id
        })
        .unwrap()
    );
    drop(db);
    std::fs::remove_dir_all(root).unwrap();
}
