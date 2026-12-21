// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;

fn claimed(state: &DaemonState, pid: u32, checkpoint: bool) -> MissionRun {
    let host = &state.host_id().0;
    let db = state.vapor_store().unwrap();
    let home = state.effective_home_dir();
    let create = serde_json::from_value(json!({
        "host":host,"mission_id":"guide","request_id":"new","expected_revision":0,
        "action":{"kind":"create","brief":{"title":"Guide","project":"sample","cwd":home,
            "instructions":"Review the guide","work_class":"routine","daily_microfuel":0,
            "capacity_microfuel":100,"estimate_microfuel":40,"wake":{"kind":"at","at_secs":100}}}
    }))
    .unwrap();
    db.mission_command(host, &create, 100).unwrap();
    let run = db.mission_admit(host, 100).unwrap().unwrap();
    assert!(db.mission_claim_launch(host, &run.id).unwrap());
    mission_receipts::prepare(&home, &run.id).unwrap();
    mission_receipts::claim_wrapper(&home, &run.id, pid).unwrap();
    if checkpoint {
        let saved = MissionCheckpoint {
            run_id: run.id.clone(),
            result: "Reviewed the guide.".into(),
            summary: None,
            goals: vec![],
            next_wake: MissionWake::Event {
                key: "publish".into(),
            },
            next_work_class: Some(WorkClass::Taste),
        };
        db.mission_checkpoint(host, &saved, 101).unwrap();
    }
    run
}

