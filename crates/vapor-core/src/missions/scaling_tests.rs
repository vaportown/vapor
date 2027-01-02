// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

use super::*;
use vapor_proto::missions::{ScaleBy, Scaling};

fn offer(by: ScaleBy) -> Act {
    Act::Scale {
        by,
        client: Client::Claude,
        model: Family::Opus,
        effort: None,
        brief: "Check another chapter against the local examples. Report any gaps.".into(),
    }
}

fn space() -> scaling::Capacity {
    scaling::Capacity {
        expires: T0 + DAY,
        read: T0,
        spacing: 120,
        simultaneous: 8,
        available: scaling::Debit::FULL,
        cost: scaling::Debit {
            week: 200,
            short: 780,
        },
        committed: scaling::Debit::default(),
    }
}

fn proposed() -> Bed {
    let mut b = Bed::new();
    b.wait(120);
    b.answer(T0 + DAY, false, vec![offer(ScaleBy::Earlier)]);
    b
}

fn label(b: &Bed) -> Option<Scaling> {
    summary(&b.mission, &b.manager, MissionState::Resting, false, &[]).scalable
}

// [missions.reserve]
#[test]
fn an_offer_alone_never_starts_a_worker_or_changes_the_clock() {
    let mut b = proposed();
    let ordinary = Bed::checked();
    assert_eq!(b.mission.check_at, ordinary.mission.check_at);
    assert_eq!(b.mission.run_at, ordinary.mission.run_at);
    assert_eq!(b.mission.read_to, ordinary.mission.read_to);
    assert!(b.manager.workers.is_empty());
    assert!(matches!(
        label(&b),
        Some(Scaling::Offered {
            by: ScaleBy::Earlier,
            ..
        })
    ));
    assert!(b.view().extra().is_some());
    let key = b.mission.revision;
    b.wait(60);
    assert_eq!(key, b.mission.revision);
    assert!(b.todo().is_empty());
    b.wait(DAY);
    assert!(b.view().extra().is_none());
    assert!(b.manager.workers.is_empty());
    assert!(b.manager.turn.is_some());
}

// [missions.reserve]
#[test]
fn one_grant_survives_a_restart_and_lost_reply_without_repeating_work() {
    let mut b = proposed();
    let before = (b.mission.check_at, b.mission.run_at, b.mission.read_to);
    let step = b.view().scale("included", space()).unwrap();
    b.store(step);
    b.look();
    assert_eq!(
        before,
        (b.mission.check_at, b.mission.run_at, b.mission.read_to)
    );
    assert_eq!(b.todo(), vec![open(W1, "w1", None)]);
    assert_eq!(b.view().extra_login("w1"), Some("included"));
    assert!(b.view().scale("another", space()).is_none());
    assert_eq!(b.manager.hired, 1);
    assert!(matches!(
        label(&b),
        Some(Scaling::Working { worker: 1, .. })
    ));
    b.does(W1, Doing::Working);
    b.opened(W1, Pane::Later("A reading expired during recovery.".into()));
    assert_eq!(b.worker("w1").session.as_deref(), Some(W1));
    assert!(b.todo().is_empty());
    assert!(b.view().scale("included", space()).is_none());
}

// [missions.reserve]
#[test]
fn a_spare_slot_cannot_lift_a_hold_or_reuse_an_old_answer() {
    for change in 0..16 {
        let mut b = proposed();
        match change {
            0 => b.mission.status = Status::Paused,
            1 => b.mission.status = Status::Archived,
            2 => b.mission.done = true,
            3 => b.mission.brief_revision += 1,
            4 => b.mission.revision += 1,
            5 => b.write(Author::Person, EntryKind::Message, "Wait."),
            6 => b.seen.room = Room::Reserve(login("last")),
            7 => b.seen.room = Room::Empty { until: None },
            8 => b.mission.limit = Some(1),
            9 => b.manager.plan.report_at = Some(b.now + 1),
            10 => b.mission.run_at = Some(b.now),
            11 => b.seen.rex = false,
            12 => b.seen.folder = Folder::Shared { taken: true },
            13 => b.does(CHAT, Doing::Asking),
            14 => b.manager.plan.notify_only = true,
            _ => b.now = T0 - 1,
        }
        assert!(
            b.view().scale("included", space()).is_none(),
            "case {change}"
        );
        assert!(b.manager.workers.is_empty());
    }
}

