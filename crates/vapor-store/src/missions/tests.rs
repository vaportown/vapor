// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use std::sync::{Arc, Barrier};
use vapor_proto::ForumQuestionAudience;
mod edit;

const HOST: &str = "test-host";

// spec[verify mission.fuel.stop]
#[test]
fn a_live_charge_includes_the_reservation_and_never_settles_the_pass() {
    let dir = crate::TestDir::new("vapor-live-charge");
    let path = dir.join("live.sqlite");
    let db = VaporStore::open(&path, HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let pass = db.mission_admit(HOST, 100).unwrap().unwrap();
    let over = |db: &VaporStore, amount, now| {
        db.mission_request_fuel_stop(
            HOST,
            &pass.id,
            &MeasuredFuel::new(amount, None).unwrap(),
            now,
        )
        .unwrap()
    };
    assert!(db.mission_live_passes(HOST).unwrap().is_empty());
    assert!(!over(&db, 31, 100));
    assert!(db.mission_claim_launch(HOST, &pass.id).unwrap());
    assert_eq!(
        db.mission_live_passes(HOST).unwrap(),
        vec![(pass.clone(), false)]
    );
    let charge = MeasuredFuel::new(31, None).unwrap();
    assert!(db.mission_live_passes("other-host").is_err());
    assert!(
        db.mission_request_fuel_stop("other-host", &pass.id, &charge, 100)
            .is_err()
    );
    assert!(
        !db.mission_request_fuel_stop(HOST, "unrelated", &charge, 100)
            .unwrap()
    );
    let before = read_mission(&db, 100);
    assert_eq!(before.balance_microfuel, 10);
    let equal = over(&db, 30, 100);
    let refilled = over(&db, 31, 101);
    assert!(!equal);
    assert!(!refilled, "the refill restores one unit");
    assert_eq!(read_mission(&db, 100), before);
    db.mission_command(
        HOST,
        &command(
            "m",
            "grant",
            before.revision,
            MissionAction::Grant { microfuel: 7 },
        ),
        100,
    )
    .unwrap();
    let granted = over(&db, 37, 100);
    let crossing = over(&db, 38, 100);
    assert!(!granted);
    assert!(crossing);
    // The daemon can exit after recording the crossing but before it asks
    // the wrapper to stop. Recovery must see it before another price lookup.
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    let active = db.mission_live_passes(HOST).unwrap();
    assert_eq!(active, vec![(pass.clone(), true)]);
    assert!(over(&db, 38, 100));
    let retained = over(&db, 38, 101);
    assert!(retained, "refill cannot retract a committed crossing");
    db.mission_checkpoint(HOST, &checkpoint(&pass.id, MissionWake::Manual), 100)
        .unwrap();
    let checkpointed = over(&db, 38, 100);
    assert!(checkpointed, "a checkpoint does not prove exit");
    let held = read_mission(&db, 100).balance_microfuel;
    assert_eq!(held, 17);
    db.mission_settle(HOST, &pass.id, Some(38), 100).unwrap();
    let settled = read_mission(&db, 100).balance_microfuel;
    assert_eq!(settled, -1);
    let pending = over(&db, 38, 100);
    assert!(!pending);
    assert!(db.mission_live_passes(HOST).unwrap().is_empty());
    println!(
        "observation {}",
        serde_json::json!({
            "budget": {
                "reserved": pass.reserved_microfuel, "available": before.balance_microfuel,
                "stop_at_30": equal, "stop_at_31_after_refill": refilled
            },
            "grant": {"stop_at_37": granted, "stop_at_38": crossing},
            "reopen": {
                "pending": active[0].1, "after_refill": retained,
                "after_checkpoint": checkpointed, "available": held
            },
            "receipt": {"pending": pending, "available": settled}
        })
    );
}

// spec[verify mission.fuel.stop]
#[test]
fn an_interrupted_turn_cannot_release_spent_fuel_to_the_next_signal() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let pass = db.mission_admit(HOST, 100).unwrap().unwrap();
    assert!(db.mission_claim_launch(HOST, &pass.id).unwrap());
    let live = MeasuredFuel::new(45, Some("live/v1".into())).unwrap();
    assert!(
        db.mission_request_fuel_stop(HOST, &pass.id, &live, 100)
            .unwrap()
    );
    db.mission_checkpoint(HOST, &checkpoint(&pass.id, MissionWake::Manual), 100)
        .unwrap();
    let estimated = db.mission_settle(HOST, &pass.id, None, 100).unwrap();
    assert_eq!(estimated.balance_microfuel, -15);
    let run = db.mission_run(HOST, &pass.id).unwrap().unwrap();
    assert!(run.estimated_settlement);
    assert_eq!(run.actual_microfuel, None);
    assert_eq!(run.price_basis, None);
    assert_eq!(run.run.reserved_microfuel, 20);
    assert_eq!(
        db.mission_settle(HOST, &pass.id, None, 100).unwrap(),
        estimated
    );
    let pending = db
        .mission_command(
            HOST,
            &command(
                "m",
                "while-incomplete",
                estimated.revision,
                MissionAction::Wake,
            ),
            100,
        )
        .unwrap();
    assert!(pending.pending_wake);
    // Twenty seconds of refill after a 45-unit crossing still leaves only five.
    assert!(db.mission_admit(HOST, 120).unwrap().is_none());
    let actual = MeasuredFuel::new(47, Some("closed/v1".into())).unwrap();
    let price = || {
        db.mission_settle_receipt(HOST, &pass.id, Some(actual.clone()), 120)
            .unwrap()
    };
    let settled = price();
    assert_eq!(settled.balance_microfuel, 3);
    assert_eq!(price(), settled);
    let run = db.mission_run(HOST, &pass.id).unwrap().unwrap();
    assert_eq!(run.actual_microfuel, Some(47));
    assert_eq!(run.price_basis.as_deref(), Some("closed/v1"));
    assert!(db.mission_admit(HOST, 136).unwrap().is_none());
    assert!(db.mission_admit(HOST, 137).unwrap().is_some());
}

#[test]
fn a_late_charge_keeps_another_interrupted_turn_on_hold_in_either_order() {
    for newer_first in [false, true] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        create(&db, MissionWake::At { at_secs: 100 });
        let stop = |amount| {
            let pass = db.mission_admit(HOST, 100).unwrap().unwrap();
            assert!(db.mission_claim_launch(HOST, &pass.id).unwrap());
            let live = MeasuredFuel::new(amount, None).unwrap();
            assert!(
                db.mission_request_fuel_stop(HOST, &pass.id, &live, 100)
                    .unwrap()
            );
            db.mission_checkpoint(HOST, &checkpoint(&pass.id, MissionWake::Manual), 100)
                .unwrap();
            db.mission_settle(HOST, &pass.id, None, 100).unwrap();
            pass.id
        };
        let first = stop(45);
        for (id, action) in [
            ("refill", MissionAction::Grant { microfuel: 50 }),
            ("resume", MissionAction::Wake),
        ] {
            let revision = read_mission(&db, 100).revision;
            db.mission_command(HOST, &command("m", id, revision, action), 100)
                .unwrap();
        }
        let second = stop(40);
        assert_eq!(read_mission(&db, 100).balance_microfuel, -5);
        let mut charges = [(first, 46, -6), (second, 39, -4)];
        if newer_first {
            charges.reverse();
        }
        for (i, (id, price, interim)) in charges.into_iter().enumerate() {
            let settled = db.mission_settle(HOST, &id, Some(price), 100).unwrap();
            assert_eq!(settled.balance_microfuel, if i == 0 { interim } else { -5 });
        }
        let conn = db.inner.lock().unwrap();
        assert!(
            conn.conn
                .query("SELECT run_id FROM mission_fuel_stops", &[])
                .unwrap()
                .is_empty()
        );
    }
}

fn brief(wake: MissionWake) -> MissionBrief {
    MissionBrief {
        title: "Keep onboarding usable".into(),
        project: "vapor".into(),
        cwd: "/project".into(),
        instructions: "Inspect onboarding changes".into(),
        source_task_id: None,
        spare_capacity: None,
        work_class: WorkClass::Taste,
        daily_microfuel: 86400,
        capacity_microfuel: 30,
        estimate_microfuel: 20,
        wake,
    }
}
fn command(id: &str, request: &str, revision: u64, action: MissionAction) -> MissionCommand {
    MissionCommand {
        request_id: request.into(),
        mission_id: id.into(),
        host: HOST.into(),
        expected_revision: revision,
        action,
    }
}
fn create(db: &VaporStore, wake: MissionWake) -> Mission {
    db.mission_command(
        HOST,
        &command(
            "m",
            "create",
            0,
            MissionAction::Create { brief: brief(wake) },
        ),
        100,
    )
    .unwrap()
}
fn checkpoint(id: &str, wake: MissionWake) -> MissionCheckpoint {
    MissionCheckpoint {
        run_id: id.into(),
        result: "Reviewed the changes".into(),
        summary: None,
        goals: vec![MissionGoal {
            title: "Review".into(),
            done: true,
            work_class: None,
        }],
        next_wake: wake,
        next_work_class: None,
    }
}

fn read_mission(db: &VaporStore, now: u64) -> Mission {
    let detail = db.mission(HOST, "m", now).unwrap().unwrap();
    assert_eq!(
        db.missions(HOST, None, 1, now).unwrap(),
        std::slice::from_ref(&detail)
    );
    detail
}

