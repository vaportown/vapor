// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.stop] Exercise two active missions in different folders
//! through the scheduler and the real store without using a live client.

use super::*;
use crate::home::missions::findings::route;
use vapor_proto::missions::{
    Disposition, Edit, Priority,
    repairs::{Alert, RouteAction, Stage as RepairStage},
};

fn pair() -> (Bed, String, String) {
    let bed = Bed::new();
    let source = bed.start("Report uploads");
    let owner = bed.start("Fix uploads");
    let folder = bed.home.path().join("repairs");
    std::fs::create_dir_all(&folder).unwrap();
    bed.db()
        .edit_mission(
            &owner,
            &Edit {
                folder: Some(folder.to_string_lossy().into()),
                ..Edit::default()
            },
            Author::Person,
            None,
            bed.now(),
        )
        .unwrap();
    assert_ne!(bed.mission(&source).0.folder, bed.mission(&owner).0.folder);
    (bed, source, owner)
}

fn change(b: &Bed, id: &str, act: Act) {
    assert!(b.desk.changes(id, b.clock(), false, |view| {
        Some(view.act(&Author::Chat, &act).unwrap().0)
    }));
}

fn report(b: &Bed, id: &str, key: &str, priority: Priority) {
    change(
        b,
        id,
        Act::Finding {
            key: key.into(),
            priority: Some(priority),
            title: Some("Retry upload".into()),
            state: Disposition::Reported,
            detail: "Test one retry.".into(),
        },
    );
}

fn sweep(b: &Bed, disabled: &[&str]) {
    let db = b.db();
    let all = snapshots(db.managed_missions().unwrap());
    b.desk
        .follow_repairs(&db, &all, |id| disabled.contains(&id), b.clock());
}

#[test]
fn urgent_findings_arrive_once_after_a_restart_and_new_reports_follow() {
    let (mut b, source, owner) = pair();
    for n in 0..4 {
        report(&b, &source, &format!("upload-{n}"), Priority::P1);
    }
    report(&b, &source, "upload-later", Priority::P2);
    report(&b, &source, "reader", Priority::P0);
    let route_for_uploads = |b: &Bed, action| {
        route(&b.db(), &source, &owner, "upload-", action, b.now())
            .unwrap()
            .1
    };
    sweep(&b, &[]);
    assert!(b.mission(&owner).1.findings.is_empty());
    assert!(route_for_uploads(&b, RouteAction::Accept));
    sweep(&b, &[&owner]);
    assert!(b.mission(&owner).1.findings.is_empty());
    // The unavailable receiver prompted an early review on the report.
    // Recovery must not buy the receiver a fresh day.
    let due = b.mission(&source).1.repair_deadline();
    assert_eq!(due, Some(T0));
    b.restart();
    sweep(&b, &[]);
    let (report_row, manager) = b.mission(&source);
    let (repair_row, target) = b.mission(&owner);
    assert_eq!(report_row.status, Status::Active);
    assert_eq!(repair_row.status, Status::Active);
    assert_eq!(target.findings.len(), 4);
    for (key, finding) in &target.findings {
        assert_eq!(finding.from.as_deref(), Some(source.as_str()));
        assert_eq!(finding.state, Disposition::Open);
        assert_eq!(manager.findings[key].to.as_deref(), Some(owner.as_str()));
    }
    assert!(target.workers.is_empty());
    assert!(manager.findings["reader"].to.is_none());
    assert!(manager.findings["upload-later"].to.is_none());
    assert_eq!(target.repair_deadline(), due);
    b.restart();
    sweep(&b, &[]);
    for id in [&owner, &source] {
        assert_eq!(
            b.log(id, EntryKind::Decision)
                .iter()
                .filter(|line| line.contains("upload-0, upload-1"))
                .count(),
            1
        );
    }
    b.clients([
        says("Review the current receipts.", T0 + DAY, json!([])),
        says("Check the repair.", T0 + DAY, json!([])),
    ]);
    b.wait(31);
    assert_eq!(b.turns().len(), 2);
    assert_eq!(b.mission(&owner).1.repair_deadline(), Some(b.now() + DAY));
    report(&b, &source, "upload-new", Priority::P0);
    b.desk.look(b.clock()).unwrap();
    assert_eq!(b.mission(&owner).1.findings.len(), 5);
    assert!(route_for_uploads(&b, RouteAction::Remove));
    report(&b, &source, "upload-other", Priority::P1);
    sweep(&b, &[]);
    assert_eq!(b.mission(&owner).1.findings.len(), 5);
}

