// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::missions::{Disposition, Priority};

fn report(priority: Priority, state: Disposition, detail: &str) -> Act {
    Act::Finding {
        key: "upload".into(),
        priority: Some(priority),
        title: Some("Upload stops early".into()),
        state,
        detail: detail.into(),
    }
}

fn weekly(priority: Priority, state: Disposition) -> Bed {
    let mut b = Bed::new();
    b.mission.run_at = Some(T0 + 6 * DAY);
    b.mission.every_secs = Some(7 * DAY);
    b.wait(120);
    b.answer(
        b.now + 5 * DAY,
        false,
        vec![report(
            priority,
            state,
            "Upload of two pages lost the second.",
        )],
    );
    b
}

// [missions.recover]
#[test]
fn finding_deadline_reaches_the_manager_without_running_a_scan() {
    for (priority, interval) in [(Priority::P0, HOUR), (Priority::P1, DAY)] {
        for state in [Disposition::Reported, Disposition::Open] {
            let mut b = weekly(priority, state);
            for _ in 0..3 {
                assert_eq!(
                    b.mission.check_at,
                    Some(b.now + interval),
                    "{priority:?} {state:?}"
                );
                b.wait(interval - 1);
                assert!(b.manager.turn.is_none());
                b.wait(1);
                assert_eq!(b.turn().since, b.now);
                b.answer(b.now + 5 * DAY, false, Vec::new());
                assert_eq!(b.mission.run_at, Some(T0 + 6 * DAY));
                assert!(b.manager.workers.is_empty());
            }
        }
    }
}

#[test]
fn finding_notes_and_early_checks_do_not_postpone_intervention() {
    let mut b = weekly(Priority::P1, Disposition::Reported);
    let due = b.now + DAY;
    b.wait(DAY / 2);
    b.act(
        Author::Chat,
        report(
            Priority::P1,
            Disposition::Reported,
            "Still waiting for an owner.",
        ),
    )
    .unwrap();
    b.wait(31);
    if b.manager.turn.is_some() {
        b.answer(b.now + 5 * DAY, false, Vec::new());
    }
    assert_eq!(b.mission.check_at, Some(due));
    b.wait(due - b.now);
    assert_eq!(b.turn().since, due);
}

use vapor_proto::missions::repairs::{Alert, Stage as RepairStage};

fn desk() -> (Bed, Bed) {
    let mut source = weekly(Priority::P1, Disposition::Reported);
    let mut owner = Bed::checked();
    owner.mission.id = "m-2".into();
    owner.mission.folder = "/work/repairs".into();
    source
        .manager
        .set_route(
            &source.mission,
            &owner.mission,
            &owner.manager,
            "up",
            source.now,
        )
        .unwrap();
    (source, owner)
}

fn accept(source: &mut Bed, owner: &mut Bed) -> Vec<String> {
    source
        .manager
        .accept_routed(
            &source.mission,
            &mut owner.manager,
            &owner.mission,
            source.now,
        )
        .unwrap()
}

// [missions.recover]
#[test]
fn a_route_accepts_urgent_reports_once_across_folders_and_preserves_the_scan() {
    let (mut source, mut owner) = desk();
    let mut other = owner.mission.clone();
    other.id = "m-3".into();
    for prefix in ["u", "up", "upload", "*", "", "up/"] {
        assert!(
            source
                .manager
                .set_route(&source.mission, &other, &owner.manager, prefix, source.now)
                .is_err()
        );
    }
    for (key, priority) in [
        ("unrelated", Priority::P0),
        ("upload-later", Priority::P2),
        ("upload-now", Priority::P0),
    ] {
        source
            .act(
                Author::Chat,
                Act::Finding {
                    key: key.into(),
                    priority: Some(priority),
                    title: Some("Upload".into()),
                    state: Disposition::Reported,
                    detail: "Test a new report.".into(),
                },
            )
            .unwrap();
    }
    source.manager = Manager::decode(&source.manager.json()).unwrap();
    assert_eq!(accept(&mut source, &mut owner), ["upload-now", "upload"]);
    assert_eq!(source.manager.findings["upload"].to.as_deref(), Some("m-2"));
    assert_eq!(source.mission.run_at, Some(T0 + 6 * DAY));
    assert_eq!(owner.manager.findings["upload"].state, Disposition::Open);
    assert_eq!(owner.manager.repair_deadline(), Some(source.now + HOUR));
    assert_eq!(owner.manager.look_at, Some(source.now));
    let pending = &source.manager.follow_up.progress;
    assert_eq!(pending["unrelated"].review_at, Some(source.now + HOUR));
    assert_eq!(source.manager.repair_deadline(), Some(source.now + HOUR));
    for key in ["upload", "upload-now"] {
        assert_eq!(pending[key].review_at, None);
    }
    assert!(owner.manager.workers.is_empty());
    let saved = (source.manager.clone(), owner.manager.clone());
    assert!(accept(&mut source, &mut owner).is_empty());
    assert_eq!((source.manager, owner.manager), saved);
}