#[test]
fn mission_reads_project_answer_before_funding_without_consuming_it() {
    for daily_microfuel in [0, 200] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let wake = MissionWake::At { at_secs: 100 };
        let brief = MissionBrief {
            capacity_microfuel: 400,
            estimate_microfuel: 200,
            daily_microfuel,
            ..brief(wake)
        };
        let create = command("m", "create", 0, MissionAction::Create { brief });
        let receipt = db.mission_command(HOST, &create, 100).unwrap();
        let first = db.mission_admit(HOST, 100).unwrap().unwrap();
        db.mission_claim_launch(HOST, &first.id).unwrap();
        let q = db
            .mission_ask_question(HOST, &first.id, "Which color?", 100)
            .unwrap();
        let question = MissionWake::Question {
            question_id: q.id.clone(),
        };
        db.mission_checkpoint(HOST, &checkpoint(&first.id, question.clone()), 100)
            .unwrap();
        db.mission_settle(HOST, &first.id, Some(500), 100).unwrap();
        let before = read_mission(&db, 100);
        assert_eq!(before.balance_microfuel, -100);
        assert!(!before.pending_wake);
        db.forum_answer_question(&q.id, "owner", "Lantern", true, 100)
            .unwrap();
        let after = read_mission(&db, 100);
        assert!(
            after.pending_wake,
            "unconsumed answer, daily fuel {daily_microfuel}"
        );
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.balance_microfuel, -100);
        assert_eq!(
            db.mission_next_due(HOST).unwrap(),
            (daily_microfuel != 0).then_some(129700)
        );
        assert!(db.mission_admit(HOST, 100).unwrap().is_none());
        assert_eq!(db.mission_command(HOST, &create, 100).unwrap(), receipt);

        let paused = db
            .mission_command(
                HOST,
                &command("m", "pause", after.revision, MissionAction::Pause),
                100,
            )
            .unwrap();
        assert!(!read_mission(&db, 100).pending_wake);
        let resumed = db
            .mission_command(
                HOST,
                &command("m", "resume", paused.revision, MissionAction::Resume),
                100,
            )
            .unwrap();
        assert!(read_mission(&db, 100).pending_wake);
        let grant = command(
            "m",
            "grant",
            resumed.revision,
            MissionAction::Grant { microfuel: 300 },
        );
        let granted = db.mission_command(HOST, &grant, 100).unwrap();
        assert_eq!(read_mission(&db, 100).balance_microfuel, 200);
        let second = db.mission_admit(HOST, 100).unwrap().unwrap();
        assert!(!read_mission(&db, 100).pending_wake);
        db.mission_claim_launch(HOST, &second.id).unwrap();
        db.mission_checkpoint(HOST, &checkpoint(&second.id, question), 100)
            .unwrap();
        db.mission_settle(HOST, &second.id, Some(0), 100).unwrap();
        assert!(!read_mission(&db, 100).pending_wake);
        assert!(db.mission_admit(HOST, 100).unwrap().is_none());
        assert_eq!(db.mission_command(HOST, &grant, 100).unwrap(), granted);
    }
}

#[test]
fn mission_reads_project_elapsed_timers_at_the_boundary_only_while_active() {
    for wake in [
        MissionWake::At { at_secs: 120 },
        MissionWake::Interval {
            every_secs: 10,
            next_at_secs: 120,
        },
    ] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        let original = create(&db, wake);
        assert!(!read_mission(&db, 119).pending_wake);
        assert!(read_mission(&db, 120).pending_wake);
        assert!(!read_mission(&db, 119).pending_wake);
        let ended = db
            .mission_command(
                HOST,
                &command("m", "end", original.revision, MissionAction::End),
                120,
            )
            .unwrap();
        assert_eq!(read_mission(&db, 130), ended);
    }
}

#[test]
fn mission_command_replay_conflicts_and_clock_rollback() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let first = create(&db, MissionWake::At { at_secs: 100 });
    assert!(db.mission_admit("other", 100).unwrap().is_none());
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
    db.mission_checkpoint(HOST, &checkpoint(&run.id, MissionWake::Manual), 101)
        .unwrap();
    let wake = command("m", "wake", 3, MissionAction::Wake);
    let activated = db.mission_command(HOST, &wake, 102).unwrap();
    assert_eq!(activated, db.mission_command(HOST, &wake, 90).unwrap());
    assert!(
        db.mission_command(HOST, &command("m", "wake", 3, MissionAction::Pause), 103)
            .is_err()
    );
    assert!(db.mission_command("other", &wake, 103).is_err());
    assert!(
        db.mission_command(
            HOST,
            &command("m", "new", first.revision, MissionAction::End),
            103
        )
        .is_err()
    );
    let settled = db.mission_settle(HOST, &run.id, Some(45), 90).unwrap();
    assert_eq!(settled.balance_microfuel, -13);
    assert_eq!(db.mission_next_due(HOST).unwrap(), Some(135));
    assert!(db.mission_admit(HOST, 134).unwrap().is_none());
    let next = db.mission_admit(HOST, 135).unwrap().unwrap();
    assert_ne!(next.id, run.id);
    assert!(db.mission_settle(HOST, &run.id, Some(46), 135).is_err());
    assert_eq!(
        db.mission_settle(HOST, &run.id, Some(45), 135)
            .unwrap()
            .active_run_id,
        Some(next.id)
    );
}
#[test]
// spec[verify fuel.price.basis]
fn mission_price_basis_belongs_to_the_first_measured_receipt() {
    for old_trail in [false, true] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        create(&db, MissionWake::At { at_secs: 100 });
        let run = db.mission_admit(HOST, 100).unwrap().unwrap();
        db.mission_claim_launch(HOST, &run.id).unwrap();
        db.mission_checkpoint(HOST, &checkpoint(&run.id, MissionWake::Manual), 101)
            .unwrap();
        db.mission_settle(HOST, &run.id, None, 102).unwrap();
        let measured = |amount, basis: Option<&str>| {
            Some(MeasuredFuel::new(amount, basis.map(str::to_owned)).unwrap())
        };
        let basis = (!old_trail).then_some("catalog/v1");
        let settled = db
            .mission_settle_receipt(HOST, &run.id, measured(12, basis), 103)
            .unwrap();
        assert_eq!(
            db.mission_settle(HOST, &run.id, Some(12), 103).unwrap(),
            settled
        );
        assert_eq!(
            db.mission_settle_receipt(HOST, &run.id, measured(12, Some("catalog/v1")), 103)
                .unwrap(),
            settled
        );
        if !old_trail {
            assert!(
                db.mission_settle_receipt(HOST, &run.id, measured(12, Some("catalog/v2")), 103)
                    .is_err()
            );
        }
        assert!(
            db.mission_settle_receipt(HOST, &run.id, measured(13, basis), 103)
                .is_err()
        );
        let stored = db.mission_passes(HOST, "m", None, 1).unwrap().remove(0);
        assert_eq!(
            (stored.actual_microfuel, stored.price_basis.as_deref()),
            (Some(12), basis)
        );
        assert_eq!(read_mission(&db, 103), settled);
    }
}

#[test]
fn old_measured_pass_reopens_without_inventing_a_price_basis() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    db.mission_claim_launch(HOST, &run.id).unwrap();
    db.mission_checkpoint(HOST, &checkpoint(&run.id, MissionWake::Manual), 101)
        .unwrap();
    db.mission_settle(HOST, &run.id, Some(12), 102).unwrap();
    let guard = db.inner.lock().unwrap();
    let conn = &guard.conn;
    if !conn
        .query(
            "SELECT 1 FROM pragma_table_info('mission_runs') WHERE name='price_basis'",
            &[],
        )
        .unwrap()
        .is_empty()
    {
        conn.exec_batch("ALTER TABLE mission_runs DROP COLUMN price_basis")
            .unwrap();
    }
    crate::migrate(conn).unwrap();
    let rows = conn
        .query(
            "SELECT actual,price_basis FROM mission_runs WHERE id=?1",
            &[run.id.into()],
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get_i64(0), 12);
    assert_eq!(rows[0].get_opt_string(1), None);
}