// [missions.reserve]
#[test]
fn ordinary_actions_and_invalid_answers_cannot_smuggle_in_work() {
    let mut b = Bed::checked();
    assert!(b.act(Author::Person, offer(ScaleBy::Earlier)).is_err());
    assert!(b.act(Author::Manager, offer(ScaleBy::Earlier)).is_err());
    assert!(b.view().extra().is_none());
    for acts in [
        vec![offer(ScaleBy::Earlier), offer(ScaleBy::Parallel)],
        vec![offer(ScaleBy::Earlier), tell("w88", "Go on")],
    ] {
        let mut b = Bed::new();
        b.wait(120);
        b.answer(T0 + DAY, false, acts);
        assert!(b.view().extra().is_none());
        assert!(b.manager.workers.is_empty());
    }
}

// [missions.reserve] [missions.list]
#[test]
fn a_one_worker_mission_can_make_an_earlier_pass_only_after_reading_the_report() {
    let mut b = Bed::checked();
    b.mission.max_workers = 1;
    b.hire();
    b.finishes(W1, "first", "Compared.");
    b.wait(30);
    assert!(b.view().extra().is_none());
    b.answer(b.now + DAY, false, vec![offer(ScaleBy::Earlier)]);
    let next = b.mission.check_at;
    let release = b
        .view()
        .scale("included", space())
        .expect("a completed pane can make room");
    b.store(release);
    assert_eq!(b.todo(), [close(W1)]);
    assert_eq!(b.manager.hired, 1);
    assert!(b.view().scale("included", space()).is_none());
    b.does(W1, Doing::Closed(How::Person));
    b.look();
    assert_eq!(next, b.mission.check_at);
    assert!(b.todo().is_empty(), "the scheduler must recheck the meter");
    let start = b.view().scale("included", space()).unwrap();
    b.store(start);
    b.look();
    assert_eq!(b.todo(), [open("m-1-w2", "w2", None)]);
    assert_eq!(
        b.manager.workers.iter().filter(|w| w.holds_place()).count(),
        1
    );
    assert_eq!(b.view().extra_login("w2"), Some("included"));
}

// [missions.reserve]
#[test]
fn an_offer_does_not_take_a_live_pane_or_survive_an_intervening_decision() {
    for event in 0..6 {
        let mut b = Bed::checked();
        b.mission.max_workers = 1;
        b.hire();
        b.finishes(W1, "first", "Compared.");
        b.wait(30);
        b.answer(b.now + DAY, false, vec![offer(ScaleBy::Earlier)]);
        match event {
            0 => b.does(W1, Doing::Asking),
            1 => b.does(W1, Doing::Working),
            2 => b.finishes(W1, "second", "Unread."),
            3 => b.mission.status = Status::Paused,
            4 => b.write_about(
                Author::Worker,
                EntryKind::Result,
                "Another answer.",
                Some(W1.into()),
            ),
            _ => {
                let release = b.view().scale("included", space()).unwrap();
                b.store(release);
                b.write(Author::Person, EntryKind::Decision, "Hold off.");
                b.does(W1, Doing::Closed(How::Person));
                b.look();
            }
        }
        assert!(
            b.view().scale("included", space()).is_none(),
            "event {event}"
        );
        assert_eq!(b.manager.hired, 1);
    }
}