#[test]
fn changes_and_interruptions_leave_the_finding_with_its_report() {
    for change in 0..10 {
        let (mut source, mut owner) = desk();
        match change {
            0 => source.mission.brief_revision += 1,
            1 => owner.mission.brief_revision += 1,
            2 => owner.mission.status = Status::Paused,
            3 => source.mission.status = Status::Archived,
            4 => owner.manager.plan.notify_only = true,
            5 => owner.manager.plan.report_at = Some(source.now),
            6 => {
                owner.mission.auto_stop = Some(Default::default());
                owner.mission.done = true;
            }
            7 => {
                owner.wait(DAY);
                assert!(owner.manager.turn.is_some());
            }
            8 => {
                owner.manager.findings = source.manager.findings.clone();
            }
            _ => source.manager.remove_route("up", "m-2").unwrap(),
        }
        let saved = (source.manager.clone(), owner.manager.clone());
        assert!(accept(&mut source, &mut owner).is_empty(), "{change}");
        assert_eq!((source.manager, owner.manager), saved);
    }
}

#[test]
fn a_merged_repair_remains_open_and_a_failed_review_cannot_buy_more_time() {
    let mut b = weekly(Priority::P1, Disposition::Open);
    let due = b.now + DAY;
    let stage = |pr: &str| Act::Repair {
        key: "upload".into(),
        stage: RepairStage::Merged,
        pr: Some(pr.into()),
        detail: "Replay two pages against the merged build.".into(),
    };
    for url in [
        "https://example.org/a/b/pull/1?query",
        "file:///a/b",
        "https://example.org/a/b/pull/0",
    ] {
        assert!(b.act(Author::Chat, stage(url)).is_err());
    }
    b.act(
        Author::Chat,
        stage("https://github.com/example/docs/pull/42"),
    )
    .unwrap();
    assert_eq!(b.manager.findings["upload"].state, Disposition::Open);
    assert!(b.manager.supervision().is_some());
    assert_eq!(b.manager.repair_deadline(), Some(due));
    b.wait(DAY);
    b.fails();
    assert_eq!(b.manager.repair_deadline(), Some(due));
    b.wait(HOUR);
    b.answer(b.now + 5 * DAY, false, Vec::new());
    assert_eq!(b.manager.repair_deadline(), Some(b.now + DAY));
}

#[test]
fn a_stopped_owner_wakes_the_report_once_and_never_reassigns_the_repair() {
    let (mut source, mut owner) = desk();
    assert_eq!(accept(&mut source, &mut owner), ["upload"]);
    owner.mission.status = Status::Paused;
    let alert = repairs::owner_alert(
        &source.mission.id,
        &source.manager.findings["upload"],
        Some((&owner.mission, &owner.manager)),
        "upload",
        source.now,
        false,
    );
    assert_eq!(alert, Some(Alert::Stopped));
    let alerts = BTreeMap::from([("upload".into(), alert)]);
    let revision = source.mission.revision;
    assert!(source.view().repair_alerts(revision + 1, &alerts).is_none());
    let step = source.view().repair_alerts(revision, &alerts).unwrap();
    source.store(step);
    source.look();
    source.answer(source.now + 4 * DAY, false, Vec::new());
    assert!(
        source
            .view()
            .repair_alerts(source.mission.revision, &alerts)
            .is_none()
    );
    assert_eq!(source.manager.repair_deadline(), Some(source.now + DAY));
    assert!(accept(&mut source, &mut owner).is_empty());
    assert_eq!(source.manager.findings["upload"].to.as_deref(), Some("m-2"));
}

