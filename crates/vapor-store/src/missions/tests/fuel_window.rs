// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

#[path = "selection_from_fuel.rs"]
mod selection_from_fuel;

use super::*;
use vapor_proto::{fuel_views::*, session_views::*};

fn pass(db: &VaporStore, started: u64, cost: Option<i64>) -> vapor_proto::TaskRecord {
    let run = db.mission_admit(HOST, started).unwrap().unwrap();
    let mut task = crate::tests::sample_task(&run.id, "Private Mission description", started);
    task.cwd = "/project".into();
    task.host_id = Some(vapor_proto::HostId(HOST.into()));
    task.state = vapor_proto::TaskState::Launching;
    assert!(
        db.mission_claim_launch_with_task(HOST, &run.id, &task)
            .unwrap()
    );
    db.mission_checkpoint(
        HOST,
        &checkpoint(
            &run.id,
            MissionWake::At {
                at_secs: started + 100,
            },
        ),
        started,
    )
    .unwrap();
    db.mission_settle(HOST, &run.id, cost, started).unwrap();
    task
}

fn sessions(db: &VaporStore) -> SessionViewProfile {
    db.create_session_view(&CreateSessionView {
        host_id: HOST.into(),
        project: "vapor".into(),
        instance_id: "sessions".into(),
    })
    .unwrap()
    .unwrap()
}

fn reviewed(
    db: &VaporStore,
    grant: &SessionViewProfile,
    task: &vapor_proto::TaskRecord,
) -> SessionViewTarget {
    let p = db
        .prepare_session_view(
            &PrepareSessionView {
                host_id: HOST.into(),
                grant_id: grant.grant_id.clone(),
                task_id: task.id.clone(),
                mode: SessionViewMode::Live,
                name: Some("Reviewed".into()),
                project_label: None,
            },
            &|_| Ok(true),
        )
        .unwrap()
        .unwrap();
    assert!(
        db.admit_session_view(
            &AdmitSessionView {
                host_id: HOST.into(),
                grant_id: grant.grant_id.clone(),
                receipt: p.receipt
            },
            &|_| Ok(true)
        )
        .unwrap()
    );
    SessionViewTarget {
        id: p.row.id,
        revision: p.row.revision,
    }
}