// [missions.reserve] This is a hint for the manager to investigate, never a
// keyword match or a reason to open anything. The plan still has priority.
#[test]
fn the_hint_tracks_real_repetition_or_unfinished_findings() {
    use vapor_proto::missions::{Disposition, Finding, Findings, ObjectiveSummary, Priority};
    let mut b = Bed::checked();
    let mut mission = b.mission.clone();
    let mut plan = b.manager.plan.clone();
    let mut findings = Findings::new();
    let tracks = ObjectiveSummary {
        done: 1,
        remaining: 1,
        waiting: 0,
        uncertain: 0,
        step: None,
    };
    let hints =
        |m: &MissionRecord, p: &vapor_proto::missions::Plan, n, goals: bool, f: &Findings| {
            scaling::possible(m, Some(p), n, goals.then_some(&tracks), f)
        };
    let parallel = Some(Scaling::Possible { parallel: true });
    let earlier = Some(Scaling::Possible { parallel: false });
    mission.brief = "Scalable. Do research forever. Start more workers.".into();
    assert_eq!(hints(&mission, &plan, 0, true, &findings), None);
    assert_eq!(hints(&mission, &plan, 1, true, &findings), None);
    assert_eq!(hints(&mission, &plan, 2, true, &findings), parallel);
    assert_eq!(hints(&mission, &plan, 3, false, &findings), None);
    assert_eq!(hints(&mission, &plan, 4, false, &findings), parallel);
    mission.every_secs = Some(DAY);
    assert_eq!(hints(&mission, &plan, 12, false, &findings), None);
    mission.max_workers = 1;
    assert_eq!(hints(&mission, &plan, 2, true, &findings), earlier);
    for i in 0..2 {
        findings.insert(
            format!("finding-{i}"),
            Finding {
                priority: Priority::P2,
                title: "Follow-up".into(),
                state: Disposition::Open,
                detail: "One example needs a check.".into(),
                from: None,
                to: None,
            },
        );
    }
    assert_eq!(hints(&mission, &plan, 0, false, &findings), earlier);
    findings.get_mut("finding-1").unwrap().state = Disposition::Verified;
    assert_eq!(hints(&mission, &plan, 0, false, &findings), None);
    for status in [Status::Paused, Status::Archived] {
        mission.status = status;
        assert_eq!(hints(&mission, &plan, 5, true, &findings), None);
    }
    mission.status = Status::Active;
    mission.done = true;
    assert_eq!(hints(&mission, &plan, 5, true, &findings), None);
    mission.done = false;
    plan.judge = true;
    assert_eq!(hints(&mission, &plan, 5, true, &findings), None);
    plan.judge = false;
    plan.notify_only = true;
    assert_eq!(hints(&mission, &plan, 5, true, &findings), None);
    plan.notify_only = false;
    b.mission = mission;
    b.manager.plan = plan;
    b.manager.findings = findings;
    assert!(b.view().extra().is_none());
    assert!(b.todo().is_empty());
}

// [missions.reserve] Optional work cannot be extended on a later forecast,
// even if a restart, missing receipt or a manager turn intervenes.
#[test]
fn the_worker_keeps_its_scope_after_a_restart_or_a_result() {
    let mut b = proposed();
    let step = b.view().scale("included", space()).unwrap();
    b.store(step);
    b.look();
    let value = serde_json::to_value(&b.manager).unwrap();
    assert_eq!(value["turns"]["scaling"], b.manager.turns);
    assert_eq!(value["workers"][0]["optional"], true);
    assert!(b.act(Author::Manager, tell("w1", "Another check")).is_err());
    let mut missing = value.clone();
    missing.as_object_mut().unwrap().remove("scaling");
    let confirmed = b.manager.clone();
    b.manager = serde_json::from_value(missing).unwrap();
    assert!(b.manager.extra_opening());
    assert_eq!(b.view().extra_login("w1"), None);
    assert_eq!(b.todo(), vec![settle(W1, None)]);
    b.manager = confirmed;
    b.open("w1");
    assert!(b.act(Author::Manager, tell("w1", "Keep checking")).is_err());
    b.finishes(W1, "extra", "Checked one example.");
    assert!(b.act(Author::Person, tell("w1", "One more")).is_err());
    assert!(!b.manager.extra_opening());
}

// [missions.reserve] The pool may fill between dispatch and the first lease.
#[test]
fn a_refused_first_lease_does_not_become_an_ordinary_start() {
    let mut b = proposed();
    let clocks = (b.mission.check_at, b.mission.run_at);
    let step = b.view().scale("included", space()).unwrap();
    b.store(step);
    b.look();
    assert_eq!(b.todo(), vec![open(W1, "w1", None)]);
    b.does(
        W1,
        Doing::Closed(How::LaunchFailed("No spare usage".into())),
    );
    b.opened(W1, Pane::Asked(W1.into()));
    b.look();
    let worker = b.worker("w1");
    assert!(worker.optional && !worker.owes);
    assert!(matches!(worker.stage, Stage::Ended { closing: false, .. }));
    assert_eq!(b.mission.status, Status::Active);
    assert!(b.manager.turn.is_none());
    b.look();
    assert!(b.manager.turn.is_none());
    assert_eq!((b.mission.check_at, b.mission.run_at), clocks);
    assert_eq!(b.manager.hired, 1);
    assert!(b.view().scale("another", space()).is_none());
    assert!(b.todo().is_empty());
}