#[test]
fn review_after_a_limit_or_restart_keeps_the_earlier_findings_and_the_worker_date() {
    let mut b = weekly(Priority::P0, Disposition::Reported);
    let run = b.mission.run_at;
    let due = b.now + HOUR;
    b.seen.room = Room::Empty {
        until: Some(due + HOUR),
    };
    b.wait(HOUR);
    assert!(b.manager.turn.is_none());
    assert!(b.manager.follow_up.progress["upload"].stalled);
    assert_eq!(b.manager.repair_deadline(), Some(due));
    assert_eq!(b.mission.check_at, Some(due + HOUR));
    b.manager = Manager::decode(&b.manager.json()).unwrap();
    b.seen.room = Room::Free(login("a"));
    b.wait(HOUR);
    assert_eq!(b.turn().since, b.now);
    b.answer(b.now + DAY, false, vec![]);
    assert_eq!(b.mission.run_at, run);
    assert_eq!(b.manager.repair_deadline(), Some(b.now + HOUR));
    assert!(b.manager.workers.is_empty());
}

#[test]
fn importing_work_without_a_date_gives_one_immediate_review_without_inventing_a_date() {
    let mut b = weekly(Priority::P1, Disposition::Reported);
    b.manager.follow_up = Default::default();
    let old = b.manager.json();
    assert!(!old.contains("follow_up"));
    b.manager = Manager::decode(&old).unwrap();
    b.wait(1);
    assert_eq!(b.turn().since, b.now);
    b.answer(b.now + 4 * DAY, false, vec![]);
    let progress = &b.manager.follow_up.progress["upload"];
    assert_eq!(progress.since, None);
    assert!(progress.stalled);
    assert_eq!(progress.review_at, Some(b.now + DAY));
    b.manager = Manager::decode(&b.manager.json()).unwrap();
    b.wait(DAY - 1);
    assert!(b.manager.turn.is_none());
}

#[test]
fn quiet_findings_leave_the_manager_alone() {
    for (priority, state) in [
        (Priority::P2, Disposition::Reported),
        (Priority::P3, Disposition::Open),
        (Priority::P0, Disposition::Deferred),
        (Priority::P1, Disposition::Verified),
    ] {
        let mut b = weekly(priority, state);
        assert_eq!(b.manager.repair_deadline(), None);
        b.wait(DAY);
        assert!(b.manager.turn.is_none());
        assert!(b.manager.workers.is_empty());
    }
}

#[test]
fn a_full_receiver_keeps_the_highest_priorities_and_skips_name_collisions() {
    let (mut source, mut owner) = desk();
    for (key, p) in [("upload-new", Priority::P0), ("upload-third", Priority::P1)] {
        let mut item = source.manager.findings["upload"].clone();
        item.priority = p;
        source.manager.findings.insert(key.into(), item);
    }
    for i in 0..findings::MAX_FINDINGS - 1 {
        let key = if i == 0 {
            "upload".into()
        } else {
            format!("local-{i}")
        };
        owner
            .manager
            .findings
            .insert(key, source.manager.findings["upload"].clone());
    }
    let offers = source
        .manager
        .offers(&source.mission, &owner.mission, &owner.manager, source.now);
    assert_eq!(
        offers,
        [
            ("upload-new".into(), None),
            ("upload".into(), Some(Alert::Collision)),
            ("upload-third".into(), Some(Alert::Full)),
        ]
    );
    assert_eq!(accept(&mut source, &mut owner), ["upload-new"]);
    assert_eq!(owner.manager.findings.len(), findings::MAX_FINDINGS);
    assert!(source.manager.findings["upload"].to.is_none());
    assert!(source.manager.findings["upload-third"].to.is_none());
    assert!(accept(&mut source, &mut owner).is_empty());
}