#[test]
fn a_fuel_mark_tracks_only_the_financial_sources_reviewed_for_its_window() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let mut first = pass(&db, 100, Some(7));
    let second = pass(&db, 200, None);
    let hidden = pass(&db, 300, Some(19));
    let g = sessions(&db);
    let a = reviewed(&db, &g, &first);
    let b = reviewed(&db, &g, &second);
    let _ = reviewed(&db, &g, &hidden);
    let req = ReviewFuelWindow {
        host_id: HOST.into(),
        sessions_grant_id: g.grant_id.clone(),
        rows: vec![b.clone(), a.clone()],
        window: FuelWindow {
            start_secs: 100,
            bucket_secs: 100,
            buckets: 3,
        },
    };
    let check = |_: &str| Ok(true);
    let p = db.prepare_fuel_window(&req, &check).unwrap().unwrap();
    let admit = AdmitFuelWindow {
        sessions_grant_id: g.grant_id.clone(),
        host_id: HOST.into(),
        grant_id: p.grant_id,
        receipt: p.receipt,
    };
    let other_scope = AdmitFuelWindow {
        host_id: HOST.into(),
        sessions_grant_id: sessions(&db).grant_id,
        grant_id: admit.grant_id.clone(),
        receipt: admit.receipt.clone(),
    };
    assert!(
        db.admit_fuel_window(&other_scope, &check)
            .unwrap()
            .is_none()
    );
    let profile = db.admit_fuel_window(&admit, &check).unwrap().unwrap();
    assert!(db.admit_fuel_window(&admit, &check).unwrap().is_none());
    let request = ReadFuelWindow {
        query: FuelQuery::Window,
        host_id: HOST.into(),
        grant_id: profile.grant_id.clone(),
    };
    let read = || {
        db.read_fuel_window(&request, &profile.credential, &check)
            .unwrap()
            .unwrap()
    };
    let before = read();
    let reference = |i: usize| FuelMarkReference {
        host_id: HOST.into(),
        project: "vapor".into(),
        grant_id: profile.grant_id.clone(),
        mark_id: before.marks[i].id.clone(),
        revision: before.marks[i].revision.clone(),
    };
    let resolve = |r: &FuelMarkReference| db.resolve_reviewed_fuel_mark(r, &check).unwrap();
    assert_eq!(resolve(&reference(0)).unwrap().end_secs, 200);
    assert!(
        resolve(&FuelMarkReference {
            project: "other".into(),
            ..reference(0)
        })
        .is_none()
    );
    assert_eq!(before, p.series);
    assert_eq!(
        before
            .marks
            .iter()
            .map(|m| (
                m.measured_microfuel.as_str(),
                m.measured_passes,
                m.unpriced_passes
            ))
            .collect::<Vec<_>>(),
        [("7", 1, 0), ("0", 0, 1), ("0", 0, 0)]
    );
    let wire = serde_json::to_string(&before).unwrap();
    assert!(
        !wire.contains(&first.id)
            && !wire.contains("Private")
            && !wire.contains(&a.id)
            && !wire.contains("Reviewed")
    );
    assert!(wire.len() < 1024);
    assert!(
        db.read_fuel_window(&request, &g.credential, &check)
            .unwrap()
            .is_none()
    );
    assert!(
        db.read_fuel_window(&request, &profile.credential, &|_| Ok(false))
            .unwrap()
            .is_none()
    );
    assert!(
        db.read_fuel_window(
            &ReadFuelWindow {
                host_id: "elsewhere".into(),
                ..request.clone()
            },
            &profile.credential,
            &check
        )
        .unwrap()
        .is_none()
    );
    first.updated_at_secs += 1000;
    db.upsert_task(&first).unwrap();
    assert_eq!(read(), before);
    // A pending review may not include a different price by the time the person accepts.
    let stale = db.prepare_fuel_window(&req, &check).unwrap().unwrap();
    db.mission_settle(HOST, &second.id, Some(0), 1100).unwrap();
    assert!(
        db.admit_fuel_window(
            &AdmitFuelWindow {
                sessions_grant_id: g.grant_id.clone(),
                host_id: HOST.into(),
                grant_id: stale.grant_id,
                receipt: stale.receipt
            },
            &check
        )
        .unwrap()
        .is_none()
    );
    let priced = read();
    assert_eq!(priced.marks[0], before.marks[0]);
    assert_eq!(priced.marks[1].id, before.marks[1].id);
    assert_ne!(priced.marks[1].revision, before.marks[1].revision);
    assert!(resolve(&reference(1)).is_none());
    assert_eq!(resolve(&reference(0)).unwrap().mark, before.marks[0]);
    assert_eq!(priced.marks[1].measured_passes, 1);
    assert_eq!(priced.marks[1].unpriced_passes, 0);
    assert!(
        db.forget_session_view_row(&ForgetSessionViewRow {
            host_id: HOST.into(),
            grant_id: g.grant_id.clone(),
            row_id: b.id
        })
        .unwrap()
    );
    assert_eq!(read().marks[0], priced.marks[0]);
    assert_eq!(read().marks[1].measured_passes, 0);
    // Re-admitting the same Mission to Sessions cannot enroll it in an old Fuel grant.
    reviewed(&db, &g, &second);
    assert_eq!(read().marks[1].measured_passes, 0);
    assert!(
        db.revoke_session_view(&RevokeSessionView {
            host_id: HOST.into(),
            grant_id: g.grant_id
        })
        .unwrap()
    );
    assert!(
        db.read_fuel_window(&request, &profile.credential, &check)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_matching_task_id_cannot_recreate_a_retired_mission_launch() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let task = pass(&db, 100, Some(1));
    let g = sessions(&db);
    // An old host can retain accounting while a session is forgotten/re-imported.
    db.remove_task(&task.id, 101).unwrap();
    db.upsert_task(&task).unwrap();
    let p = db
        .prepare_session_view(
            &PrepareSessionView {
                host_id: HOST.into(),
                grant_id: g.grant_id.clone(),
                task_id: task.id,
                mode: SessionViewMode::Saved,
                name: None,
                project_label: None,
            },
            &|_| Ok(true),
        )
        .unwrap()
        .unwrap();
    assert!(
        db.admit_session_view(
            &AdmitSessionView {
                host_id: HOST.into(),
                grant_id: g.grant_id.clone(),
                receipt: p.receipt
            },
            &|_| Ok(true)
        )
        .unwrap()
    );
    let req = ReviewFuelWindow {
        host_id: HOST.into(),
        sessions_grant_id: g.grant_id,
        rows: vec![SessionViewTarget {
            id: p.row.id,
            revision: p.row.revision,
        }],
        window: FuelWindow {
            start_secs: 0,
            bucket_secs: 200,
            buckets: 1,
        },
    };
    assert!(
        db.prepare_fuel_window(&req, &|_| Ok(true))
            .unwrap()
            .is_none()
    );
}