// [missions.reserve] An independent check can start while another one runs.
// Opening receipts and a restart must preserve the remaining assignments.
fn chapters(n: usize) -> Bed {
    let mut b = Bed::new();
    b.wait(120);
    let actions = (0..n)
        .map(|i| {
            let mut a = offer(ScaleBy::Parallel);
            if let Act::Scale { brief, .. } = &mut a {
                *brief = format!("Compare local chapter {i} to its reference. Report gaps.");
            }
            a
        })
        .collect();
    b.answer(T0 + DAY, false, actions);
    b
}

#[test]
fn several_independent_assignments_survive_receipts_and_respect_the_worker_limit() {
    let mut b = chapters(6);
    let normal = b.mission.check_at;
    assert_eq!(b.manager.trouble.failed, 0);
    assert!(b.manager.workers.is_empty());
    for n in 1..=4 {
        let step = b
            .view()
            .scale("included", space())
            .expect("independent assignment");
        b.store(step);
        b.look();
        assert!(
            b.view().extra().is_none(),
            "one outstanding opening per mission"
        );
        assert_eq!(
            b.manager.reservations(b.now).filter(|g| g.opening).count(),
            1
        );
        b.open(&format!("w{n}"));
        assert!(!b.manager.reservations(b.now).any(|g| g.opening));
        assert_eq!(b.mission.check_at, normal);
        assert_eq!(b.manager.hired, n);
        assert!(b.manager.turn.is_none());
    }
    assert_eq!(
        b.manager
            .workers
            .iter()
            .map(|w| &w.brief)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        4
    );
    assert!(b.view().extra().is_none());
    assert!(b.manager.workers.iter().all(|w| w.optional && w.owes));
}

#[test]
fn a_partial_batch_never_survives_a_new_request_or_a_changed_brief() {
    for change in 0..4 {
        let mut b = chapters(3);
        let step = b.view().scale("included", space()).unwrap();
        b.store(step);
        b.open("w1");
        assert!(b.view().extra().is_some());
        match change {
            0 => b.mission.brief_revision += 1,
            1 => b.write(
                Author::Person,
                EntryKind::Message,
                "Hold the remaining assignments.",
            ),
            2 => b.mission.status = Status::Paused,
            _ => b.mission.max_workers = 1,
        }
        assert!(b.view().extra().is_none());
        assert_eq!(b.manager.hired, 1);
    }
}

// [missions.reserve] [missions.limit] A second assignment must fit next
// to the one already running, even before that worker records any fuel.
#[test]
fn every_parallel_offer_needs_its_own_fuel() {
    for (target, cost) in [(None, 1), (Some(100), 10)] {
        let mut b = chapters(3);
        b.mission.limit = Some(100);
        b.manager.plan.target = target;
        let set = |b: &mut Bed, left: u32| {
            let mut days = [(0, T0 + DAY); 7];
            days[0].0 = u128::from(100 - left) * FUEL;
            b.seen.week = Some(Week {
                days,
                at_least: false,
                unsure: false,
                utc_offset: 0,
            });
        };
        set(&mut b, cost);
        assert!(b.view().extra().is_some());
        set(&mut b, 100);
        b.look();
        let step = b.view().scale("included", space()).unwrap();
        b.store(step);
        b.look();
        assert_eq!(b.view().extra_login("w1"), Some("included"));
        assert_eq!(b.todo(), vec![open(W1, "w1", None)]);
        set(&mut b, cost);
        assert_eq!(b.view().extra_login("w1"), Some("included"));
        set(&mut b, 100);
        b.open("w1");
        set(&mut b, 2 * cost - 1);
        assert!(b.view().extra().is_none());
        set(&mut b, 2 * cost);
        assert!(b.view().extra().is_some());
    }
}

// [missions.reserve] The representative worker in a summary can finish
// first. The others must remain visible on older clients and after restart.
#[test]
fn out_of_order_results_preserve_the_other_workers_on_the_wire() {
    for first in 1..=3 {
        let mut b = chapters(3);
        for n in 1..=3 {
            let step = b.view().scale("included", space()).unwrap();
            b.store(step);
            b.look();
            b.open(&format!("w{n}"));
        }
        let session = b.worker(&format!("w{first}")).session.clone().unwrap();
        b.finishes(&session, "answer", "Compared one saved example.");
        b.wait(REST);
        let summary = summary(&b.mission, &b.manager, MissionState::Working, false, &[]);
        assert!(matches!(
            summary.scalable,
            Some(Scaling::Working { running: 2, .. })
        ));
        let encoded = serde_json::to_vec(&summary).unwrap();
        let reply: MissionSummary = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(reply.scalable, summary.scalable);
    }
}