#[test]
fn pull_request_signals_are_advisory_and_ready_drafts_are_never_treated_as_ready() {
    use vapor_proto::TrackedPrAction as Action;
    let mut pr: vapor_proto::TrackedPrRecord = serde_json::from_value(serde_json::json!({
        "id":"test","repo":"example/docs","pr":1,"url":"https://github.com/example/docs/pull/1",
        "kind":"internal","state":"open","created_at_secs":T0,"updated_at_secs":T0
    }))
    .unwrap();
    assert_eq!(repairs::pr_alert(None, T0), Some(Alert::Untracked));
    assert_eq!(repairs::pr_alert(Some(&pr), T0 + DAY - 1), None);
    assert_eq!(repairs::pr_alert(Some(&pr), T0 + DAY), Some(Alert::Stale));
    for (action, alert) in [
        (Action::ChecksFailed, Alert::ChecksFailed),
        (Action::Conflict, Alert::Conflict),
        (Action::ActionRequired, Alert::ActionRequired),
        (Action::ReviewRequested, Alert::ReviewRequested),
        (Action::Stale, Alert::Stale),
        (Action::ReadyToMerge, Alert::Ready),
    ] {
        pr.last_action = action;
        assert_eq!(repairs::pr_alert(Some(&pr), T0), Some(alert));
    }
    pr.is_draft = true;
    assert_eq!(repairs::pr_alert(Some(&pr), T0), None);
    pr.checks_failed = true;
    for (state, alert) in [
        ("closed", Alert::Closed),
        ("merged", Alert::Merged),
        ("unknown", Alert::Untracked),
    ] {
        pr.state = state.into();
        assert_eq!(repairs::pr_alert(Some(&pr), T0), Some(alert));
    }
}

#[test]
fn changing_alerts_are_immediately_visible_but_cannot_consume_every_manager_turn() {
    let mut b = weekly(Priority::P1, Disposition::Open);
    let alert = |b: &mut Bed, next: Option<Alert>| {
        let step = b
            .view()
            .repair_alerts(
                b.mission.revision,
                &BTreeMap::from([("upload".to_owned(), next)]),
            )
            .unwrap();
        b.store(step);
        b.look();
    };
    alert(&mut b, Some(Alert::ChecksFailed));
    assert_eq!(b.turn().since, b.now);
    b.answer(b.now + 4 * DAY, false, vec![]);
    let at = b.now;
    for next in [
        None,
        Some(Alert::Untracked),
        Some(Alert::Conflict),
        Some(Alert::Merged),
    ] {
        b.manager = Manager::decode(&b.manager.json()).unwrap();
        b.wait(1);
        alert(&mut b, next);
        assert_eq!(b.manager.follow_up.progress["upload"].alert, next);
        assert!(b.manager.turn.is_none());
    }
    b.wait(at + 15 * MINUTE - b.now);
    assert_eq!(b.turn().since, b.now);
    assert_eq!(b.manager.findings["upload"].state, Disposition::Open);
}

proptest::proptest! {
    #[test]
    fn only_literal_authorized_prefixes_get_a_receipt(prefix in "[a-z]{1,10}", suffix in "[a-z0-9_-]{0,18}", other in "[a-z]{1,20}") {
        let (mut source, mut receiver) = desk();
        source.manager.remove_route("up","m-2").unwrap();
        source.manager.set_route(&source.mission,&receiver.mission,&receiver.manager,&prefix,source.now).unwrap();
        let sample=source.manager.findings["upload"].clone();
        for key in [format!("{prefix}{suffix}"),other] {
            source.manager.findings.insert(key,sample.clone());
        }
        let expected=source.manager.findings.keys().filter(|k| k.starts_with(&prefix)).cloned().collect::<Vec<_>>();
        let handed=accept(&mut source,&mut receiver);
        proptest::prop_assert_eq!(handed,expected);
        proptest::prop_assert!(accept(&mut source,&mut receiver).is_empty());
    }
}