#[path = "fuel_field.rs"]
mod fuel_field;

#[test]
fn restoring_the_database_alone_cannot_revive_an_unpriced_citation() {
    let dir = std::env::temp_dir().join(format!("vapor-test-fuel-restore-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("state.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let task = pass(&db, 100, None);
    let g = sessions(&db);
    let row = reviewed(&db, &g, &task);
    let p = db
        .prepare_fuel_window(
            &ReviewFuelWindow {
                host_id: HOST.into(),
                sessions_grant_id: g.grant_id.clone(),
                rows: vec![row],
                window: FuelWindow {
                    start_secs: 100,
                    bucket_secs: 10,
                    buckets: 1,
                },
            },
            &|_| Ok(true),
        )
        .unwrap()
        .unwrap();
    let prof = db
        .admit_fuel_window(
            &AdmitFuelWindow {
                host_id: HOST.into(),
                sessions_grant_id: g.grant_id,
                grant_id: p.grant_id.clone(),
                receipt: p.receipt,
            },
            &|_| Ok(true),
        )
        .unwrap()
        .unwrap();
    let mark = &p.series.marks[0];
    let reference = FuelMarkReference {
        host_id: HOST.into(),
        project: "vapor".into(),
        grant_id: prof.grant_id,
        mark_id: mark.id.clone(),
        revision: mark.revision.clone(),
    };
    drop(db);
    let snapshot = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    db.mission_settle(HOST, &task.id, Some(7), 110).unwrap();
    assert!(
        db.resolve_reviewed_fuel_mark(&reference, &|_| Ok(true))
            .unwrap()
            .is_none()
    );
    drop(db);
    std::fs::write(&path, snapshot).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    let resolves = db
        .resolve_reviewed_fuel_mark(&reference, &|_| Ok(true))
        .unwrap()
        .is_some();
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
    assert!(
        !resolves,
        "a product-database restore revived an obsolete unpriced citation"
    );
}

#[test]
fn financial_grants_bind_separate_reviewed_devices_and_exact_passes() {
    use vapor_proto::session_views::paired::PairedSessionAudience;
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let task = pass(&db, 100, Some(9007199254740993));
    let g = sessions(&db);
    let source = ReviewFuelWindow {
        host_id: HOST.into(),
        sessions_grant_id: g.grant_id.clone(),
        rows: vec![reviewed(&db, &g, &task)],
        window: FuelWindow {
            start_secs: 100,
            bucket_secs: 60,
            buckets: 1,
        },
    };
    let phone = PairedSessionAudience {
        issuer: PAIRED_ISSUER.into(),
        audience: PAIRED_FUEL_AUDIENCE.into(),
        account_id: "person".into(),
        host_id: HOST.into(),
        host_device_id: "issuing-host".into(),
        device_id: "phone".into(),
    };
    let other = PairedSessionAudience {
        device_id: "other".into(),
        ..phone.clone()
    };
    let sessions = PairedSessionAudience {
        audience: PAIRED_AUDIENCE.into(),
        ..phone.clone()
    };
    let check = |_: &str| Ok(true);
    assert!(
        db.prepare_paired_fuel_window(&source, &sessions, &check)
            .unwrap()
            .is_none()
    );
    let local = db.prepare_fuel_window(&source, &check).unwrap().unwrap();
    let paired = db
        .prepare_paired_fuel_window(&source, &phone, &check)
        .unwrap()
        .unwrap();
    let admit = |p: &PreparedFuelWindow| AdmitFuelWindow {
        host_id: HOST.into(),
        sessions_grant_id: g.grant_id.clone(),
        grant_id: p.grant_id.clone(),
        receipt: p.receipt.clone(),
    };
    assert!(
        db.admit_paired_fuel_window(&admit(&local), &phone, &check)
            .unwrap()
            .is_none()
    );
    assert!(
        db.admit_paired_fuel_window(&admit(&paired), &other, &check)
            .unwrap()
            .is_none()
    );
    assert!(
        db.admit_fuel_window(&admit(&paired), &check)
            .unwrap()
            .is_none()
    );
    let profile = db
        .admit_fuel_window(&admit(&local), &check)
        .unwrap()
        .unwrap();
    let locator = db
        .admit_paired_fuel_window(&admit(&paired), &phone, &check)
        .unwrap()
        .unwrap();
    assert!(locator.valid());
    assert_eq!(locator.grant_id, paired.grant_id);
    assert!(
        !serde_json::to_string(&locator)
            .unwrap()
            .contains("credential")
    );
    let mut read = ReadFuelWindow {
        query: FuelQuery::Window,
        host_id: HOST.into(),
        grant_id: locator.grant_id.clone(),
    };
    let output = db
        .read_paired_fuel_window(&read, &phone, &check)
        .unwrap()
        .unwrap();
    assert_eq!(output, paired.series);
    assert_eq!(output.marks[0].measured_microfuel, "9007199254740993");
    assert_ne!(output.marks[0].id, local.series.marks[0].id);
    for alternate in [
        other,
        sessions,
        PairedSessionAudience {
            account_id: "another".into(),
            ..phone.clone()
        },
        PairedSessionAudience {
            host_device_id: "replacement".into(),
            ..phone.clone()
        },
    ] {
        assert!(
            db.read_paired_fuel_window(&read, &alternate, &check)
                .unwrap()
                .is_none()
        );
    }
    assert!(
        db.read_fuel_window(&read, &profile.credential, &check)
            .unwrap()
            .is_none()
    );
    assert!(
        db.read_paired_fuel_window(&read, &phone, &|_| Ok(false))
            .unwrap()
            .is_none()
    );
    read.grant_id = profile.grant_id.clone();
    assert!(
        db.read_paired_fuel_window(&read, &phone, &check)
            .unwrap()
            .is_none()
    );
    read.grant_id = locator.grant_id.clone();
    assert!(
        db.revoke_fuel_window(&RevokeFuelWindow {
            host_id: HOST.into(),
            grant_id: locator.grant_id
        })
        .unwrap()
    );
    assert!(
        db.read_paired_fuel_window(&read, &phone, &check)
            .unwrap()
            .is_none()
    );
    read.grant_id = profile.grant_id.clone();
    assert!(
        db.read_fuel_window(&read, &profile.credential, &check)
            .unwrap()
            .is_some()
    );
}