// spec[verify trigger.overlap.no-second-session+2]
// Exercise the event wake and launch boundary used by ordinary Missions.
#[test]
fn a_signal_during_a_fuel_stop_waits_for_exit_and_one_new_reservation() {
    let dir = std::env::temp_dir().join(format!(
        "vapor-signal-stop-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("store.db");
    {
        let db = VaporStore::open(&path, HOST).unwrap();
        let event = MissionWake::Event {
            key: "review.posted".into(),
        };
        let signal = |id: &str| {
            let revision = read_mission(&db, 100).revision;
            db.mission_command(
                HOST,
                &command(
                    "m",
                    id,
                    revision,
                    MissionAction::Signal {
                        key: "review.posted".into(),
                        event_id: id.into(),
                    },
                ),
                100,
            )
            .unwrap()
        };
        create(&db, event.clone());
        signal("first");
        let run = db.mission_admit(HOST, 100).unwrap().unwrap();
        assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
        let charge = MeasuredFuel::new(31, None).unwrap();
        assert!(
            db.mission_request_fuel_stop(HOST, &run.id, &charge, 100)
                .unwrap()
        );
        assert!(signal("second").pending_wake);
        assert!(db.mission_admit(HOST, 100).unwrap().is_none());
        db.mission_checkpoint(HOST, &checkpoint(&run.id, event), 100)
            .unwrap();
    }
    {
        let db = VaporStore::open(&path, HOST).unwrap();
        let live = db.mission_live_passes(HOST).unwrap();
        assert_eq!(live.len(), 1);
        let (pass, stopping) = &live[0];
        assert!(stopping);
        let id = &pass.id;
        assert!(!db.mission_claim_launch(HOST, id).unwrap());
        assert!(db.mission_admit(HOST, 100).unwrap().is_none());
        let stopped = db.mission_settle(HOST, id, Some(31), 100).unwrap();
        assert_eq!(stopped.balance_microfuel, -1);
        assert!(db.mission_admit(HOST, 100).unwrap().is_none());
        db.mission_command(
            HOST,
            &command(
                "m",
                "grant",
                stopped.revision,
                MissionAction::Grant { microfuel: 21 },
            ),
            100,
        )
        .unwrap();
        let other = VaporStore::open(&path, HOST).unwrap();
        let start = Barrier::new(2);
        let runs = std::thread::scope(|scope| {
            let admit = |db: &VaporStore| {
                start.wait();
                db.mission_admit(HOST, 100).unwrap()
            };
            let peer = scope.spawn(move || admit(&other));
            [admit(&db), peer.join().unwrap()]
        });
        let mut admitted = runs.into_iter().flatten();
        let next = admitted.next().unwrap();
        assert!(admitted.next().is_none());
        assert_ne!(next.id, *id);
        let snapshot = db.mission_run(HOST, &next.id).unwrap().unwrap().admission;
        assert_eq!(snapshot.pending_event.unwrap().event_id, "second");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mission_competing_connections_claim_once_reopen_and_reconcile() {
    let dir =
        std::env::temp_dir().join(format!("vapor-mission-concurrency-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("migration.sqlite");
    // Start with a real legacy database and preserve its unrelated table.
    {
        let legacy = SqliteConn::open_file(&path).unwrap();
        legacy.exec_batch("CREATE TABLE legacy_records(id TEXT PRIMARY KEY); INSERT INTO legacy_records VALUES('kept')").unwrap();
    }
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(
        db.inner
            .lock()
            .unwrap()
            .conn
            .query("SELECT id FROM legacy_records", &[])
            .unwrap()[0]
            .get_string(0),
        "kept"
    );
    create(&db, MissionWake::At { at_secs: 100 });
    let barrier = Arc::new(Barrier::new(2));
    let workers = (0..2)
        .map(|_| {
            let other = VaporStore::open(&path, HOST).unwrap();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                other.mission_admit(HOST, 100).unwrap()
            })
        })
        .collect::<Vec<_>>();
    let runs = workers
        .into_iter()
        .filter_map(|w| w.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(runs.len(), 1);
    let id = &runs[0].id;
    assert!(db.mission_claim_launch(HOST, id).unwrap());
    assert!(!db.mission_claim_launch(HOST, id).unwrap());
    let saved = db.mission_run(HOST, id).unwrap().unwrap();
    assert_eq!(saved.admission.brief.wake, MissionWake::At { at_secs: 100 });
    drop(db);
    let db = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(
        db.mission_recovery_runs(HOST, None, 5).unwrap()[0].run.id,
        *id
    );
    assert!(!db.mission_claim_launch(HOST, id).unwrap());
    db.mission_checkpoint(HOST, &checkpoint(id, MissionWake::Manual), 100)
        .unwrap();
    let estimate = db.mission_settle(HOST, id, None, 100).unwrap();
    assert_eq!(estimate.balance_microfuel, 10);
    assert!(
        db.mission_run(HOST, id)
            .unwrap()
            .unwrap()
            .estimated_settlement
    );
    let revision = estimate.revision;
    let barrier = Arc::new(Barrier::new(2));
    let workers = (0..2)
        .map(|_| {
            let other = VaporStore::open(&path, HOST).unwrap();
            let barrier = barrier.clone();
            let id = id.clone();
            std::thread::spawn(move || {
                barrier.wait();
                other.mission_settle(HOST, &id, Some(38), 100).unwrap()
            })
        })
        .collect::<Vec<_>>();
    for w in workers {
        let settled = w.join().unwrap();
        assert_eq!(settled.balance_microfuel, -8);
        assert_eq!(settled.revision, revision + 1);
    }
    assert!(db.mission_recovery_runs(HOST, None, 5).unwrap().is_empty());
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mission_reads_reject_a_damaged_answer_only_for_its_own_question() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let ask = |text| {
        db.forum_ask_question("vapor", ForumQuestionAudience::Owner, "agent", text, 1)
            .unwrap()
            .id
    };
    let current = ask("Keep the labels?");
    let other = ask("Change the colors?");
    create(
        &db,
        MissionWake::Question {
            question_id: current.clone(),
        },
    );
    assert!(!read_mission(&db, 100).pending_wake);
    for id in [&current, &other] {
        db.forum_answer_question(id, "owner", "yes", false, 100)
            .unwrap();
    }
    // Damage the stored envelope directly, without exporting a synthetic edit.
    let damage = |id: &str| {
        let guard = db.inner.lock().unwrap();
        guard
            .conn
            .with_tx(|conn| {
                conn.exec_batch("UPDATE _vapor_sync_suppress SET suppress=1")?;
                conn.execute(
                    "UPDATE plugin_forum__questions SET envelope_json='invalid' WHERE id=?1",
                    &[id.into()],
                )?;
                conn.exec_batch("UPDATE _vapor_sync_suppress SET suppress=0")
            })
            .unwrap();
    };
    damage(&other);
    assert!(read_mission(&db, 100).pending_wake);
    damage(&current);
    assert!(db.mission(HOST, "m", 100).is_err());
    assert!(db.missions(HOST, None, 1, 100).is_err());
}

#[test]
fn mission_question_wake_is_exact_and_consumed_once() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let q = db
        .forum_ask_question(
            "vapor",
            ForumQuestionAudience::Owner,
            "agent",
            "Keep the labels?",
            1,
        )
        .unwrap();
    let wait = MissionWake::Question {
        question_id: q.id.clone(),
    };
    create(&db, wait.clone());
    assert!(db.mission_next_due(HOST).unwrap().is_none());
    for i in 2..104 {
        let other = db
            .forum_ask_question(
                "vapor",
                ForumQuestionAudience::Owner,
                "agent",
                "Unrelated?",
                i,
            )
            .unwrap();
        db.forum_answer_question(&other.id, "owner", "yes", false, i)
            .unwrap();
    }
    assert!(db.mission_admit(HOST, 500).unwrap().is_none());
    db.forum_answer_question(&q.id, "owner", "yes", false, 1)
        .unwrap();
    let mut different_project = brief(wait.clone());
    different_project.project = "other".into();
    db.mission_command(
        HOST,
        &command(
            "z-other",
            "foreign-create",
            0,
            MissionAction::Create {
                brief: different_project,
            },
        ),
        100,
    )
    .unwrap();
    let page = db.missions(HOST, Some("m"), 1, 100).unwrap();
    assert_eq!(page[0].id, "z-other");
    assert!(!page[0].pending_wake);
    assert_eq!(
        db.mission(HOST, "z-other", 100).unwrap(),
        Some(page[0].clone())
    );
    assert!(db.missions("other-host", None, 1, 100).unwrap().is_empty());
    assert_eq!(db.mission_question_answer("other", &q.id).unwrap(), None);
    assert_eq!(
        db.mission_question_answer("vapor", &q.id)
            .unwrap()
            .as_deref(),
        Some("yes")
    );
    assert!(db.forum_question("other", &q.id).unwrap().is_none());
    assert_eq!(
        db.forum_question("vapor", &q.id)
            .unwrap()
            .unwrap()
            .answer
            .as_deref(),
        Some("yes")
    );
    let run = db.mission_admit(HOST, 500).unwrap().unwrap();
    db.mission_claim_launch(HOST, &run.id).unwrap();
    let foreign = db
        .forum_ask_question(
            "other",
            ForumQuestionAudience::Owner,
            "agent",
            "Which color?",
            501,
        )
        .unwrap();
    let foreign_wait = MissionWake::Question {
        question_id: foreign.id,
    };
    assert!(
        db.mission_checkpoint(HOST, &checkpoint(&run.id, foreign_wait), 501)
            .is_err()
    );
    db.mission_checkpoint(HOST, &checkpoint(&run.id, wait), 501)
        .unwrap();
    db.mission_settle(HOST, &run.id, Some(1), 501).unwrap();
    assert!(db.mission_next_due(HOST).unwrap().is_none());

    // The detail and the page should look up the question by ID even
    // with the 102 unrelated answers above. Count SQLite's full-scan
    // advances instead of depending on timings or the query plan's text.
    use vapor_os::rusqlite::{StatementStatus, ToSql};
    let inner = Arc::into_inner(db.inner).unwrap().into_inner().unwrap();
    let conn = inner.conn.into_companion_connection();
    let check = |suffix: &str, params: &[&dyn ToSql]| {
        let mut statement = conn.prepare(&format!("{MISSION_READ} {suffix}")).unwrap();
        let ready = statement
            .query_one(params, |row| row.get::<_, bool>(1))
            .unwrap();
        assert!(!ready);
        let steps = statement.get_status(StatementStatus::FullscanStep);
        assert!(steps < 102, "{suffix} walked {steps} rows");
    };
    check("WHERE m.host=?1 AND m.id=?2", &[&HOST, &"z-other"]);
    check(
        "WHERE m.host=?1 AND m.id>?2 ORDER BY m.id LIMIT ?3",
        &[&HOST, &"m", &1],
    );
}
#[test]
fn mission_interval_coalesces_preserves_owner_edits_and_pause() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let interval = MissionWake::Interval {
        every_secs: 5,
        next_at_secs: 100,
    };
    create(&db, interval.clone());
    let run = db.mission_admit(HOST, 1000).unwrap().unwrap();
    db.mission_claim_launch(HOST, &run.id).unwrap();
    let edited = brief(MissionWake::At { at_secs: 2000 });
    let m = db
        .mission_command(
            HOST,
            &command(
                "m",
                "edit",
                2,
                MissionAction::Edit {
                    brief: edited.clone(),
                },
            ),
            1001,
        )
        .unwrap();
    let m = db
        .mission_command(
            HOST,
            &command("m", "pause", m.revision, MissionAction::Pause),
            1001,
        )
        .unwrap();
    assert_eq!(m.status, MissionStatus::Paused);
    db.mission_checkpoint(HOST, &checkpoint(&run.id, interval.clone()), 1020)
        .unwrap();
    let m = db.mission_settle(HOST, &run.id, Some(1), 1021).unwrap();
    assert_eq!(m.brief, edited);
    assert!(db.mission_next_due(HOST).unwrap().is_none());
    db.mission_command(
        HOST,
        &command("m", "resume", m.revision, MissionAction::Resume),
        1030,
    )
    .unwrap();
    assert_eq!(db.mission_next_due(HOST).unwrap(), Some(2000));
}

#[test]
fn mission_indexed_wake_lookup_among_quiet_missions() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let guard = db.inner.lock().unwrap();
    guard.conn.exec_batch("WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<10000)
      INSERT INTO mission_records(id,host,project,data,due) SELECT printf('m%05d',n),'test-host','vapor','{}',
      CASE WHEN n=9222 THEN 100 END FROM ids").unwrap();
    let plan = guard
        .conn
        .query(
            &format!("EXPLAIN QUERY PLAN {DUE}"),
            &[HOST.into(), 100_u64.into()],
        )
        .unwrap();
    assert!(plan.iter().any(|r| {
        r.get_string(3)
            .contains("SEARCH mission_records USING INDEX mission_due")
    }));
    assert_eq!(
        guard
            .conn
            .query(DUE, &[HOST.into(), 99_u64.into()])
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        guard
            .conn
            .query(DUE, &[HOST.into(), 100_u64.into()])
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn mission_interval_preserves_phase_and_fractional_fuel() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let interval = MissionWake::Interval {
        every_secs: 10,
        next_at_secs: 12,
    };
    let mut config = brief(interval.clone());
    config.daily_microfuel = 43200;
    db.mission_command(
        HOST,
        &command("m", "create", 0, MissionAction::Create { brief: config }),
        10,
    )
    .unwrap();
    let run = db.mission_admit(HOST, 101).unwrap().unwrap();
    db.mission_claim_launch(HOST, &run.id).unwrap();
    assert_eq!(
        db.mission(HOST, "m", 102).unwrap().unwrap().brief.wake,
        MissionWake::Interval {
            every_secs: 10,
            next_at_secs: 102
        }
    );
    db.mission_checkpoint(HOST, &checkpoint(&run.id, interval), 103)
        .unwrap();
    db.mission_settle(HOST, &run.id, Some(31), 103).unwrap();
    assert_eq!(
        db.mission(HOST, "m", 103)
            .unwrap()
            .unwrap()
            .balance_microfuel,
        0
    );
    assert_eq!(db.mission_next_due(HOST).unwrap(), Some(143));
    let mut live = db.mission(HOST, "m", 104).unwrap().unwrap();
    for now in 104..110 {
        live = db
            .mission_command(
                HOST,
                &command(
                    "m",
                    &format!("wake-{now}"),
                    live.revision,
                    MissionAction::Wake,
                ),
                now,
            )
            .unwrap();
    }
    assert_eq!(db.mission_next_due(HOST).unwrap(), Some(143));
    assert!(db.mission_admit(HOST, 142).unwrap().is_none());
    assert!(db.mission_admit(HOST, 143).unwrap().is_some());
    assert!(db.mission_admit(HOST, 143).unwrap().is_none());
}
#[test]
fn mission_launch_and_initial_task_share_a_transaction() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    let mut task = crate::tests::sample_task(&run.id, "launch", 100);
    task.state = vapor_proto::TaskState::Launching;
    task.cwd = "/project".into();
    task.host_id = Some(vapor_proto::HostId(HOST.into()));
    db.inner.lock().unwrap().conn.exec_batch("CREATE TEMP TRIGGER reject_initial BEFORE INSERT ON core_tasks BEGIN SELECT RAISE(ABORT,'unavailable'); END").unwrap();
    assert!(
        db.mission_claim_launch_with_task(HOST, &run.id, &task)
            .is_err()
    );
    assert!(
        !db.mission_run(HOST, &run.id)
            .unwrap()
            .unwrap()
            .launch_claimed
    );
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch("DROP TRIGGER reject_initial")
        .unwrap();
    assert!(
        db.mission_claim_launch_with_task(HOST, &run.id, &task)
            .unwrap()
    );
    assert_eq!(db.get_task(&run.id).unwrap(), Some(task.clone()));
    task.title = "another controller".into();
    assert!(
        !db.mission_claim_launch_with_task(HOST, &run.id, &task)
            .unwrap()
    );
    assert_eq!(db.get_task(&run.id).unwrap().unwrap().title, "launch");
    assert!(
        db.mission_passes(HOST, "m", Some(&run.id), 1)
            .unwrap()
            .is_empty()
    );
    assert!(
        db.mission_passes(HOST, "another", Some(&run.id), 1)
            .is_err()
    );
}

#[test]
fn mission_recovery_due_respects_checkpoint_and_late_receipt() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    let new = db
        .mission_due_recoveries(HOST, 100, 1)
        .unwrap()
        .pop()
        .unwrap();
    db.mission_defer_recovery(HOST, &new, 120).unwrap();
    assert_eq!(db.mission_next_recovery(HOST).unwrap(), Some(120));
    assert!(db.mission_due_recoveries(HOST, 119, 1).unwrap().is_empty());
    db.mission_retry_launches(HOST).unwrap();
    assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
    let running = db
        .mission_due_recoveries(HOST, 121, 1)
        .unwrap()
        .pop()
        .unwrap();
    db.mission_checkpoint(HOST, &checkpoint(&run.id, MissionWake::Manual), 121)
        .unwrap();
    db.mission_defer_recovery(HOST, &running, 1000).unwrap();
    assert_eq!(db.mission_next_recovery(HOST).unwrap(), Some(0));
    db.mission_settle(HOST, &run.id, None, 121).unwrap();
    let unpriced = db
        .mission_due_recoveries(HOST, 121, 1)
        .unwrap()
        .pop()
        .unwrap();
    db.mission_defer_recovery(HOST, &unpriced, 200).unwrap();
    assert_eq!(
        db.mission_due_recoveries(HOST, 200, 1).unwrap()[0].retry_count,
        1
    );
    db.mission_settle(HOST, &run.id, Some(3), 200).unwrap();
    assert!(db.mission_next_recovery(HOST).unwrap().is_none());
}

#[test]
fn mission_identifiers_round_trip_through_paths_and_cursors() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    for id in [
        "commands",
        "runs",
        "a/b",
        "Misión",
        "wrong?",
        "",
        &"x".repeat(129),
    ] {
        assert!(
            db.mission_command(
                HOST,
                &command(
                    id,
                    "create",
                    0,
                    MissionAction::Create {
                        brief: brief(MissionWake::Manual)
                    }
                ),
                100
            )
            .is_err()
        );
        assert!(db.missions(HOST, Some(id), 100, 100).is_err());
    }
    let input = command(
        "Desk_1-b",
        "create",
        0,
        MissionAction::Create {
            brief: brief(MissionWake::Manual),
        },
    );
    assert_eq!(
        db.mission_command(HOST, &input, 100).unwrap().id,
        "Desk_1-b"
    );
}

#[test]
fn mission_pause_refunds_only_before_claim_and_replays_once() {
    for action in [MissionAction::Pause, MissionAction::End] {
        for claimed in [false, true] {
            let db = VaporStore::open_in_memory(HOST).unwrap();
            let initial = create(&db, MissionWake::At { at_secs: 100 });
            let run = db.mission_admit(HOST, 100).unwrap().unwrap();
            if claimed {
                assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
            }
            let revision = db.mission(HOST, "m", 100).unwrap().unwrap().revision;
            let cmd = command("m", "stop", revision, action.clone());
            let stopped = db.mission_command(HOST, &cmd, 100).unwrap();
            assert_eq!(db.mission_command(HOST, &cmd, 100).unwrap(), stopped);
            if claimed {
                assert_eq!(stopped.active_run_id, Some(run.id));
                assert_eq!(
                    stopped.balance_microfuel,
                    initial.balance_microfuel - run.reserved_microfuel
                );
            } else {
                assert!(stopped.active_run_id.is_none());
                assert_eq!(stopped.balance_microfuel, initial.balance_microfuel);
                assert!(!db.mission_claim_launch(HOST, &run.id).unwrap());
                assert_eq!(
                    db.mission_run(HOST, &run.id)
                        .unwrap()
                        .unwrap()
                        .actual_microfuel,
                    Some(0)
                );
                assert_eq!(stopped.pending_wake, action == MissionAction::Pause);
            }
        }
    }
}

#[test]
fn mission_pause_concurrent_with_claim_respects_transaction_order() {
    let dir = crate::TestDir::new("vapor-mission-pause-race");
    let path = dir.join("pause.sqlite");
    let db = VaporStore::open(&path, HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    let id = run.id.clone();
    let other = VaporStore::open(&path, HOST).unwrap();
    let gate = Arc::new(Barrier::new(2));
    let thread_gate = gate.clone();
    let worker = std::thread::spawn(move || {
        thread_gate.wait();
        other.mission_claim_launch(HOST, &id).unwrap()
    });
    gate.wait();
    let pause = command("m", "pause", 2, MissionAction::Pause);
    let stopped = db.mission_command(HOST, &pause, 100).unwrap();
    let claimed = worker.join().unwrap();
    assert_eq!(stopped.active_run_id.is_some(), claimed);
    assert_eq!(stopped.balance_microfuel, if claimed { 10 } else { 30 });
    assert_eq!(db.mission_command(HOST, &pause, 100).unwrap(), stopped);
    assert!(db.mission_admit(HOST, 101).unwrap().is_none());
}

#[test]
fn fuel_pool_replaces_shares_atomically_without_refilling_balances() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::Manual);
    db.mission_command(
        HOST,
        &command(
            "second",
            "create-2",
            0,
            MissionAction::Create {
                brief: brief(MissionWake::Manual),
            },
        ),
        100,
    )
    .unwrap();
    let cmd = MissionPoolCommand {
        host: HOST.into(),
        request_id: "pool-once".into(),
        pool_id: "docs".into(),
        expected_revision: 0,
        daily_microfuel: 9,
        weights: std::collections::BTreeMap::from([("m".into(), 2), ("second".into(), 1)]),
    };
    let saved = db.mission_set_fuel_pool(HOST, &cmd, 100).unwrap();
    assert_eq!(db.mission_set_fuel_pool(HOST, &cmd, 200).unwrap(), saved);
    let m = db.mission(HOST, "m", 100).unwrap().unwrap();
    assert_eq!(
        (
            m.balance_microfuel,
            m.brief.daily_microfuel,
            m.funding_pool.as_deref()
        ),
        (30, 6, Some("docs"))
    );
    let mut failed = cmd.clone();
    failed.request_id = "pool-bad".into();
    failed.expected_revision = 1;
    failed.daily_microfuel = 5;
    failed.weights.insert("zzz".into(), 5);
    assert!(db.mission_set_fuel_pool(HOST, &failed, 110).is_err());
    assert_eq!(
        db.mission(HOST, "m", 110)
            .unwrap()
            .unwrap()
            .brief
            .daily_microfuel,
        6
    );
    let mut remove = cmd.clone();
    remove.request_id = "pool-clear".into();
    remove.expected_revision = 1;
    remove.weights.clear();
    assert!(db.mission_set_fuel_pool("other", &remove, 125).is_err());
    db.mission_set_fuel_pool(HOST, &remove, 125).unwrap();
    let m = db.mission(HOST, "m", 126).unwrap().unwrap();
    assert_eq!((m.brief.daily_microfuel, m.funding_pool), (0, None));
    assert!(db.mission_set_fuel_pool(HOST, &failed, 126).is_err());
}