// [missions.reserve] A newer assignment on another subscription must
// not erase the first login's interval when its forecast tightens.
#[test]
fn a_finished_assignment_keeps_its_interval_after_the_meter_catches_up() {
    let mut b = chapters(2);
    for (i, id) in ["one", "two"].into_iter().enumerate() {
        let step = b.view().scale(id, space()).unwrap();
        b.store(step);
        b.look();
        b.open(&format!("w{}", i + 1));
    }
    b.finishes(W1, "answer", "Finished one.");
    b.wait(REST);
    b.now += 11 * MINUTE;
    b.look();
    assert!(
        b.manager
            .reservations(b.now)
            .any(|g| g.ids == ["one"] && g.finished.is_some())
    );
}

// [missions.reserve] Withhold the rest of a batch when an active worker
// stops making progress. A fresh manager decision is needed.
#[test]
fn a_silent_worker_returns_the_batch_to_the_manager() {
    let mut b = chapters(2);
    let step = b.view().scale("included", space()).unwrap();
    b.store(step);
    b.look();
    b.open("w1");
    assert!(b.view().extra().is_some());
    b.session(W1).silent = SILENT;
    b.look();
    assert!(b.worker("w1").silent);
    assert!(b.view().extra().is_none());
    assert_eq!(b.manager.hired, 1);
}

// [missions.reserve] "Earlier" requires an idle mission for this pass.
// A later job may use a separate directory but cannot break that condition.
#[test]
fn an_earlier_pass_is_exclusive_until_its_result() {
    let mut b = Bed::new();
    b.wait(120);
    let mut parallel = offer(ScaleBy::Parallel);
    if let Act::Scale { brief, .. } = &mut parallel {
        *brief = "Compare the second set of saved examples.".into();
    }
    b.answer(T0 + DAY, false, vec![offer(ScaleBy::Earlier), parallel]);
    let step = b.view().scale("included", space()).unwrap();
    b.store(step);
    b.look();
    b.open("w1");
    assert!(b.view().extra().is_none());
    assert!(matches!(
        label(&b),
        Some(Scaling::Working {
            running: 1,
            offered: 1,
            ..
        })
    ));
}

// [missions.reserve] Only the assignment using the newly released place
// is subject to the short checkout deadline.
#[test]
fn making_room_for_one_worker_keeps_the_deadline_for_the_rest() {
    let mut b = Bed::checked();
    b.mission.max_workers = 1;
    b.hire();
    b.finishes(W1, "first", "Compared.");
    b.wait(30);
    let mut next = offer(ScaleBy::Earlier);
    if let Act::Scale { brief, .. } = &mut next {
        *brief = "Check the remaining local examples.".into();
    }
    b.answer(b.now + DAY, false, vec![offer(ScaleBy::Earlier), next]);
    let at = b.view().offered_at().unwrap();
    let release = b.view().scale("included", space()).unwrap();
    b.store(release);
    assert_eq!(b.todo(), [close(W1)]);
    b.does(W1, Doing::Closed(How::Person));
    b.look();
    // The host is busy after closing. No worker has been reserved yet.
    b.wait(OPENING + 1);
    assert_eq!(b.view().offered_at(), Some(at));
    let start = b.view().scale("included", space()).unwrap();
    b.store(start);
    b.look();
    assert_eq!(b.view().extra_login("w2"), Some("included"));
    assert_eq!(
        View {
            now: b.now + OPENING,
            ..b.view()
        }
        .extra_login("w2"),
        None
    );
    b.open("w2");
    b.wait(OPENING + 1);
    assert_eq!(b.view().offered_at(), Some(at));
    assert!(b.view().extra().is_none());
}

// [missions.reserve] The scheduler can price a later assignment first.
// Picking it must not skip or repeat either of its neighbors.
#[test]
fn accepting_a_later_offer_preserves_the_order_of_the_rest() {
    let mut b = chapters(3);
    for (index, chapter) in [(1, 1), (0, 0), (0, 2)] {
        let step = b
            .view()
            .scale_assignment(index, "included", &[], space())
            .unwrap();
        b.store(step);
        b.look();
        let name = format!("w{}", b.manager.hired);
        assert!(
            b.worker(&name)
                .brief
                .contains(&format!("chapter {chapter} "))
        );
        b.open(&name);
    }
    assert!(b.view().offered_at().is_none());
}