async fn first_pass(state: &DaemonState) -> Value {
    let mut local = None;
    for direct in [true, false] {
        let response = routes(direct)
            .with_state(state.clone())
            .oneshot(
                Request::get("/v1/missions/guide/passes?limit=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let data: Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let pass = data["passes"][0].clone();
        if let Some(expected) = &local {
            assert_eq!(expected, &pass, "the relay must show the same pass");
        }
        local = Some(pass);
    }
    local.unwrap()
}

// spec[verify mission.fuel.stop]
#[tokio::test]
async fn fuel_stop_recovery_reads_the_committed_crossing_and_preserves_newer_wakes() {
    let home = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
    let host = &state.host_id().0;
    let db = state.vapor_store().unwrap();
    let run = claimed(&state, std::process::id(), false);
    let stale = db.mission_run(host, &run.id).unwrap().unwrap();
    let mut edit = db.mission(host, "guide", 100).unwrap().unwrap();
    edit.brief.wake = MissionWake::At { at_secs: 800 };
    db.mission_command(
        host,
        &MissionCommand {
            request_id: "changed".into(),
            host: host.clone(),
            mission_id: edit.id,
            expected_revision: edit.revision,
            action: MissionAction::Edit {
                brief: edit.brief.clone(),
            },
        },
        101,
    )
    .unwrap();
    // The pass reserved 40. Even spending exactly the available 100 is allowed.
    let crosses = |amount| {
        db.mission_request_fuel_stop(
            host,
            &run.id,
            &MeasuredFuel::new(amount, None).unwrap(),
            102,
        )
        .unwrap()
    };
    assert!(!crosses(100));
    assert!(crosses(101));
    // The host can restart after recording the crossing, before the wrapper
    // sees a stop marker. Recovery cannot rely on its original snapshot.
    mission_receipts::finish_wrapper(home.path(), &run.id, std::process::id(), false).unwrap();
    state.reconcile_mission(&db, &stale, 103).await.unwrap();
    let m = db.mission(host, "guide", 103).unwrap().unwrap();
    assert_eq!(m.brief.wake, edit.brief.wake);
    assert_eq!(m.balance_microfuel, -1);
    let result = m.last_result.unwrap();
    assert!(result.starts_with("Vapor requested a stop"), "{result}");
    assert!(result.contains("fuel budget"));
    assert!(result.contains("before recording its checkpoint"));
    assert!(!result.contains("40"));
    let pass = first_pass(&state).await;
    assert_eq!(pass["state"], "estimated");
    assert_eq!(pass["fuel_stop_requested"], true);
    assert_eq!(pass["checkpoint"]["result"], result);
    assert_eq!(pass["checkpoint"]["next_wake"]["kind"], "manual");
    state.reconcile_mission(&db, &stale, 104).await.unwrap();
    assert_eq!(
        db.mission(host, "guide", 104).unwrap().unwrap().revision,
        m.revision
    );
}

// spec[verify mission.fuel.stop]
#[tokio::test]
async fn fuel_stop_history_survives_pricing_without_replacing_old_results() {
    for (checkpoint, stop) in [(true, true), (false, true), (false, false)] {
        let home = tempfile::tempdir().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
        let host = &state.host_id().0;
        let db = state.vapor_store().unwrap();
        let run = claimed(&state, std::process::id(), checkpoint);
        if stop {
            let charge = MeasuredFuel::new(101, None).unwrap();
            assert!(
                db.mission_request_fuel_stop(host, &run.id, &charge, 101)
                    .unwrap()
            );
            mission_receipts::request_fuel_stop(home.path(), &run.id).unwrap();
        }
        assert_eq!(first_pass(&state).await["fuel_stop_requested"], stop);
        mission_receipts::finish_wrapper(home.path(), &run.id, std::process::id(), false).unwrap();
        if !checkpoint {
            // Earlier hosts recorded this same text for both exits.
            db.mission_checkpoint(host, &MissionCheckpoint {
                run_id: run.id.clone(),
                result: "The session exited before recording its checkpoint. Review the session before waking this Mission.".into(),
                summary: None, goals: vec![], next_wake: MissionWake::Manual, next_work_class: None,
            }, 102).unwrap();
        }
        let saved = db.mission_run(host, &run.id).unwrap().unwrap();
        // Even the control has a negative final balance. Price alone cannot prove a stop.
        db.mission_settle(host, &run.id, Some(125), 103).unwrap();
        let before = db.mission(host, "guide", 104).unwrap().unwrap();
        let pass = first_pass(&state).await;
        assert_eq!(pass["state"], "measured");
        assert_eq!(pass["actual_microfuel"], 125);
        assert_eq!(pass["fuel_stop_requested"], stop);
        assert_eq!(pass["checkpoint"], json!(saved.checkpoint));
        assert_eq!(pass["checkpoint"]["result"], json!(before.last_result));
        assert_eq!(db.mission(host, "guide", 104).unwrap().unwrap(), before);
    }
}

// spec[verify mission.supervision.lost-observed] spec[verify mission.end.no-start-while-ending]
#[tokio::test]
async fn lost_wrapper_recovers_once_without_rex_or_a_second_pass() {
    for (action, status) in [
        (MissionAction::End, MissionStatus::Ended),
        (MissionAction::Pause, MissionStatus::Paused),
    ] {
        let home = tempfile::tempdir().unwrap();
        let state =
            DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
        let host = &state.host_id().0;
        let db = state.vapor_store().unwrap();
        let run = claimed(&state, i32::MAX as u32, true);
        let before = db.mission(host, "guide", 102).unwrap().unwrap();
        db.mission_command(
            host,
            &MissionCommand {
                request_id: "stop".into(),
                host: host.clone(),
                mission_id: before.id.clone(),
                expected_revision: before.revision,
                action,
            },
            102,
        )
        .unwrap();
        let stale = db.mission_run(host, &run.id).unwrap().unwrap();
        state.mission_tick(103).await.unwrap();
        let recovered = db.mission(host, "guide", 103).unwrap().unwrap();
        assert_eq!(recovered.active_run_id, None);
        assert_eq!(recovered.status, status);
        assert!(!recovered.pending_wake);
        assert_eq!(recovered.last_result, before.last_result);
        assert_eq!(recovered.brief.wake, before.brief.wake);
        assert_eq!(recovered.balance_microfuel, 60);
        assert!(
            db.mission_run(host, &run.id)
                .unwrap()
                .unwrap()
                .estimated_settlement
        );
        state.reconcile_mission(&db, &stale, 104).await.unwrap();
        state.mission_tick(104).await.unwrap();
        assert_eq!(db.mission(host, "guide", 104).unwrap().unwrap(), recovered);
        assert_eq!(db.mission_runs(host, None, 8).unwrap().len(), 1);
        assert_eq!(
            db.mission_settle(host, &run.id, Some(15), 105)
                .unwrap()
                .balance_microfuel,
            85
        );
    }
}

// spec[verify mission.restart.rebuild-from-records]
#[tokio::test]
async fn lost_wrapper_before_checkpoint_keeps_the_charge_and_requests_review() {
    let home = tempfile::tempdir().unwrap();
    let state =
        DaemonState::new(Default::default(), None, None).with_home_dir(home.path().to_owned());
    let run = claimed(&state, i32::MAX as u32, false);
    let host = &state.host_id().0;
    let db = state.vapor_store().unwrap();
    state.mission_tick(600).await.unwrap();
    let m = db.mission(host, "guide", 600).unwrap().unwrap();
    assert!(m.active_run_id.is_none() && !m.pending_wake);
    assert_eq!(m.balance_microfuel, 60);
    assert_eq!(m.brief.wake, MissionWake::Manual);
    assert!(
        m.last_result
            .unwrap()
            .contains("before recording its checkpoint")
    );
    assert!(
        db.mission_run(host, &run.id)
            .unwrap()
            .unwrap()
            .estimated_settlement
    );
}

// spec[verify mission.supervision.unknown-no-restart]
#[tokio::test]
async fn rex_exit_cannot_settle_a_live_wrapper() {
    let home = tempfile::tempdir().unwrap();
    let rex = home.path().join("rex");
    vapor_test_support::write_executable(&rex, "#!/bin/sh\necho '{\"last_exit\": 0}'\n", 0o700);
    let state = DaemonState::new(Default::default(), None, None)
        .with_home_dir(home.path().to_owned())
        .with_rex_client(std::sync::Arc::new(crate::CliRexClient::with_binary(rex)));
    let run = claimed(&state, std::process::id(), false);
    mission_receipts::record_rex(home.path(), &run.id, "a", "b").unwrap();
    let host = &state.host_id().0;
    let db = state.vapor_store().unwrap();
    state.mission_tick(600).await.unwrap();
    let m = db.mission(host, "guide", 600).unwrap().unwrap();
    assert_eq!(m.active_run_id, Some(run.id));
    assert!(m.last_result.is_none());
}
