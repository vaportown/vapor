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