#[test]
fn revocation_and_brief_edits_win_against_an_old_snapshot() {
    let (b, source, owner) = pair();
    let db = b.db();
    report(&b, &source, "upload", Priority::P0);
    let enroll = |action| route(&db, &source, &owner, "*", action, b.now()).unwrap().1;
    assert!(enroll(RouteAction::Accept));
    let before = db.managed_missions().unwrap();
    let a = b.mission(&source).0;
    let other = b.mission(&owner).0;
    assert!(enroll(RouteAction::Remove));
    assert!(
        !db.accept_routed_findings(&a, &other, b.now(), |_, _| panic!("stale route"))
            .unwrap()
    );
    b.desk
        .follow_repairs(&db, &snapshots(before), |_| false, b.clock());
    assert!(b.mission(&owner).1.findings.is_empty());
    assert!(enroll(RouteAction::Accept));
    db.edit_mission(
        &owner,
        &Edit {
            brief: Some("New purpose.".into()),
            ..Default::default()
        },
        Author::Person,
        None,
        b.now(),
    )
    .unwrap();
    sweep(&b, &[]);
    let progress = &b.mission(&source).1.follow_up.progress["upload"];
    assert_eq!(progress.alert, Some(Alert::ChangedBrief));
    assert!(b.mission(&owner).1.findings.is_empty());
    assert!(enroll(RouteAction::Accept));
    sweep(&b, &[]);
    assert_eq!(b.mission(&owner).1.findings.len(), 1);
}

#[test]
fn linked_pr_actions_wake_the_owner_without_repeating_or_verifying() {
    let (mut b, source, owner) = pair();
    let db = b.db();
    report(&b, &source, "upload", Priority::P1);
    route(&db, &source, &owner, "*", RouteAction::Accept, b.now()).unwrap();
    sweep(&b, &[]);
    let url = "https://github.com/example/docs/pull/9";
    change(
        &b,
        &owner,
        Act::Repair {
            key: "upload".into(),
            stage: RepairStage::Review,
            detail: "Restore the interruption test.".into(),
            pr: Some(url.into()),
        },
    );
    let host = b.desk.state.host_id().0.clone();
    let mut record: vapor_proto::TrackedPrRecord = serde_json::from_value(json!({
        "id":"test-pr", "repo":"example/docs", "pr":9, "url":url, "kind":"internal", "state":"open",
        "created_at_secs":T0,"updated_at_secs":T0,"checks_failed":true
    }))
    .unwrap();
    record = db.tracked_pr_upsert(&host, &record).unwrap();
    sweep(&b, &[]);
    let status = |b: &Bed| b.mission(&owner).1.follow_up.progress["upload"].clone();
    assert_eq!(status(&b).alert, Some(Alert::ChecksFailed));
    let receipts = |b: &Bed| {
        let (row, report) = b.mission(&source);
        repairs::receipts(&b.db(), &row, &report)
    };
    let active = receipts(&b);
    assert_eq!(active["upload"].state, Disposition::Open);
    assert_eq!(active["upload"].stage, Some(RepairStage::Review));
    assert_eq!(active["upload"].alert, Some(Alert::ChecksFailed));
    let status_only = serde_json::to_string(&active).unwrap();
    assert!(!status_only.contains("interruption") && !status_only.contains(url));
    assert_eq!(status(&b).review_at, Some(b.now()));
    let revision = b.mission(&owner).0.revision;
    sweep(&b, &[]);
    assert_eq!(b.mission(&owner).0.revision, revision);
    b.restart();
    record.state = "merged".into();
    b.db().tracked_pr_save(&record).unwrap();
    sweep(&b, &[]);
    assert_eq!(status(&b).alert, Some(Alert::Merged));
    assert_eq!(
        b.mission(&owner).1.findings["upload"].state,
        Disposition::Open
    );
    change(
        &b,
        &owner,
        Act::Finding {
            key: "upload".into(),
            title: None,
            priority: None,
            state: Disposition::Verified,
            detail: "Replayed two pages on the merged build.".into(),
        },
    );
    b.db()
        .set_mission(&host, &owner, MissionAct::Archive, b.now())
        .unwrap();
    sweep(&b, &[]);
    assert_eq!(
        b.mission(&source).1.follow_up.progress["upload"].alert,
        None
    );
    assert_eq!(b.mission(&owner).1.repair_deadline(), None);
    let current = receipts(&b);
    assert_eq!(current["upload"].state, Disposition::Verified);
    assert_eq!(current["upload"].stage, None);
    assert_eq!(current["upload"].alert, None);
    let (row, mut report) = b.mission(&source);
    report.findings.get_mut("upload").unwrap().title = "Different work".into();
    assert!(repairs::receipts(&b.db(), &row, &report).is_empty());
}