#[test]
fn mission_events_route_a_goal_idempotently_and_keep_owner_class() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let event = MissionWake::Event {
        key: "review.posted".into(),
    };
    let mission = create(&db, event.clone());
    let signal = |id: &str, rev: u64, event_id: &str| {
        command(
            "m",
            id,
            rev,
            MissionAction::Signal {
                key: "review.posted".into(),
                event_id: event_id.into(),
            },
        )
    };
    assert!(db.mission_admit(HOST, 100).unwrap().is_none());
    let first = signal("create-event", mission.revision, "r-1");
    assert!(db.mission_command("other-host", &first, 100).is_err());
    let ready = db.mission_command(HOST, &first, 100).unwrap();
    assert_eq!(ready, db.mission_command(HOST, &first, 100).unwrap());
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
    let snapshot = db.mission_run(HOST, &run.id).unwrap().unwrap().admission;
    assert_eq!(snapshot.pending_event.unwrap().event_id, "r-1");
    // Multiple signals arriving midpass coalesce, persistent identity dedupes
    // even with fresh command IDs. Only the newest event enters next context.
    let mut rev = ready.revision + 1;
    for i in 2..=130 {
        let id = format!("r-{i}");
        rev = db
            .mission_command(HOST, &signal(&id, rev, &id), 100)
            .unwrap()
            .revision;
    }
    let mut cp = checkpoint(&run.id, event);
    cp.next_work_class = Some(WorkClass::Routine);
    cp.goals[0].work_class = Some(WorkClass::Routine);
    db.mission_checkpoint(HOST, &cp, 100).unwrap();
    db.mission_settle(HOST, &run.id, Some(1), 100).unwrap();
    let next = db.mission_admit(HOST, 100).unwrap().unwrap();
    let admission = db.mission_run(HOST, &next.id).unwrap().unwrap().admission;
    assert_eq!(admission.pass_work_class(), WorkClass::Routine);
    assert_eq!(admission.brief.work_class, WorkClass::Taste);
    assert_eq!(admission.pending_event.unwrap().event_id, "r-130");
    assert!(db.mission_admit(HOST, 101).unwrap().is_none());
    let duplicate = db
        .mission_command(HOST, &signal("repeat", 1, "r-130"), 100)
        .unwrap();
    assert!(!duplicate.pending_wake);
    let wrong = command(
        "m",
        "wrong",
        duplicate.revision,
        MissionAction::Signal {
            key: "unrelated".into(),
            event_id: "r-130".into(),
        },
    );
    assert!(db.mission_command(HOST, &wrong, 100).is_err());
}