#[test]
fn accepting_and_transferring_do_not_reset_the_age_or_lose_the_review() {
    let (mut source, mut owner) = desk();
    let started = source.now;
    let due = started + DAY;
    source.now += HOUR;
    assert_eq!(accept(&mut source, &mut owner), ["upload"]);
    assert_eq!(owner.manager.repair_deadline(), Some(due));
    let pr = "https://github.com/example/docs/pull/42";
    owner
        .manager
        .record_repair(
            &Author::Manager,
            "upload",
            RepairStage::Review,
            "Waiting for a review.",
            Some(pr),
            source.now,
        )
        .unwrap();
    owner.mission.status = Status::Paused;
    let mut next = Bed::checked();
    next.mission.id = "m-3".into();
    let keys = ["upload".into()];
    let accepted = findings::take(
        &mut source.manager,
        &source.mission,
        &mut next.manager,
        &next.mission,
        Some((&owner.mission.id, &mut owner.manager)),
        &keys,
        due + HOUR,
    )
    .unwrap();
    assert_eq!(accepted, keys);
    assert_eq!(owner.manager.repair_deadline(), None);
    assert_eq!(
        owner.manager.findings["upload"].state,
        Disposition::Transferred
    );
    assert_eq!(source.manager.findings["upload"].to.as_deref(), Some("m-3"));
    let restored = Manager::decode(&next.manager.json()).unwrap();
    let p = &restored.follow_up.progress["upload"];
    assert_eq!(p.since, Some(started));
    assert_eq!(p.stage_at, Some(started + HOUR));
    assert_eq!(p.review_at, Some(due));
    assert_eq!(p.stage, Some(RepairStage::Review));
    assert_eq!(p.pr.as_deref(), Some(pr));
    assert_eq!(restored.findings["upload"].detail, "Waiting for a review.");
    assert!(accept(&mut source, &mut owner).is_empty());
}

#[test]
fn an_owned_issue_cannot_hide_an_unassigned_finding_on_a_short_row() {
    let mut counts = vapor_proto::missions::repairs::RepairTotals::default();
    counts.open.p0 = 2;
    counts.unassigned.p1 = 4;
    assert_eq!(
        repairs::headline(counts).as_deref(),
        Some("4 P1 unassigned")
    );
    counts.needs_review.p0 = 1;
    assert_eq!(
        repairs::headline(counts).as_deref(),
        Some("1 P0 needs review")
    );
    counts.unassigned.p0 = 2;
    assert_eq!(
        repairs::headline(counts).as_deref(),
        Some("2 P0 unassigned")
    );
}

#[test]
fn local_acceptance_keeps_the_original_deadline_and_age() {
    let mut bed = weekly(Priority::P0, Disposition::Reported);
    let since = bed.now;
    bed.wait(HOUR - 1);
    bed.act(
        Author::Chat,
        report(Priority::P0, Disposition::Open, "Taking the repair here."),
    )
    .unwrap();
    let restored = Manager::decode(&bed.manager.json()).unwrap();
    let clock = &restored.follow_up.progress["upload"];
    assert_eq!(clock.since, Some(since));
    assert_eq!(clock.review_at, Some(since + HOUR));
    assert!(!clock.stalled);
}

#[test]
fn taking_undated_work_from_a_stopped_report_or_owner_keeps_it_due_now() {
    for priority in [Priority::P0, Priority::P1] {
        let mut source = weekly(priority, Disposition::Reported);
        source.manager.follow_up = Default::default();
        source.mission.status = Status::Paused;
        let mut first = Bed::checked();
        first.mission.id = "m-2".into();
        let mut next = Bed::checked();
        next.mission.id = "m-3".into();
        let keys = ["upload".into()];
        let now = source.now + DAY;
        let check = |m: &Manager, at| {
            let restored = Manager::decode(&m.json()).unwrap();
            let p = &restored.follow_up.progress["upload"];
            assert_eq!(p.since, None);
            assert_eq!(p.review_at, Some(at));
            assert!(p.stalled);
        };
        findings::take(
            &mut source.manager,
            &source.mission,
            &mut first.manager,
            &first.mission,
            None,
            &keys,
            now,
        )
        .unwrap();
        check(&first.manager, now);
        first.mission.status = Status::Paused;
        first.manager.follow_up = Default::default();
        findings::take(
            &mut source.manager,
            &source.mission,
            &mut next.manager,
            &next.mission,
            Some((&first.mission.id, &mut first.manager)),
            &keys,
            now + DAY,
        )
        .unwrap();
        check(&next.manager, now + DAY);
    }
}