#[test]
fn a_hold_after_acceptance_is_visible_without_either_losing_or_duplicating_the_owner() {
    let (b, source, owner) = pair();
    report(&b, &source, "upload", Priority::P1);
    route(&b.db(), &source, &owner, "*", RouteAction::Accept, b.now()).unwrap();
    sweep(&b, &[]);
    let read = || b.mission(&source).1;
    sweep(&b, &[&owner]);
    assert_eq!(
        read().follow_up.progress["upload"].alert,
        Some(Alert::Unavailable)
    );
    assert_eq!(read().findings["upload"].to.as_ref(), Some(&owner));
    sweep(&b, &[]);
    assert_eq!(read().follow_up.progress["upload"].alert, None);
    assert_eq!(read().repair_deadline(), None);
    assert_eq!(b.mission(&owner).1.findings.len(), 1);
}

#[test]
fn competing_reports_cannot_overwrite_the_same_key_or_block_an_independent_acceptance() {
    let (b, first, owner) = pair();
    let second = b.start("Report retries");
    for source in [&first, &second] {
        report(&b, source, "upload", Priority::P1);
        route(&b.db(), source, &owner, "*", RouteAction::Accept, b.now()).unwrap();
    }
    report(&b, &second, "independent", Priority::P0);
    for _ in 0..3 {
        sweep(&b, &[]);
    }
    let receiving = b.mission(&owner).1;
    let won = receiving.findings["upload"].from.as_ref().unwrap();
    let lost = if won == &first { &second } else { &first };
    assert_eq!(receiving.findings.len(), 2);
    assert_eq!(
        receiving.findings["independent"].from.as_ref(),
        Some(&second)
    );
    assert_eq!(
        b.mission(won).1.findings["upload"].to.as_ref(),
        Some(&owner)
    );
    let remaining = b.mission(lost).1;
    assert!(remaining.findings["upload"].to.is_none());
    assert_eq!(
        remaining.follow_up.progress["upload"].alert,
        Some(Alert::Collision)
    );
}