#[test]
fn mission_unlaunched_refund_keeps_grants_without_minting_accrual() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    db.mission_admit(HOST, 100).unwrap().unwrap();
    let grant = command("m", "gift", 2, MissionAction::Grant { microfuel: 5 });
    let granted = db.mission_command(HOST, &grant, 150).unwrap();
    let pause = command("m", "pause", granted.revision, MissionAction::Pause);
    let paused = db.mission_command(HOST, &pause, 200).unwrap();
    assert_eq!(paused.balance_microfuel, 35);
    assert_eq!(db.mission_command(HOST, &pause, 204).unwrap(), paused);
}

#[test]
fn mission_measured_refund_respects_savings_cap() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    db.mission_claim_launch(HOST, &run.id).unwrap();
    db.mission_checkpoint(HOST, &checkpoint(&run.id, MissionWake::Manual), 199)
        .unwrap();
    let settled = db.mission_settle(HOST, &run.id, Some(1), 200).unwrap();
    assert_eq!(settled.balance_microfuel, 30);
}

#[test]
fn one_background_pass_per_verified_subscription_until_a_new_meter() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let first = db.mission_admit(HOST, 100).unwrap().unwrap();
    db.mission_command(
        HOST,
        &command(
            "two",
            "create-2",
            0,
            MissionAction::Create {
                brief: brief(MissionWake::At { at_secs: 100 }),
            },
        ),
        100,
    )
    .unwrap();
    let second = db.mission_admit(HOST, 100).unwrap().unwrap();
    assert!(
        db.mission_hold_capacity(HOST, &first.id, "account", 99)
            .unwrap()
    );
    assert!(
        !db.mission_hold_capacity(HOST, &second.id, "account", 99)
            .unwrap()
    );
    db.mission_claim_launch(HOST, &first.id).unwrap();
    db.mission_checkpoint(HOST, &checkpoint(&first.id, MissionWake::Manual), 102)
        .unwrap();
    db.mission_settle(HOST, &first.id, Some(14), 105).unwrap();
    assert!(
        !db.mission_hold_capacity(HOST, &second.id, "account", 105)
            .unwrap()
    );
    assert!(
        db.mission_hold_capacity(HOST, &second.id, "account", 106)
            .unwrap()
    );
    assert!(
        !db.mission_hold_capacity(HOST, &first.id, "account", 106)
            .unwrap()
    );
}

#[test]
fn mission_last_interval_occurrence_cannot_starve_other_missions() {
    let dir = crate::TestDir::new("vapor-final-interval");
    let path = dir.join("final.sqlite");
    let last = MissionWake::Interval {
        every_secs: MAX_CLOCK,
        next_at_secs: 1,
    };
    {
        let db = VaporStore::open(&path, HOST).unwrap();
        for (id, wake) in [
            ("last", last.clone()),
            ("other", MissionWake::At { at_secs: 2 }),
        ] {
            db.mission_command(
                HOST,
                &command(id, id, 0, MissionAction::Create { brief: brief(wake) }),
                0,
            )
            .unwrap();
        }
    }
    // The earlier release accepted this interval. Recovery must process the
    // persisted due row before continuing from the queue's next position.
    let db = VaporStore::open(&path, HOST).unwrap();
    let first = db.mission_admit(HOST, 2).unwrap().unwrap();
    assert_eq!(first.mission_id, "last");
    let second = db.mission_admit(HOST, 2).unwrap().unwrap();
    assert_eq!(second.mission_id, "other");
    db.mission_claim_launch(HOST, &first.id).unwrap();
    let completed = db
        .mission_checkpoint(HOST, &checkpoint(&first.id, last), 2)
        .unwrap();
    assert_eq!(completed.brief.wake, MissionWake::Manual);
    db.mission_settle(HOST, &first.id, Some(1), 2).unwrap();
    assert!(db.mission_next_due(HOST).unwrap().is_none());
}

#[test]
fn mission_late_receipt_matches_timely_price_after_cap_grant_and_reservation() {
    for (grant, start_another) in [(false, false), (true, false), (true, true)] {
        let settle = |delayed: bool| {
            let db = VaporStore::open_in_memory(HOST).unwrap();
            let original = create(&db, MissionWake::At { at_secs: 100 });
            let a = db.mission_admit(HOST, 100).unwrap().unwrap();
            db.mission_claim_launch(HOST, &a.id).unwrap();
            db.mission_checkpoint(HOST, &checkpoint(&a.id, MissionWake::Manual), 100)
                .unwrap();
            db.mission_settle(HOST, &a.id, (!delayed).then_some(2), 100)
                .unwrap();
            if grant {
                let m = db.mission(HOST, "m", 200).unwrap().unwrap();
                db.mission_command(
                    HOST,
                    &command(
                        "m",
                        "give",
                        m.revision,
                        MissionAction::Grant { microfuel: 7 },
                    ),
                    200,
                )
                .unwrap();
            }
            let mut second = None;
            if start_another {
                let m = db.mission(HOST, "m", 201).unwrap().unwrap();
                db.mission_command(
                    HOST,
                    &command("m", "again", m.revision, MissionAction::Wake),
                    201,
                )
                .unwrap();
                second = db.mission_admit(HOST, 201).unwrap();
            }
            if delayed {
                db.mission_settle(HOST, &a.id, Some(2), 201).unwrap();
            }
            let m = db.mission(HOST, "m", 201).unwrap().unwrap();
            assert_eq!(
                m.balance_microfuel,
                original.balance_microfuel + if grant { 7 } else { 0 }
                    - if second.is_some() { 20 } else { 0 }
            );
            if second.is_some() {
                let paused = db
                    .mission_command(
                        HOST,
                        &command("m", "pause", m.revision, MissionAction::Pause),
                        201,
                    )
                    .unwrap();
                assert_eq!(paused.balance_microfuel, 37);
            }
            m.balance_microfuel
        };
        assert_eq!(settle(false), settle(true));
    }
}

#[test]
fn mission_multiple_late_receipts_converge_in_either_order_after_reopen() {
    fn play(name: &str, first_price: Option<i64>, second_price: Option<i64>, reverse: bool) -> i64 {
        let dir = crate::TestDir::new(&format!("vapor-prices-{name}"));
        let path = dir.join("prices.sqlite");
        let db = VaporStore::open(&path, HOST).unwrap();
        create(&db, MissionWake::At { at_secs: 100 });
        let a = db.mission_admit(HOST, 100).unwrap().unwrap();
        db.mission_claim_launch(HOST, &a.id).unwrap();
        db.mission_checkpoint(
            HOST,
            &checkpoint(&a.id, MissionWake::At { at_secs: 101 }),
            100,
        )
        .unwrap();
        let m = db.mission_settle(HOST, &a.id, first_price, 100).unwrap();
        db.mission_command(
            HOST,
            &command(
                "m",
                "grant",
                m.revision,
                MissionAction::Grant { microfuel: 23 },
            ),
            101,
        )
        .unwrap();
        let b = db.mission_admit(HOST, 101).unwrap().unwrap();
        db.mission_claim_launch(HOST, &b.id).unwrap();
        db.mission_checkpoint(HOST, &checkpoint(&b.id, MissionWake::Manual), 103)
            .unwrap();
        db.mission_settle(HOST, &b.id, second_price, 104).unwrap();
        let rev = db.mission(HOST, "m", 106).unwrap().unwrap().revision;
        let mut policy = brief(MissionWake::Manual);
        policy.daily_microfuel = 43200;
        policy.capacity_microfuel = 24;
        db.mission_command(
            HOST,
            &command("m", "pace", rev, MissionAction::Edit { brief: policy }),
            106,
        )
        .unwrap();
        drop(db);
        let db = VaporStore::open(&path, HOST).unwrap();
        let mut prices = [(&a.id, 25), (&b.id, 3)];
        if reverse {
            prices.reverse();
        }
        for (id, price) in prices {
            db.mission_settle(HOST, id, Some(price), 110).unwrap();
        }
        let m = db.mission(HOST, "m", 111).unwrap().unwrap();
        assert!(
            db.inner
                .lock()
                .unwrap()
                .conn
                .query("SELECT 1 FROM mission_fuel_entries LIMIT 1", &[])
                .unwrap()
                .is_empty()
        );
        drop(db);
        m.balance_microfuel
    }
    let timely = play("timely", Some(25), Some(3), false);
    assert_eq!(play("forward", None, None, false), timely);
    assert_eq!(play("reverse", None, None, true), timely);
}

#[test]
fn mission_live_pass_is_visible_ahead_of_overdue_unpriced_history() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    for i in 0..10 {
        let id = format!("m{i}");
        db.mission_command(
            HOST,
            &command(
                &id,
                &id,
                0,
                MissionAction::Create {
                    brief: brief(MissionWake::At { at_secs: 100 }),
                },
            ),
            100,
        )
        .unwrap();
        let r = db.mission_admit(HOST, 100).unwrap().unwrap();
        if i < 9 {
            db.mission_claim_launch(HOST, &r.id).unwrap();
            db.mission_checkpoint(HOST, &checkpoint(&r.id, MissionWake::Manual), 100)
                .unwrap();
            db.mission_settle(HOST, &r.id, None, 100).unwrap();
        } else {
            let stored = db.mission_run(HOST, &r.id).unwrap().unwrap();
            db.mission_defer_recovery(HOST, &stored, 120).unwrap();
            let page = db.mission_due_recoveries(HOST, 120, 4).unwrap();
            assert_eq!(page[0].run.id, r.id);
            assert_eq!(page.iter().filter(|r| r.estimated_settlement).count(), 1);
        }
    }
}

#[test]
fn older_brief_editor_preserves_owner_interactive_reserve() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let mut guarded = brief(MissionWake::Manual);
    guarded.spare_capacity = Some(vapor_proto::missions::SpareCapacity {
        interactive_reserve_microfuel: 7,
        within_secs: 3600,
    });
    let old = db
        .mission_command(
            HOST,
            &command(
                "m",
                "create",
                0,
                MissionAction::Create {
                    brief: guarded.clone(),
                },
            ),
            100,
        )
        .unwrap();
    let mut edit = guarded.clone();
    edit.spare_capacity = None;
    edit.title = "Updated title".into();
    let changed = db
        .mission_command(
            HOST,
            &command(
                "m",
                "edit",
                old.revision,
                MissionAction::Edit { brief: edit },
            ),
            101,
        )
        .unwrap();
    assert_eq!(changed.brief.spare_capacity, guarded.spare_capacity);
    let disabled = db
        .mission_command(
            HOST,
            &command(
                "m",
                "disable",
                changed.revision,
                MissionAction::DisableSpareCapacity,
            ),
            102,
        )
        .unwrap();
    assert_eq!(disabled.brief.spare_capacity, None);
}

#[test]
fn removing_spare_gate_reconsiders_reserved_but_unlaunched_pass() {
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let mut b = brief(MissionWake::At { at_secs: 100 });
    b.spare_capacity = Some(vapor_proto::missions::SpareCapacity {
        interactive_reserve_microfuel: 1,
        within_secs: 60,
    });
    db.mission_command(
        HOST,
        &command("m", "create", 0, MissionAction::Create { brief: b }),
        100,
    )
    .unwrap();
    let first = db.mission_admit(HOST, 100).unwrap().unwrap();
    let edited = db
        .mission_command(
            HOST,
            &command("m", "disable", 2, MissionAction::DisableSpareCapacity),
            100,
        )
        .unwrap();
    assert!(edited.active_run_id.is_none());
    assert_eq!(edited.balance_microfuel, 30);
    let next = db.mission_admit(HOST, 100).unwrap().unwrap();
    assert_ne!(first.id, next.id);
    assert!(!db.mission_claim_launch(HOST, &first.id).unwrap());
    assert!(db.mission_claim_launch(HOST, &next.id).unwrap());
}

#[test]
fn mission_passes_list_two_passes_started_in_one_second_newest_first() {
    // Pass ids are random, so in the same second only insertion order says which is newer.
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let first = db.mission_admit(HOST, 100).unwrap().unwrap();
    // A second pass inserted later in the same second, whose id sorts lower.
    db.inner
        .lock()
        .unwrap()
        .conn
        .exec_batch(&format!(
            "UPDATE mission_runs SET id='mission-ff', settled=1 WHERE id='{}';
             INSERT INTO mission_runs(id,host,mission_id,reserve,started,brief_generation,admission)
             SELECT 'mission-00',host,mission_id,reserve,started,brief_generation,admission
             FROM mission_runs WHERE id='mission-ff';",
            first.id
        ))
        .unwrap();
    let ids =
        |page: Vec<StoredMissionRun>| page.into_iter().map(|run| run.run.id).collect::<Vec<_>>();
    assert_eq!(
        ids(db.mission_passes(HOST, "m", None, 16).unwrap()),
        ["mission-00", "mission-ff"]
    );
    assert_eq!(
        ids(db.mission_passes(HOST, "m", None, 1).unwrap()),
        ["mission-00"]
    );
    assert_eq!(
        ids(db.mission_passes(HOST, "m", Some("mission-00"), 1).unwrap()),
        ["mission-ff"]
    );
    assert!(
        db.mission_passes(HOST, "m", Some("mission-ff"), 1)
            .unwrap()
            .is_empty()
    );
    let plan = db
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            &format!(
                "EXPLAIN QUERY PLAN SELECT {RUN_COLS} FROM mission_runs WHERE host='{HOST}' AND mission_id='m'
                 ORDER BY started DESC,rowid DESC LIMIT 16"
            ),
            &[],
        )
        .unwrap()
        .iter()
        .map(|row| row.get_string(3))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("mission_pass_order") && !plan.contains("TEMP B-TREE"),
        "{plan}"
    );
    let cursor_plan = db
        .inner
        .lock()
        .unwrap()
        .conn
        .query(
            &format!(
                "EXPLAIN QUERY PLAN SELECT {RUN_COLS} FROM mission_runs WHERE host='{HOST}' AND mission_id='m'
                 AND (started,rowid)<(200,2) ORDER BY started DESC,rowid DESC LIMIT 16"
            ),
            &[],
        )
        .unwrap()
        .iter()
        .map(|row| row.get_string(3))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        cursor_plan.contains("mission_pass_order") && !cursor_plan.contains("TEMP B-TREE"),
        "{cursor_plan}"
    );
}

// spec[verify field.agents.visibility+2]
#[test]
fn forum_claim_receipts_follow_the_eligible_pass_and_leave_its_funding_untouched() {
    use vapor_proto::forum_claim::{ClaimCommand, ClaimLookup, ClaimOperation};
    let db = VaporStore::open_in_memory(HOST).unwrap();
    create(&db, MissionWake::At { at_secs: 100 });
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    let claim = ClaimCommand {
        request_id: "receipt-1".into(),
        project: "vapor".into(),
        work_item_id: format!("claim.{}.review", db.device_id()),
        expected_fence: 0,
        operation: ClaimOperation::Claim {
            title: "Review the release".into(),
            advisory_paths: vec![],
            depends_on: vec![],
            lease_secs: 60,
        },
    };
    let submit = |cmd: &ClaimCommand| db.mission_forum_claim(HOST, &run.id, cmd, || 101);
    let read = || {
        db.read_forum_claim(
            HOST,
            Some(&run.id),
            &ClaimLookup {
                project: claim.project.clone(),
                work_item_id: claim.work_item_id.clone(),
            },
            || 101,
        )
    };
    assert!(submit(&claim).is_err());
    db.mission_claim_launch(HOST, &run.id).unwrap();
    let before = read_mission(&db, 101);
    let receipt = submit(&claim).unwrap();
    assert_eq!(read().unwrap().fence, receipt.fence);
    assert_eq!(receipt.holder.as_deref(), Some(run.id.as_str()));
    assert_eq!(read_mission(&db, 101), before);
    assert_eq!(submit(&claim).unwrap(), receipt);
    let other = ClaimCommand {
        project: "other".into(),
        work_item_id: format!("claim.{}.other", db.device_id()),
        request_id: "other".into(),
        ..claim.clone()
    };
    assert!(submit(&other).is_err());
    db.person_forum_claim(HOST, &other, || 101).unwrap();
    let foreign = ClaimLookup {
        project: other.project,
        work_item_id: other.work_item_id,
    };
    assert!(db.read_forum_claim(HOST, None, &foreign, || 101).is_ok());
    assert!(
        db.read_forum_claim(HOST, Some(&run.id), &foreign, || 101)
            .is_err()
    );
    let pause = command("m", "pause", before.revision, MissionAction::Pause);
    let paused = db.mission_command(HOST, &pause, 101).unwrap();
    assert!(submit(&claim).is_err());
    assert!(read().is_err());
    assert!(db.mission_admit(HOST, 101).unwrap().is_none());
    let resume = command("m", "resume", paused.revision, MissionAction::Resume);
    let resumed = db.mission_command(HOST, &resume, 101).unwrap();
    assert_eq!(submit(&claim).unwrap(), receipt);
    assert_eq!(read().unwrap().holder, receipt.holder);
    let edit = command(
        "m",
        "edit",
        resumed.revision,
        MissionAction::Edit {
            brief: brief(MissionWake::Manual),
        },
    );
    db.mission_command(HOST, &edit, 101).unwrap();
    assert!(submit(&claim).is_err());
    assert!(read().is_err());
    assert_eq!(
        db.forum_snapshot("vapor").unwrap().tasks[0].fence,
        receipt.fence
    );
}