#[test]
fn an_active_owner_can_finish_one_pass_and_still_receive_the_next_finding() {
    let (b, source, owner) = pair();
    route(
        &b.db(),
        &source,
        &owner,
        "upload",
        RouteAction::Accept,
        b.now(),
    )
    .unwrap();
    let response = json!({
        "status": "No repairs are waiting.",
        "next_check": rfc3339(T0 + DAY),
        "done": true, "totals": {"p0":0, "p1":0}, "actions": []
    });
    let finished = ends_with(&response.to_string().into());
    b.clients([finished.clone(), finished]);
    b.wait(120);
    let row = b.mission(&owner).0;
    assert!(row.done && row.status == Status::Active && row.auto_stop.is_none());
    report(&b, &source, "upload-new", Priority::P1);
    sweep(&b, &[]);
    let (row, manager) = b.mission(&owner);
    assert!(!row.done && row.status == Status::Active);
    assert_eq!(manager.findings["upload-new"].state, Disposition::Open);
    assert_eq!(row.check_at, Some(b.now()));
    assert_eq!(row.run_at, None);
}

#[test]
fn an_interrupted_second_receipt_loses_neither_work_nor_authority() {
    let (mut b, source, owner) = pair();
    report(&b, &source, "upload", Priority::P0);
    let raw =
        vapor_store::sqlite_ffi::open_raw_for_tests(b.desk.state.database_path().unwrap()).unwrap();
    // Interrupt after the report has changed but before the receiver can acknowledge it.
    let interrupt = || {
        raw.execute_batch(&format!(
            "CREATE TRIGGER interrupted BEFORE INSERT ON mission_log
         WHEN NEW.mission_id='{owner}'
         BEGIN SELECT RAISE(ABORT, 'receipt interrupted'); END;"
        ))
        .unwrap()
    };
    let resume = || raw.execute_batch("DROP TRIGGER interrupted").unwrap();
    let enroll = |b: &Bed| route(&b.db(), &source, &owner, "up", RouteAction::Accept, b.now());
    let before = (b.mission(&source), b.mission(&owner));
    interrupt();
    assert!(enroll(&b).is_err());
    assert_eq!((b.mission(&source), b.mission(&owner)), before);
    resume();
    assert!(enroll(&b).unwrap().1);
    let accepted = (b.mission(&source).0.last_line, b.mission(&owner));
    interrupt();
    sweep(&b, &[]);
    let (row, failed) = b.mission(&source);
    assert_eq!((row.last_line, b.mission(&owner)), accepted);
    assert!(failed.findings["upload"].to.is_none());
    assert_eq!(
        failed.follow_up.progress["upload"].alert,
        Some(Alert::Unavailable)
    );
    resume();
    b.restart();
    for _ in 0..3 {
        sweep(&b, &[]);
    }
    let (row, report) = b.mission(&source);
    let (other, target) = b.mission(&owner);
    assert_eq!(row.last_line, accepted.0 + 1);
    assert_eq!(other.last_line, accepted.1.0.last_line + 1);
    assert_eq!(
        report.findings["upload"].to.as_deref(),
        Some(owner.as_str())
    );
    assert_eq!(
        target.findings["upload"].from.as_deref(),
        Some(source.as_str())
    );
    assert_eq!(report.follow_up.progress["upload"].alert, None);
}

#[test]
fn a_missing_original_wakes_the_owner_once_without_changing_ownership() {
    let (b, source, owner) = pair();
    report(&b, &source, "upload", Priority::P1);
    route(&b.db(), &source, &owner, "*", RouteAction::Accept, b.now()).unwrap();
    sweep(&b, &[]);
    let check = || {
        let db = b.db();
        let mut all = snapshots(db.managed_missions().unwrap());
        for (mission, manager) in &mut all {
            if mission.id == source {
                manager.as_mut().unwrap().findings.clear();
            }
        }
        b.desk.follow_repairs(&db, &all, |_| false, b.clock());
    };
    check();
    let (row, manager) = b.mission(&owner);
    assert_eq!(
        manager.follow_up.progress["upload"].alert,
        Some(Alert::MissingReceipt)
    );
    assert_eq!(manager.repair_deadline(), Some(b.now()));
    check();
    assert_eq!(b.mission(&owner).0.revision, row.revision);
    sweep(&b, &[]);
    let restored = b.mission(&owner).1;
    assert_eq!(restored.follow_up.progress["upload"].alert, None);
    assert_eq!(restored.findings, manager.findings);
}