#[test]
fn field_memory_is_attributed_limited_and_rechecked_for_each_active_pass() {
    use vapor_proto::field_memory::*;
    let db = VaporStore::open_in_memory(HOST).unwrap();
    let start = |name: &str| {
        db.mission_command(
            HOST,
            &command(
                name,
                name,
                0,
                MissionAction::Create {
                    brief: brief(MissionWake::At { at_secs: 100 }),
                },
            ),
            100,
        )
        .unwrap();
        let run = db.mission_admit(HOST, 100).unwrap().unwrap();
        assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
        run.id
    };
    let first = start("reporter");
    let second = start("editor");
    let grant = |run: &str, readable: Vec<String>| MemoryGrant {
        project: "vapor".into(),
        run_id: run.into(),
        scope: "linux".into(),
        readable,
        quotes: vec![],
        allow_firsthand: true,
        allow_claims: true,
        max_writes: 1,
        expires_at: 200,
        retain_until: 300,
        disclosure: Some(MemoryDisclosure {
            purpose: "Review the guide".into(),
            records: vec!["observation/guide#r1".into(), "claim/first-step#r1".into()],
            quotes: vec![],
            expires_at: 190,
        }),
    };
    let write = MemoryWrite {
        project: "vapor".into(),
        scope: "linux".into(),
        reference: "observation/guide".into(),
        operation_id: "saw-guide".into(),
        expected_revision: 0,
        reported_at: None,
        effective_at: None,
        body: MemoryBody::Observation {
            text: "The exercise worked".into(),
            source: MemorySource::Firsthand,
        },
    };
    let allow = |_: &str| Ok(true);
    let act = |run: &str, req: &MemoryWrite, now: u64| {
        db.write_field_memory(HOST, Some(run), req, || now, &allow)
            .unwrap()
    };
    assert_eq!(act(&first, &write, 100), MemoryWriteResult::Unavailable);
    let g = grant(&first, vec![]);
    assert!(db.grant_field_memory(HOST, &g, || 100, &allow).unwrap());
    // Expiry during a protected-text check rolls back the write and its budget.
    let late = std::cell::Cell::new(100);
    assert_eq!(
        db.write_field_memory(HOST, Some(&first), &write, || late.get(), &|s| {
            if s == "The exercise worked" {
                late.set(200);
            }
            Ok(true)
        })
        .unwrap(),
        MemoryWriteResult::Unavailable
    );
    let receipt = act(&first, &write, 102);
    assert!(matches!(receipt, MemoryWriteResult::Saved { .. }));
    assert_eq!(act(&first, &write, 110), receipt);
    assert!(db.grant_field_memory(HOST, &g, || 110, &allow).unwrap());
    let mut extra = write.clone();
    extra.reference = "observation/second".into();
    extra.operation_id = "extra".into();
    assert_eq!(act(&first, &extra, 110), MemoryWriteResult::Unavailable);
    let reference = "observation/guide#r1".to_owned();
    let q = MemoryRead {
        project: "vapor".into(),
        reference: reference.clone(),
        effective_at: None,
        known_through: None,
        purpose: Some("Review the guide".into()),
    };
    let lookup = |run: Option<&str>, q: &MemoryRead, now: u64| {
        db.read_field_memory(HOST, run, q, || now, &allow).unwrap()
    };
    assert!(lookup(Some(&second), &q, 105).is_none());
    assert!(
        db.grant_field_memory(
            HOST,
            &grant(&second, vec![reference.clone()]),
            || 105,
            &allow
        )
        .unwrap()
    );
    let mut wrong = q.clone();
    wrong.purpose = Some("Other use".into());
    assert!(lookup(Some(&second), &wrong, 105).is_none());
    assert!(lookup(Some(&second), &q, 190).is_none());
    let late = std::cell::Cell::new(105);
    assert!(
        db.read_field_memory(HOST, Some(&second), &q, || late.get(), &|text| {
            if text == "The exercise worked" {
                late.set(191);
            }
            Ok(true)
        })
        .unwrap()
        .is_none()
    );
    // A producing pass identifier can itself become protected after the write.
    assert!(
        db.read_field_memory(HOST, None, &q, || 105, &|s| Ok(!s.contains(first.as_str())))
            .unwrap()
            .is_none()
    );
    let observer = start("observer");
    let mut read_only = grant(&observer, vec![reference.clone()]);
    read_only.max_writes = 0;
    // Expiry between validating and recording a grant must not consume the one-time slot.
    let tick = std::cell::Cell::new(105);
    assert!(
        !db.grant_field_memory(HOST, &read_only, || tick.replace(200), &allow)
            .unwrap()
    );
    assert!(
        db.grant_field_memory(HOST, &read_only, || 105, &allow)
            .unwrap()
    );
    assert!(lookup(Some(&observer), &q, 105).is_some());
    assert_eq!(act(&observer, &extra, 105), MemoryWriteResult::Unavailable);
    let private = start("private");
    let mut no_disclosure = grant(&private, vec![reference.clone()]);
    no_disclosure.disclosure = None;
    assert!(
        db.grant_field_memory(HOST, &no_disclosure, || 105, &allow)
            .unwrap()
    );
    assert!(lookup(Some(&private), &q, 105).is_none());
    let cited = lookup(Some(&second), &q, 105).unwrap();
    assert_eq!(cited.actor, "mission/reporter");
    assert_eq!(cited.producing_pass.as_deref(), Some(first.as_str()));
    let mut claim = write.clone();
    claim.reference = "claim/first-step".into();
    claim.operation_id = "review".into();
    claim.body = MemoryBody::Claim {
        proposition: "guide".into(),
        statement: "Guide works here".into(),
        evidence: vec![MemoryEdge {
            observation: reference,
            relation: Relation::Supports,
        }],
    };
    assert!(matches!(
        act(&second, &claim, 110),
        MemoryWriteResult::Saved { .. }
    ));
    let claim_q = MemoryRead {
        reference: "claim/first-step".into(),
        ..q.clone()
    };
    assert_eq!(
        lookup(Some(&second), &claim_q, 112).unwrap().actor,
        "mission/editor"
    );
    assert!(lookup(Some(&first), &claim_q, 112).is_none());
    assert!(db.revoke_field_memory(HOST, "vapor", &second).unwrap());
    assert!(lookup(Some(&second), &q, 115).is_none());
    let mut search = vapor_proto::field_evidence::EvidenceSearch {
        lookup_id: None,
        order: Default::default(),
        project: q.project.clone(),
        pins: vec![q.reference.clone()],
        text: None,
        links_to: None,
        purpose: q.purpose.clone(),
        known_through: None,
        effective_at: None,
        offset: 0,
    };
    let search_at = |run: Option<&str>, query: &_, initial, delivery| {
        let clock = std::cell::Cell::new(initial);
        db.search_field_memory(HOST, run, query, || clock.replace(delivery), &allow)
            .unwrap()
    };
    assert_eq!(
        search_at(Some(&first), &search, 189, 189)
            .unwrap()
            .rows
            .len(),
        1
    );
    // The first pass can see its own observation. Its grant names the other
    // pass's claim for disclosure but gives it no permission to read that claim.
    search.pins.push("claim/first-step#r1".into());
    let page = |q: &_| serde_json::to_vec(&search_at(Some(&first), q, 189, 189).unwrap()).unwrap();
    let hidden = page(&search);
    search.pins[1] = "claim/absent#r1".into();
    assert_eq!(hidden, page(&search));
    search.pins.pop();
    assert!(search_at(Some(&first), &search, 189, 190).is_none());
    assert!(lookup(Some(&first), &q, 200).is_none());
    assert!(search_at(None, &search, 299, 300).is_none());
    // A nonmatching pin reaching its own retention deadline cannot change a page.
    search.text = Some("a different result".into());
    assert!(search_at(None, &search, 299, 300).unwrap().rows.is_empty());
    search.order = vapor_proto::field_evidence::EvidenceOrder::Relevance;
    search.text = Some("exercise".into());
    assert_eq!(
        search_at(Some(&first), &search, 189, 189)
            .unwrap()
            .rows
            .len(),
        1
    );
    assert!(search_at(Some(&first), &search, 189, 190).is_none());
    assert!(search_at(None, &search, 299, 300).unwrap().rows.is_empty());
    // Expiry during final validation must still suppress the ranked row.
    let ticks = std::cell::RefCell::new([189, 189, 190].into_iter());
    let result = db
        .search_field_memory(
            HOST,
            Some(&first),
            &search,
            || {
                ticks
                    .borrow_mut()
                    .next()
                    .expect("one observation per handoff stage")
            },
            &allow,
        )
        .unwrap();
    assert!(result.is_none());
    assert!(lookup(None, &claim_q, 299).is_some());
    assert!(lookup(None, &claim_q, 300).is_none());
    assert!(lookup(None, &q, 300).is_none());
}

#[test]
fn completed_pass_cannot_reappear_after_restoring_a_primary_only_field_snapshot() {
    use vapor_proto::field_memory::*;
    let dir = std::env::temp_dir().join(format!(
        "vapor-field-pass-restore-{}",
        crate::mission_shadow::mint_id(1).unwrap()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("store.db");
    let db = VaporStore::open(&path, HOST).unwrap();
    let wake = MissionWake::At { at_secs: 100 };
    create(&db, wake.clone());
    let run = db.mission_admit(HOST, 100).unwrap().unwrap();
    assert!(db.mission_claim_launch(HOST, &run.id).unwrap());
    let grant = MemoryGrant {
        project: "vapor".into(),
        run_id: run.id.clone(),
        scope: "guide".into(),
        readable: vec![],
        quotes: vec![],
        allow_firsthand: true,
        allow_claims: false,
        max_writes: 2,
        expires_at: 200,
        retain_until: 300,
        disclosure: None,
    };
    assert!(
        db.grant_field_memory(HOST, &grant, || 101, &|_| Ok(true))
            .unwrap()
    );
    let write = MemoryWrite {
        project: "vapor".into(),
        scope: "guide".into(),
        operation_id: "first".into(),
        reference: "observation/report".into(),
        expected_revision: 0,
        reported_at: None,
        effective_at: None,
        body: MemoryBody::Observation {
            text: "The guide opened".into(),
            source: MemorySource::Firsthand,
        },
    };
    let act = |s: &VaporStore| {
        s.write_field_memory(HOST, Some(&run.id), &write, || 110, &|_| Ok(true))
            .unwrap()
    };
    assert!(matches!(act(&db), MemoryWriteResult::Saved { .. }));
    drop(db);
    let saved = std::fs::read(&path).unwrap();
    let db = VaporStore::open(&path, HOST).unwrap();
    db.mission_checkpoint(HOST, &checkpoint(&run.id, wake), 115)
        .unwrap();
    db.mission_settle(HOST, &run.id, Some(0), 116).unwrap();
    assert_eq!(act(&db), MemoryWriteResult::Unavailable);
    drop(db);
    std::fs::write(&path, saved).unwrap();
    let restored = VaporStore::open(&path, HOST).unwrap();
    assert_eq!(act(&restored), MemoryWriteResult::Unavailable);
    drop(restored);
    std::fs::remove_dir_all(dir).unwrap();
}
mod fuel_window;
mod mailbox_wait;

#[test]
fn a_checkpoint_reminder_claims_one_current_unchanged_pass_and_never_supersedes_a_person() {
    fn admitted() -> (VaporStore, MissionRun) {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        create(&db, MissionWake::At { at_secs: 100 });
        let run = db.mission_admit(HOST, 100).unwrap().unwrap();
        db.mission_claim_launch(HOST, &run.id).unwrap();
        (db, run)
    }
    let (db, run) = admitted();
    let claim = |host: &str, id: &str, ended: u64| {
        db.checkpoint_reminder(
            ReminderCheck {
                host,
                run: id,
                ended_at_ms: ended,
                step: ReminderStep::Claim("proof"),
            },
            || Ok(102_000),
            |_| true,
            || Ok(true),
        )
        .unwrap()
    };
    assert!(!claim("another", &run.id, 101_000));
    assert!(!claim(HOST, "missing-pass", 101_000));
    assert!(!claim(HOST, &run.id, 100_000));
    assert!(!claim(HOST, &run.id, 102_001));
    assert!(claim(HOST, &run.id, 101_000));
    assert!(!claim(HOST, &run.id, 101_001));
    assert!(
        db.mission_run(HOST, &run.id)
            .unwrap()
            .unwrap()
            .checkpoint
            .is_none()
    );
    let recheck = |expected: &str, current| {
        db.checkpoint_reminder(
            ReminderCheck {
                host: HOST,
                run: &run.id,
                ended_at_ms: 101_000,
                step: ReminderStep::Recheck(expected),
            },
            || Ok(102_000),
            |_| current,
            || panic!("no second write"),
        )
        .unwrap()
    };
    assert!(recheck("proof", true));
    assert!(!recheck("other", true));
    assert!(!recheck("proof", false));
    let revalidated = std::cell::Cell::new(false);
    assert!(
        !db.checkpoint_reminder(
            ReminderCheck {
                host: HOST,
                run: &run.id,
                ended_at_ms: 101_000,
                step: ReminderStep::Recheck("proof")
            },
            || {
                assert!(revalidated.get());
                Ok(162_000)
            },
            |_| {
                revalidated.set(true);
                true
            },
            || panic!("expired")
        )
        .unwrap()
    );
    for case in [
        "pause and resume",
        "ask",
        "committed mailbox",
        "checkpoint",
        "prior marker",
    ] {
        let (db, run) = admitted();
        match case {
            "pause and resume" => {
                let revision = read_mission(&db, 101).revision;
                for (offset, command_id, action) in [
                    (0, "pause", MissionAction::Pause),
                    (1, "resume", MissionAction::Resume),
                ] {
                    db.mission_command(
                        HOST,
                        &command("m", command_id, revision + offset, action),
                        101,
                    )
                    .unwrap();
                }
            }
            "ask" => {
                db.mission_ask_question(HOST, &run.id, "Which sample?", 101)
                    .unwrap();
            }
            "committed mailbox" => {
                let content = serde_json::from_value(serde_json::json!({
                    "kind":"needs_you", "need":"question", "urgency":"active",
                    "origin":{"how":"declared","signal":"agent"}, "title":"Choose a fixture",
                    "refs":{"session":run.id}
                }))
                .unwrap();
                let writer = crate::notifications::Write {
                    host: HOST,
                    writer: "user",
                    request_id: None,
                    trust: vapor_events::Trust::Internal,
                    now: vapor_events::Timestamp::from_millis(101_000),
                };
                db.open_notification(writer, "ntf_fixture", "question-key", content)
                    .unwrap()
                    .unwrap();
            }
            "checkpoint" => {
                db.mission_checkpoint(HOST, &checkpoint(&run.id, MissionWake::Manual), 101)
                    .unwrap();
            }
            _ => {}
        }
        let claimed = db
            .checkpoint_reminder(
                ReminderCheck {
                    host: HOST,
                    run: &run.id,
                    ended_at_ms: 101_000,
                    step: ReminderStep::Claim("proof"),
                },
                || Ok(102_000),
                |_| true,
                || {
                    assert_eq!(
                        case, "prior marker",
                        "a retired pass cannot touch its external witness"
                    );
                    Ok(false)
                },
            )
            .unwrap();
        assert!(!claimed, "{case}");
    }
}

#[test]
fn latest_mission_summary_requires_current_consent_and_never_enters_the_journal() {
    for (source, claude_only, since, accepted) in [
        ("all", false, 98, true),
        ("all", true, 100, false),
        ("claude", false, 98, false),
        ("claude", true, 98, true),
        ("off", false, 98, false),
    ] {
        let db = VaporStore::open_in_memory(HOST).unwrap();
        if source != "off" {
            db.set_auto_summary(HOST, source, 10, 1, since).unwrap();
        }
        create(&db, MissionWake::At { at_secs: 100 });
        let run = db.mission_admit(HOST, 100).unwrap().unwrap();
        db.mission_claim_launch(HOST, &run.id).unwrap();
        let mut input = checkpoint(&run.id, MissionWake::Manual);
        input.result = format!("{}\nWhich draft should ship?", "Evidence. ".repeat(4096));
        let summary = "Both drafts passed. Which draft should ship?";
        let mut wire = serde_json::to_value(&input).unwrap();
        wire["summary"] = serde_json::json!(summary);
        let incoming: MissionCheckpoint = serde_json::from_value(wire).unwrap();
        db.mission_checkpoint_from_pass(HOST, &incoming, claude_only, 101)
            .unwrap();
        let view = read_mission(&db, 101);
        assert_eq!(view.last_summary.as_deref(), accepted.then_some(summary));
        assert_eq!(view.last_result, Some(input.result.clone()));
        if source != "off" {
            let saved = db.set_auto_summary(HOST, source, 10, 1, 101).unwrap();
            assert_eq!(saved.since, since);
            assert_eq!(read_mission(&db, 101).last_summary, view.last_summary);
        }
        assert_eq!(
            db.mission_run(HOST, &run.id).unwrap().unwrap().checkpoint,
            Some(input)
        );
        db.mission_settle(HOST, &run.id, Some(1), 101).unwrap();
        for (key, action, status) in [
            ("pause", MissionAction::Pause, MissionStatus::Paused),
            ("end", MissionAction::End, MissionStatus::Ended),
        ] {
            let revision = read_mission(&db, 101).revision;
            db.mission_command(HOST, &command("m", key, revision, action), 101)
                .unwrap();
            let settled = read_mission(&db, 101);
            assert_eq!(settled.status, status);
            assert_eq!(settled.last_summary.as_deref(), accepted.then_some(summary));
            assert_eq!(read_mission(&db, 101), settled);
            assert!(!settled.pending_wake);
            assert!(db.mission_admit(HOST, 101).unwrap().is_none());
        }
        db.set_auto_summary(HOST, "off", 0, 0, 102).unwrap();
        assert!(read_mission(&db, 102).last_summary.is_none());
        db.set_auto_summary(HOST, "all", 10, 1, 103).unwrap();
        db.mission_checkpoint_from_pass(HOST, &incoming, claude_only, 104)
            .unwrap();
        assert!(read_mission(&db, 104).last_summary.is_none());
    }
}
