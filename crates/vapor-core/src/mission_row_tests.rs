// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

use super::*;
use proptest::prelude::*;

/// 2026-12-09 15:00 at UTC+1 (14:00 UTC), a Wednesday.
const OFFSET: i32 = 3_600;
const NOW: u64 = 1_796_824_800;
const CLOCK: Clock = Clock {
    now_secs: NOW,
    utc_offset_secs: OFFSET,
};

/// Unix seconds of a local wall time `days` after today's date.
fn at(days: u64, hour: u64, minute: u64) -> u64 {
    let local_midnight = NOW - 15 * 3_600;
    local_midnight + days * 86_400 + hour * 3_600 + minute * 60
}

fn child(id: &str, activity: ChildActivity) -> ChildInput {
    ChildInput {
        session: id.into(),
        activity,
        queued: false,
        retired: false,
    }
}

fn working() -> ChildActivity {
    ChildActivity::Working { phase: None }
}

fn paused(pause: PauseKind) -> ChildActivity {
    ChildActivity::Paused { pause }
}

/// An ephemeral mission with one session: drawn as that session.
fn session_shaped(activity: ChildActivity) -> MissionRowInput {
    MissionRowInput {
        status: Lifecycle::Active,
        pause_reason: PauseReason::Person,
        kept: false,
        group: false,
        title: "Fix the release asset hash".into(),
        name: None,
        children_ever: 1,
        child_missions: Vec::new(),
        children: vec![child("task-1", activity)],
        deciding: false,
        decisions: Vec::new(),
        starts_waiting: 0,
        next_due: None,
        last_work_secs: None,
        max_parallel: None,
        outcome: None,
    }
}

/// A kept mission with the given children.
fn kept(children: Vec<ChildInput>) -> MissionRowInput {
    MissionRowInput {
        kept: true,
        title: "Billing".into(),
        name: Some("billing".into()),
        children_ever: u32::try_from(children.len()).unwrap(),
        children,
        ..session_shaped(working())
    }
}

/// An open Decision about `subject` that reached the person.
fn decision(subject: RecordSubject, text: &str) -> DecisionInput {
    DecisionInput {
        subject,
        state: DecisionState::Open,
        stage: DecisionStage::Person,
        text: text.into(),
    }
}

fn mission_record(text: &str) -> DecisionInput {
    decision(RecordSubject::Mission, text)
}

fn about(id: &str, text: &str) -> DecisionInput {
    decision(RecordSubject::Session { id: id.into() }, text)
}

fn every_activity() -> Vec<ChildActivity> {
    let mut all = vec![working()];
    all.extend(Phase::ALL.map(|phase| ChildActivity::Working { phase: Some(phase) }));
    all.extend(PauseKind::ALL.map(paused));
    all.extend([
        ChildActivity::Ready,
        ChildActivity::Ended,
        ChildActivity::Unknown,
    ]);
    all
}

// ---------------------------------------------------------------------------
// Every activity, phase, and pause kind, for both shapes
// ---------------------------------------------------------------------------

fn expected_session(activity: ChildActivity) -> (RowState, &'static str, u32) {
    use ChildActivity as A;
    use PauseKind as K;
    match activity {
        A::Working { phase: None } => (RowState::Working, "Working", 0),
        A::Working { phase: Some(p) } => (
            RowState::Working,
            match p {
                Phase::Thinking => "Thinking",
                Phase::Responding => "Responding",
                Phase::Tool => "Running a tool",
                Phase::Reviewing => "Reviewing a request",
                Phase::Compacting => "Compacting",
                Phase::Switching => "Switching harness",
                Phase::Retrying => "Retrying",
                Phase::Other => "Working",
            },
            0,
        ),
        A::Paused { pause } => match pause {
            K::Permission => (RowState::NeedsYou, "Needs approval", 1),
            K::Question => (RowState::NeedsYou, "Asked you", 1),
            K::Plan => (RowState::NeedsYou, "Plan to approve", 1),
            K::Auth => (RowState::NeedsYou, "Sign-in needed", 1),
            K::Limit => (RowState::NeedsYou, "Usage limit", 1),
            K::Error => (RowState::NeedsYou, "Stopped on an error", 1),
            K::Held => (RowState::NeedsYou, "Held by Vapor", 1),
            K::Interrupted => (RowState::Paused, "Interrupted", 0),
            K::Budget => (RowState::Paused, "Out of fuel for this mission", 0),
            K::Lanes => (RowState::Paused, "Waiting on its agents", 0),
            K::Lost => (RowState::Paused, "Lost contact", 0),
            K::Other => (RowState::Paused, "Paused", 0),
        },
        A::Ready => (RowState::Ready, "Ready", 0),
        A::Ended => (RowState::Ended, "Ended", 0),
        A::Unknown => (RowState::Working, "No recent signal", 0),
    }
}

fn expected_mission(activity: ChildActivity) -> (RowState, &'static str, u32) {
    match activity {
        ChildActivity::Working { .. } | ChildActivity::Unknown => {
            (RowState::Working, "1 session working", 0)
        }
        ChildActivity::Ready => (RowState::Ready, "1 session ready", 0),
        ChildActivity::Ended => (RowState::Idle, "No work yet", 0),
        paused @ ChildActivity::Paused { .. } => expected_session(paused),
    }
}

#[test]
fn every_activity_on_a_session_shaped_row() {
    for activity in every_activity() {
        let row = row(&session_shaped(activity), CLOCK);
        let (state, sentence, count) = expected_session(activity);
        assert_eq!(row.shape, Shape::Session, "{activity:?}");
        assert_eq!(
            (row.state, row.sentence.as_str(), row.waiting_on_you),
            (state, sentence, count),
            "{activity:?}"
        );
    }
}

#[test]
fn every_activity_on_a_mission_shaped_row() {
    for activity in every_activity() {
        let row = row(&kept(vec![child("task-1", activity)]), CLOCK);
        let (state, sentence, count) = expected_mission(activity);
        assert_eq!(row.shape, Shape::Mission, "{activity:?}");
        assert_eq!(
            (row.state, row.sentence.as_str(), row.waiting_on_you),
            (state, sentence, count),
            "{activity:?}"
        );
    }
}

#[test]
fn pause_kinds_that_need_the_person() {
    let needing: Vec<PauseKind> = PauseKind::ALL
        .into_iter()
        .filter(|kind| kind.needs_person())
        .collect();
    assert_eq!(
        needing,
        [
            PauseKind::Permission,
            PauseKind::Question,
            PauseKind::Plan,
            PauseKind::Auth,
            PauseKind::Limit,
            PauseKind::Error,
            PauseKind::Held,
        ]
    );
}

// spec[verify session.state.unknown]
#[test]
fn unknown_activity_shows_as_working_and_never_needs_you() {
    let row = row(&session_shaped(ChildActivity::Unknown), CLOCK);
    assert_eq!(row.state, RowState::Working);
    assert_eq!(row.waiting_on_you, 0);
}

#[test]
fn a_lost_session_is_paused_until_its_decision_exists() {
    let mut input = session_shaped(paused(PauseKind::Lost));
    assert_eq!(
        (super::state(&input), super::sentence(&input, CLOCK)),
        (RowState::Paused, "Lost contact".to_owned())
    );
    input
        .decisions
        .push(about("task-1", "Resume: lost contact"));
    let row = row(&input, CLOCK);
    assert_eq!(
        (row.state, row.sentence.as_str(), row.waiting_on_you),
        (RowState::NeedsYou, "Needs you: Resume: lost contact", 1)
    );
}

#[test]
fn a_pause_with_its_decision_counts_once() {
    let mut input = kept(vec![
        child("a", paused(PauseKind::Question)),
        child("b", paused(PauseKind::Permission)),
    ]);
    assert_eq!(waiting_on_you(&input), 2);
    assert_eq!(super::sentence(&input, CLOCK), "2 need you");
    input.decisions.push(about("a", "Answer: which branch?"));
    assert_eq!(waiting_on_you(&input), 2);
    input.children.pop();
    assert_eq!(waiting_on_you(&input), 1);
    assert_eq!(
        super::sentence(&input, CLOCK),
        "Needs you: Answer: which branch?"
    );
}

// spec[verify mission.status.one-vocabulary]
#[test]
fn a_repeated_pause_counts_once_but_separate_decisions_each_count() {
    let mut input = session_shaped(paused(PauseKind::Permission));
    let once = row(&input, CLOCK);
    input.children.push(input.children[0].clone());
    assert_eq!(row(&input, CLOCK), once);

    input.decisions.push(about("task-1", "Approve: edit"));
    assert_eq!(waiting_on_you(&input), 1);
    input.decisions.push(about("task-1", "Approve: run tests"));
    assert_eq!(waiting_on_you(&input), 2);
}

// ---------------------------------------------------------------------------
// A session-shaped row is its session
// ---------------------------------------------------------------------------

// The statement that an ephemeral mission with one session looks like that session is
// not yet in the public spec.
#[test]
fn mission_inputs_never_override_a_session_shaped_row() {
    let activities = [
        working(),
        paused(PauseKind::Interrupted),
        ChildActivity::Ready,
        ChildActivity::Ended,
        ChildActivity::Unknown,
    ];
    for activity in activities {
        let (expected, sentence, _) = expected_session(activity);
        for status in [Lifecycle::Active, Lifecycle::Paused, Lifecycle::Ending] {
            for deciding in [false, true] {
                let mut input = session_shaped(activity);
                input.status = status;
                input.deciding = deciding;
                input.pause_reason = PauseReason::Fuel { until_secs: None };
                let row = row(&input, CLOCK);
                assert_eq!(
                    (row.state, row.sentence.as_str()),
                    (expected, sentence),
                    "{activity:?} {status:?} {deciding}"
                );
            }
        }
        // The mission's end does change it.
        let mut input = session_shaped(activity);
        input.status = Lifecycle::Ended;
        assert_eq!(super::state(&input), RowState::Ended, "{activity:?}");
    }
}

#[test]
fn a_session_shaped_row_with_no_record_is_idle_or_queued() {
    let mut input = session_shaped(working());
    input.children.clear();
    input.children_ever = 0;
    assert_eq!(super::state(&input), RowState::Idle);
    input.starts_waiting = 1;
    assert_eq!(
        (super::state(&input), super::sentence(&input, CLOCK)),
        (RowState::Queued, "Queued for a free slot".to_owned())
    );
}

// ---------------------------------------------------------------------------
// Ended absorbs
// ---------------------------------------------------------------------------

#[test]
fn a_decision_on_an_ended_row_never_makes_it_need_you() {
    let mut input = session_shaped(ChildActivity::Ended);
    input.outcome = Some(Outcome::Finished);
    input.decisions = vec![about("task-1", "late approval"), mission_record("late")];
    let row = row(&input, CLOCK);
    assert_eq!(
        (row.state, row.sentence.as_str(), row.waiting_on_you),
        (RowState::Ended, "Finished", 0)
    );
    // A mission whose status ended, with a session that still asks.
    let mut input = kept(vec![child("a", paused(PauseKind::Question))]);
    input.status = Lifecycle::Ended;
    input.decisions.push(mission_record("late"));
    let shown = super::row(&input, CLOCK);
    assert_eq!((shown.state, shown.waiting_on_you), (RowState::Ended, 0));
    // In a mission that has not ended, a Decision the kernel opened about an ended
    // session still waits on the person.
    let mut input = kept(vec![
        child("a", ChildActivity::Ended),
        child("b", working()),
    ]);
    input
        .decisions
        .push(about("a", "Resume: the session ended"));
    let shown = super::row(&input, CLOCK);
    assert_eq!(
        (shown.state, shown.sentence.as_str(), shown.waiting_on_you),
        (
            RowState::NeedsYou,
            "Needs you: Resume: the session ended",
            1
        )
    );
    // Its mission ended: ended, with nothing counted.
    input.status = Lifecycle::Ended;
    assert_eq!(
        (super::state(&input), waiting_on_you(&input)),
        (RowState::Ended, 0)
    );
}

#[test]
fn a_session_shaped_row_with_a_start_waiting_has_not_ended() {
    // Its session ended, but a start waits for a slot: the mission has work pending,
    // so the row is queued, or needs you when something waits on the person.
    let mut input = session_shaped(ChildActivity::Ended);
    input.starts_waiting = 1;
    assert_eq!(
        (super::state(&input), super::sentence(&input, CLOCK)),
        (RowState::Queued, "Queued for a free slot".to_owned())
    );
    input
        .decisions
        .push(mission_record("Approve: start the next one?"));
    assert_eq!(
        (super::state(&input), waiting_on_you(&input)),
        (RowState::NeedsYou, 1)
    );
    input.starts_waiting = 0;
    assert_eq!(
        (super::state(&input), waiting_on_you(&input)),
        (RowState::Ended, 0)
    );
}

#[test]
fn an_ended_row_names_its_outcome() {
    let cases = [
        (None, "Ended"),
        (Some(Outcome::Finished), "Finished"),
        (Some(Outcome::Failed { reason: None }), "Failed"),
        (
            Some(Outcome::Failed {
                reason: Some("API error 529".into()),
            }),
            "Failed: API error 529",
        ),
        (
            Some(Outcome::Failed {
                reason: Some("\u{202E} ".into()),
            }),
            "Failed",
        ),
        (Some(Outcome::Stopped), "Stopped by you"),
        (
            Some(Outcome::Moved {
                to: "Billing".into(),
            }),
            "Moved to Billing",
        ),
    ];
    for (outcome, sentence) in cases {
        let mut input = session_shaped(ChildActivity::Ended);
        input.outcome = outcome.clone();
        assert_eq!(super::sentence(&input, CLOCK), sentence, "{outcome:?}");
    }
}

// ---------------------------------------------------------------------------
// Precedence on a kept mission
// ---------------------------------------------------------------------------

/// Adds to `input` what makes `state` hold, on a kept mission.
fn make_hold(input: &mut MissionRowInput, state: RowState) {
    match state {
        RowState::NeedsYou => input.decisions.push(mission_record("publish 1.8.1?")),
        RowState::Working => input.children.push(child("w", working())),
        RowState::Paused => input
            .children
            .push(child("p", paused(PauseKind::Interrupted))),
        RowState::Queued => input.starts_waiting += 1,
        RowState::Ready => input.children.push(child("r", ChildActivity::Ready)),
        RowState::Waiting => {
            input.next_due = Some(NextDue {
                at_secs: at(1, 1, 0),
                until_secs: None,
            });
        }
        RowState::Idle => input.status = Lifecycle::Active,
        RowState::Ended => input.status = Lifecycle::Ended,
    }
}

/// Pairs that cannot both hold on a kept mission: ended absorbs every other state,
/// waiting and idle exclude each other, and queued holds only with nothing else open,
/// which a ready session is.
fn exclusive(a: RowState, b: RowState) -> bool {
    use RowState::{Ended, Idle, Queued, Ready, Waiting};
    a == Ended
        || b == Ended
        || matches!(
            (a, b),
            (Waiting, Idle) | (Idle, Waiting) | (Queued, Ready) | (Ready, Queued)
        )
}

#[test]
fn each_state_alone() {
    for state in RowState::BY_PRECEDENCE {
        let mut input = kept(Vec::new());
        make_hold(&mut input, state);
        assert_eq!(super::state(&input), state);
    }
}

#[test]
fn every_pair_of_states_shows_the_higher_or_excludes() {
    let order = RowState::BY_PRECEDENCE;
    for (i, &high) in order.iter().enumerate() {
        for &low in &order[i + 1..] {
            let mut input = kept(Vec::new());
            make_hold(&mut input, low);
            make_hold(&mut input, high);
            let shown = super::state(&input);
            if low == RowState::Ended && high != RowState::Idle {
                assert_eq!(shown, RowState::Ended, "{high:?} on an ended mission");
            } else if exclusive(high, low) {
                assert!(shown == high || shown == low, "{high:?} with {low:?}");
            } else {
                assert_eq!(shown, high, "{high:?} over {low:?}");
            }
        }
    }
    // Queued and ready: ready, because a ready session is open.
    let mut input = kept(vec![child("r", ChildActivity::Ready)]);
    input.starts_waiting = 1;
    assert_eq!(super::state(&input), RowState::Ready);
}

// spec[verify mission.status.needs-you-first]
#[test]
fn needs_you_beats_a_fuel_stop() {
    let mut input = kept(vec![child("task-1", paused(PauseKind::Budget))]);
    input.status = Lifecycle::Paused;
    input.pause_reason = PauseReason::Fuel {
        until_secs: Some(at(1, 0, 0)),
    };
    assert_eq!(super::state(&input), RowState::Paused);
    input
        .decisions
        .push(mission_record("Approve: raise the budget?"));
    assert_eq!(super::state(&input), RowState::NeedsYou);
    assert_eq!(
        super::sentence(&input, CLOCK),
        "Needs you: Approve: raise the budget?"
    );
}

// ---------------------------------------------------------------------------
// The design's example sentences
// ---------------------------------------------------------------------------

#[test]
fn example_two_of_three_answered() {
    let mut input = kept(vec![
        child("q1", ChildActivity::Ready),
        child("q2", ChildActivity::Ended),
        child("q3", working()),
    ]);
    input.kept = false;
    input.group = true;
    let row = row(&input, CLOCK);
    assert_eq!(row.shape, Shape::Mission);
    assert_eq!(row.state, RowState::Working);
    assert_eq!(row.sentence, "2 of 3 answered");
    input.children[2].activity = ChildActivity::Ready;
    assert_eq!(super::sentence(&input, CLOCK), "3 of 3 answered");
}

#[test]
fn example_paused_for_fuel_until_midnight() {
    let mut input = kept(Vec::new());
    input.status = Lifecycle::Paused;
    input.pause_reason = PauseReason::Fuel {
        until_secs: Some(at(1, 0, 0)),
    };
    let row = row(&input, CLOCK);
    assert_eq!(row.state, RowState::Paused);
    assert_eq!(row.sentence, "Paused for fuel until 00:00");
    input.pause_reason = PauseReason::Fuel {
        until_secs: Some(at(2, 0, 0)),
    };
    assert_eq!(
        super::sentence(&input, CLOCK),
        "Paused for fuel until Fri 00:00"
    );
    // A stop that ends at this very second, or has ended, names no time.
    for until in [NOW, NOW - 1] {
        input.pause_reason = PauseReason::Fuel {
            until_secs: Some(until),
        };
        assert_eq!(super::sentence(&input, CLOCK), "Paused for fuel");
    }
    input.pause_reason = PauseReason::Fuel {
        until_secs: Some(NOW + 60),
    };
    assert_eq!(
        super::sentence(&input, CLOCK),
        "Paused for fuel until 15:01"
    );
    input.pause_reason = PauseReason::Fuel { until_secs: None };
    assert_eq!(super::sentence(&input, CLOCK), "Paused for fuel");
    input.pause_reason = PauseReason::Person;
    assert_eq!(super::sentence(&input, CLOCK), "Paused");
}

#[test]
fn example_waiting_on_its_agents() {
    let row = row(&session_shaped(paused(PauseKind::Lanes)), CLOCK);
    assert_eq!(row.state, RowState::Paused);
    assert_eq!(row.sentence, "Waiting on its agents");
}

#[test]
fn example_next_tonight_window() {
    let mut input = kept(Vec::new());
    input.next_due = Some(NextDue {
        at_secs: at(1, 1, 0),
        until_secs: Some(at(1, 6, 0)),
    });
    let row = row(&input, CLOCK);
    assert_eq!(row.state, RowState::Waiting);
    assert_eq!(row.sentence, "Next: tonight 01:00\u{2013}06:00");
}

#[test]
fn example_last_work_three_days_ago() {
    let mut input = kept(Vec::new());
    input.last_work_secs = Some(at(0, 9, 0) - 3 * 86_400);
    let row = row(&input, CLOCK);
    assert_eq!(row.state, RowState::Idle);
    assert_eq!(row.sentence, "Last work 3 days ago");
}

#[test]
fn example_needs_you_with_the_question() {
    let mut input = kept(vec![child("task-1", working())]);
    input.title = "Release checks".into();
    input.decisions.push(mission_record("publish 1.8.1?"));
    let row = row(&input, CLOCK);
    assert_eq!(row.state, RowState::NeedsYou);
    assert_eq!(row.sentence, "Needs you: publish 1.8.1?");
    assert_eq!(row.waiting_on_you, 1);
}

// ---------------------------------------------------------------------------
// Mission-shaped rows the design names
// ---------------------------------------------------------------------------

#[test]
fn counts_agree_in_number() {
    assert_eq!(sessions(0), "0 sessions");
    assert_eq!(sessions(1), "1 session");
    assert_eq!(sessions(2), "2 sessions");
    assert_eq!(missions(1), "1 mission");
    let mut input = kept(vec![
        child("a", working()),
        child("b", ChildActivity::Unknown),
    ]);
    assert_eq!(super::sentence(&input, CLOCK), "2 sessions working");
    input.children = vec![
        child("a", paused(PauseKind::Lanes)),
        child("b", paused(PauseKind::Interrupted)),
    ];
    assert_eq!(super::sentence(&input, CLOCK), "2 sessions paused");
    input.children = vec![
        child("a", ChildActivity::Ready),
        child("b", ChildActivity::Ready),
    ];
    assert_eq!(super::sentence(&input, CLOCK), "2 sessions ready");
    input.children.clear();
    input.decisions = vec![mission_record("one"), mission_record("two")];
    assert_eq!(super::sentence(&input, CLOCK), "2 need you");
    input.decisions = vec![mission_record(" \n\t \u{202E}")];
    assert_eq!(super::sentence(&input, CLOCK), "Needs you");
}

#[test]
fn deciding_queued_and_ending() {
    let mut input = kept(Vec::new());
    input.deciding = true;
    assert_eq!(super::state(&input), RowState::Working);
    assert_eq!(super::sentence(&input, CLOCK), "Deciding the next step");
    input.deciding = false;
    input.starts_waiting = 1;
    assert_eq!(super::sentence(&input, CLOCK), "Queued for a free slot");
    input.children = vec![ChildInput {
        queued: true,
        ..child("q", working())
    }];
    input.max_parallel = Some(4);
    assert_eq!(
        super::sentence(&input, CLOCK),
        "2 queued for a free slot (limit 4)"
    );
    let cases = [
        (vec![], "Ending"),
        (vec![child("a", working())], "Ending: stopping 1 session"),
        (
            vec![
                child("a", working()),
                child("b", paused(PauseKind::Lanes)),
                child("c", ChildActivity::Ended),
            ],
            "Ending: stopping 2 sessions",
        ),
    ];
    for (children, sentence) in cases {
        let mut input = kept(children);
        input.status = Lifecycle::Ending;
        let row = row(&input, CLOCK);
        assert_eq!(
            (row.state, row.sentence.as_str()),
            (RowState::Working, sentence)
        );
    }
    assert_eq!(Lifecycle::from(MissionStatus::Paused), Lifecycle::Paused);
    assert_eq!(Lifecycle::from(MissionStatus::Active), Lifecycle::Active);
    assert_eq!(Lifecycle::from(MissionStatus::Ended), Lifecycle::Ended);
}

#[test]
fn waiting_and_idle_belong_to_kept_missions() {
    let mut group = kept(vec![
        child("a", ChildActivity::Ended),
        child("b", ChildActivity::Ended),
    ]);
    group.next_due = Some(NextDue {
        at_secs: at(1, 15, 0),
        until_secs: None,
    });
    assert_eq!(super::sentence(&group, CLOCK), "Next: tomorrow 15:00");
    group.kept = false;
    assert_eq!(super::state(&group), RowState::Ended);
    group.next_due = None;
    assert_eq!(super::state(&group), RowState::Ended);
    group.kept = true;
    assert_eq!(super::sentence(&group, CLOCK), "No work yet");
}

#[test]
fn child_missions_contribute_their_state_and_count() {
    let parent = |state: RowState, waiting_on_you: u32| {
        let mut input = kept(vec![child("a", ChildActivity::Ready)]);
        input.child_missions = vec![ChildMissionInput {
            state,
            waiting_on_you,
        }];
        input
    };
    let cases = [
        (RowState::Working, 0, RowState::Working, "1 mission working"),
        (RowState::Paused, 0, RowState::Paused, "1 mission paused"),
        (RowState::Idle, 0, RowState::Ready, "1 session ready"),
        (RowState::Ended, 0, RowState::Ready, "1 session ready"),
        (RowState::NeedsYou, 2, RowState::NeedsYou, "2 need you"),
        (RowState::NeedsYou, 1, RowState::NeedsYou, "Needs you"),
    ];
    for (child_state, count, shown, sentence) in cases {
        let input = parent(child_state, count);
        let row = row(&input, CLOCK);
        assert_eq!(
            (
                row.shape,
                row.state,
                row.sentence.as_str(),
                row.waiting_on_you
            ),
            (Shape::Mission, shown, sentence, count),
            "{child_state:?}"
        );
    }
    // A queued start waits behind an open child mission.
    let mut input = parent(RowState::Waiting, 0);
    input.children.clear();
    input.starts_waiting = 1;
    assert_eq!(super::state(&input), RowState::Queued);
    input.child_missions[0].state = RowState::Ready;
    assert_eq!(super::state(&input), RowState::Ready);
    assert_eq!(super::sentence(&input, CLOCK), "1 mission ready");
}

// ---------------------------------------------------------------------------
// Time words
// ---------------------------------------------------------------------------

#[test]
fn time_words() {
    let next = |at_secs: u64, until_secs: Option<u64>| {
        let mut input = kept(Vec::new());
        input.next_due = Some(NextDue {
            at_secs,
            until_secs,
        });
        super::sentence(&input, CLOCK)
    };
    assert_eq!(next(at(0, 16, 30), None), "Next: today 16:30");
    assert_eq!(next(at(0, 20, 0), None), "Next: tonight 20:00");
    assert_eq!(next(at(1, 7, 0), None), "Next: tomorrow 07:00");
    assert_eq!(next(at(3, 9, 0), None), "Next: Sat 09:00");
    assert_eq!(next(at(10, 9, 0), None), "Next: Dec 19 09:00");
    assert_eq!(next(at(30, 9, 0), None), "Next: Jan 8 09:00");
    assert_eq!(
        next(at(1, 1, 0), Some(at(3, 1, 0))),
        "Next: tonight 01:00 to Sat 01:00"
    );
    assert_eq!(next(at(0, 9, 0), None), "Next: due");
    assert_eq!(
        next(at(0, 9, 0), Some(at(0, 18, 0))),
        "Next: due until 18:00"
    );
    assert_eq!(next(at(0, 16, 0), Some(at(0, 10, 0))), "Next: today 16:00");

    let last = |secs: u64| {
        let mut input = kept(Vec::new());
        input.last_work_secs = Some(secs);
        super::sentence(&input, CLOCK)
    };
    assert_eq!(last(NOW - 10), "Last work under a minute ago");
    assert_eq!(last(NOW + 600), "Last work under a minute ago");
    assert_eq!(last(NOW - 60), "Last work 1 minute ago");
    assert_eq!(last(NOW - 300), "Last work 5 minutes ago");
    assert_eq!(last(NOW - 3_600), "Last work 1 hour ago");
    assert_eq!(last(NOW - 2 * 3_600), "Last work 2 hours ago");
    assert_eq!(last(at(0, 0, 0) - 60), "Last work yesterday");
    assert_eq!(last(at(0, 0, 0) - 86_400 - 60), "Last work 2 days ago");
}

#[test]
fn the_offset_moves_the_day() {
    // 23:30 UTC on the evening before is 00:30 today at UTC+1: the same instant is
    // today at UTC+1 and yesterday at UTC.
    let mut input = kept(Vec::new());
    input.last_work_secs = Some(at(0, 0, 30));
    let utc = Clock {
        now_secs: at(0, 23, 0),
        utc_offset_secs: 0,
    };
    let plus_one = Clock {
        utc_offset_secs: OFFSET,
        ..utc
    };
    assert_eq!(super::sentence(&input, plus_one), "Last work 22 hours ago");
    assert_eq!(super::sentence(&input, utc), "Last work yesterday");
}

// ---------------------------------------------------------------------------
// Shape, count, records, and the text
// ---------------------------------------------------------------------------

#[test]
fn shape_follows_history_not_state() {
    assert_eq!(shape(&session_shaped(working())), Shape::Session);
    assert_eq!(shape(&kept(vec![child("a", working())])), Shape::Mission);
    let moved = MissionRowInput {
        children_ever: 2,
        ..session_shaped(working())
    };
    assert_eq!(shape(&moved), Shape::Mission);
    let parent = MissionRowInput {
        child_missions: vec![ChildMissionInput {
            state: RowState::Ended,
            waiting_on_you: 0,
        }],
        ..session_shaped(working())
    };
    assert_eq!(shape(&parent), Shape::Mission);
    let named = MissionRowInput {
        name: Some("billing".into()),
        ..session_shaped(working())
    };
    assert_eq!(row(&named, CLOCK).name, None);
    assert_eq!(
        row(&kept(Vec::new()), CLOCK).name.as_deref(),
        Some("billing")
    );
}

#[test]
fn a_resumed_conversation_stays_one_child_and_retired_records_never_drive_it() {
    let mut input = session_shaped(ChildActivity::Ready);
    let retired = |id: &str, activity| ChildInput {
        retired: true,
        ..child(id, activity)
    };
    input.children = vec![
        retired("task-1", paused(PauseKind::Lost)),
        retired("task-2", paused(PauseKind::Question)),
        child("task-3", ChildActivity::Ready),
    ];
    input.decisions.push(about("task-2", "stale"));
    let row = row(&input, CLOCK);
    assert_eq!(row.shape, Shape::Session);
    assert_eq!(
        (row.state, row.sentence.as_str(), row.waiting_on_you),
        (RowState::Ready, "Ready", 0)
    );
    // Only retired records: nothing drives the row.
    input.children.pop();
    assert_eq!(super::state(&input), RowState::Idle);
    input.children_ever = 2;
    assert_eq!(shape(&input), Shape::Mission);
}

#[test]
fn needs_you_counts_open_decisions_at_the_person_stage_of_any_kind() {
    use DecisionStage as G;
    use DecisionState as S;
    let states = [S::Open, S::Answered, S::Expired, S::Withdrawn, S::Other];
    let stages = [G::Rules, G::Program, G::Manager, G::Person, G::Other];
    for state in states {
        for stage in stages {
            let mut input = kept(vec![child("task-1", working())]);
            input.decisions = vec![DecisionInput {
                stage,
                state,
                ..about("task-1", "approve?")
            }];
            let counts = state == S::Open && stage == G::Person;
            assert_eq!(
                waiting_on_you(&input),
                u32::from(counts),
                "{state:?} {stage:?}"
            );
            let expected = if counts {
                RowState::NeedsYou
            } else {
                RowState::Working
            };
            assert_eq!(super::state(&input), expected, "{state:?} {stage:?}");
        }
    }
    // A Decision about a session that moved out does not count.
    let mut input = kept(vec![child("task-1", working())]);
    input.decisions = vec![about("moved-out", "c"), mission_record("a")];
    assert_eq!(waiting_on_you(&input), 1);
}

#[test]
fn the_sentence_and_title_drop_every_hidden_format_character() {
    let hidden = [
        '\u{00AD}',
        '\u{0600}',
        '\u{0605}',
        '\u{061C}',
        '\u{06DD}',
        '\u{070F}',
        '\u{0890}',
        '\u{0891}',
        '\u{08E2}',
        '\u{180E}',
        '\u{200B}',
        '\u{200C}',
        '\u{200D}',
        '\u{200E}',
        '\u{200F}',
        '\u{202A}',
        '\u{202E}',
        '\u{2060}',
        '\u{2064}',
        '\u{2066}',
        '\u{2069}',
        '\u{206F}',
        '\u{FEFF}',
        '\u{FFF9}',
        '\u{FFFB}',
        '\u{110BD}',
        '\u{110CD}',
        '\u{13430}',
        '\u{1343F}',
        '\u{1BCA0}',
        '\u{1BCA3}',
        '\u{1D173}',
        '\u{1D17A}',
        '\u{E0001}',
        '\u{E0020}',
        '\u{E0041}',
        '\u{E007F}',
    ];
    for ch in hidden {
        let mut input = kept(Vec::new());
        input.title = format!("Bill{ch}ing");
        input
            .decisions
            .push(mission_record(&format!("pay{ch}ment")));
        let row = row(&input, CLOCK);
        assert_eq!(
            (row.title.as_str(), row.sentence.as_str()),
            ("Billing", "Needs you: payment"),
            "U+{:04X}",
            u32::from(ch)
        );
    }
    // Emoji sequences keep their joiner and their tags.
    let england = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
    for emoji in ["👩\u{200D}💻", "❤\u{FE0F}\u{200D}🔥", england] {
        let mut input = kept(Vec::new());
        input.title = format!("Team {emoji}");
        assert_eq!(super::row(&input, CLOCK).title, format!("Team {emoji}"));
    }
    // Tags after anything but a black flag, or after the cancel tag, go.
    let mut input = kept(Vec::new());
    input.title = format!("a\u{E0067}b{england}\u{E0067}");
    assert_eq!(super::row(&input, CLOCK).title, format!("ab{england}"));
}

/// The tag character spelling `ascii`.
fn tags(ascii: &str) -> String {
    ascii
        .chars()
        .map(|c| char::from_u32(0xE0000 + u32::from(c)).unwrap())
        .collect()
}

#[test]
fn only_well_formed_tag_sequences_survive() {
    const FLAG: char = '\u{1F3F4}';
    const CANCEL: char = '\u{E007F}';
    let shown = |text: &str| {
        let mut input = kept(Vec::new());
        input.title = format!("t {text} t");
        input.decisions.push(mission_record(&format!("d {text} d")));
        let row = super::row(&input, CLOCK);
        let title = row
            .title
            .trim_start_matches("t ")
            .trim_end_matches(" t")
            .to_owned();
        let sentence = row
            .sentence
            .trim_start_matches("Needs you: d ")
            .trim_end_matches(" d")
            .to_owned();
        assert_eq!(title, sentence, "{text:?}");
        title
    };
    // The three subdivision flags are kept whole.
    for spec in ["gbeng", "gbsct", "gbwls"] {
        let flag = format!("{FLAG}{}{CANCEL}", tags(spec));
        assert_eq!(shown(&flag), flag, "{spec}");
    }
    let removed = [
        format!("{FLAG}{}", tags("gbeng")),
        format!("{FLAG}{}x", tags("gbeng")),
        format!("{FLAG}{}{CANCEL}", tags(&"a".repeat(17))),
        format!("{FLAG}{}{CANCEL}", tags("gb eng")),
        format!("{FLAG}{}{CANCEL}", tags("GBENG")),
        format!("{FLAG}{}{CANCEL}", tags("gb-eng")),
        format!("{FLAG}{CANCEL}"),
        format!("{FLAG}{}", tags(&"hidden text ".repeat(50))),
    ];
    for text in &removed {
        let kept = shown(text);
        assert!(!kept.chars().any(tag), "{text:?} kept {kept:?}");
        assert!(kept.starts_with(FLAG), "{text:?}: the flag stays");
    }
    assert_eq!(shown(&format!("x{CANCEL}y{}", tags("gbeng"))), "xy");
    // 16 is the most a flag carries.
    let sixteen = format!("{FLAG}{}{CANCEL}", tags(&"a".repeat(16)));
    assert_eq!(shown(&sixteen), sixteen);
    // A kept sequence is never split by the cut.
    let england = format!("{FLAG}{}{CANCEL}", tags("gbeng"));
    for n in 60..80 {
        let mut input = kept(Vec::new());
        input.decisions.push(mission_record(&format!(
            "{}{england}{}",
            "a".repeat(n),
            "b".repeat(10)
        )));
        let sentence = super::sentence(&input, CLOCK);
        let has_flag = sentence.contains(FLAG);
        assert_eq!(
            has_flag,
            sentence.contains(england.as_str()),
            "{n}: {sentence:?}"
        );
        assert!(has_flag || !sentence.chars().any(tag), "{n}: {sentence:?}");
    }
}

#[test]
fn the_sentence_drops_hidden_characters() {
    let text = "pay\u{202E}ment\u{200B}\u{0007}\u{2066}due\u{2069}?";
    let mut input = kept(Vec::new());
    input.decisions.push(mission_record(text));
    assert_eq!(super::sentence(&input, CLOCK), "Needs you: payment due?");
}

#[test]
fn non_ascii_text_is_cut_by_character() {
    let text = "Überprüfe die Zahlung für 東京 und 🚀 ".repeat(6);
    let mut input = kept(Vec::new());
    input.title = "Ünïcödé 請求".into();
    input.decisions.push(mission_record(&text));
    let row = row(&input, CLOCK);
    // 79 characters fit, the space before the cut is trimmed, and the mark is added.
    assert_eq!(row.sentence.chars().count(), SENTENCE_LIMIT - 1);
    assert!(
        row.sentence.len() > SENTENCE_LIMIT,
        "bytes exceed characters"
    );
    assert!(
        row.sentence
            .starts_with("Needs you: Überprüfe die Zahlung für 東京 und 🚀 Überprüfe")
    );
    assert!(row.sentence.ends_with(CUT_MARK));
    assert_eq!(row.title, "Ünïcödé 請求");
    let exact = format!("{}{}", "Needs you: ", "é".repeat(SENTENCE_LIMIT - 11));
    assert_eq!(fit(&exact, SENTENCE_LIMIT), exact);
}

#[test]
fn the_cut_keeps_marks_joiners_and_flags_whole() {
    let pad = |n: usize| "a".repeat(n);
    // A decomposed accent right after the cut: its letter goes too.
    let cut = fit(&format!("{}e\u{0301}{}", pad(78), pad(10)), SENTENCE_LIMIT);
    assert_eq!(cut, format!("{}…", pad(78)));
    let cut = fit(&format!("{}e\u{0301}{}", pad(77), pad(10)), SENTENCE_LIMIT);
    assert_eq!(cut, format!("{}e\u{0301}…", pad(77)));
    // A joiner sequence across the cut: no dangling joiner.
    let cut = fit(
        &format!("{}👩\u{200D}💻{}", pad(77), pad(10)),
        SENTENCE_LIMIT,
    );
    assert!(!cut.contains('\u{200D}'), "{cut:?}");
    assert_eq!(cut, format!("{}…", pad(77)));
    // A variation selector stays with its character or both go.
    let cut = fit(&format!("{}❤\u{FE0F}{}", pad(78), pad(10)), SENTENCE_LIMIT);
    assert_eq!(cut, format!("{}…", pad(78)));
    // An emoji tag sequence is not split.
    let england = "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}";
    for n in 73..79 {
        let cut = fit(&format!("{}{england}{}", pad(n), pad(10)), SENTENCE_LIMIT);
        assert!(
            cut == format!("{}…", pad(n)) || cut == format!("{}{england}…", pad(n)),
            "{n}: {cut:?}"
        );
    }
    // A flag's two regional indicators are not split.
    let cut = fit(&format!("{}🇩🇪{}", pad(78), pad(10)), SENTENCE_LIMIT);
    assert_eq!(cut, format!("{}…", pad(78)));
    let cut = fit(&format!("{}🇩🇪{}", pad(77), pad(10)), SENTENCE_LIMIT);
    assert_eq!(cut, format!("{}🇩🇪…", pad(77)));
}

// ---------------------------------------------------------------------------
// The wire
// ---------------------------------------------------------------------------

#[test]
fn row_serialises_with_snake_case_words() {
    let mut input = kept(vec![child("task-1", paused(PauseKind::Question))]);
    input
        .decisions
        .push(about("task-1", "Answer: publish 1.8.1?"));
    let row = row(&input, CLOCK);
    let json = serde_json::to_value(&row).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "shape": "mission",
            "state": "needs_you",
            "sentence": "Needs you: Answer: publish 1.8.1?",
            "waiting_on_you": 1,
            "title": "Billing",
            "name": "billing",
        })
    );
    let back: MissionRow = serde_json::from_value(json).unwrap();
    assert_eq!(back, row);
    let session = super::row(&session_shaped(working()), CLOCK);
    assert!(
        serde_json::to_value(&session)
            .unwrap()
            .get("name")
            .is_none()
    );
}

#[test]
fn input_serialises_with_the_design_spellings() {
    let mut input = session_shaped(paused(PauseKind::Question));
    input.children.push(ChildInput {
        queued: true,
        retired: true,
        ..child(
            "b",
            ChildActivity::Working {
                phase: Some(Phase::Thinking),
            },
        )
    });
    input.decisions.push(about("task-1", "x"));
    input.pause_reason = PauseReason::Fuel {
        until_secs: Some(5),
    };
    input.outcome = Some(Outcome::Failed {
        reason: Some("exit 2".into()),
    });
    let json = serde_json::to_value(&input).unwrap();
    assert_eq!(
        json["children"],
        serde_json::json!([
            {"session": "task-1", "activity": "paused", "pause": "question", "queued": false, "retired": false},
            {"session": "b", "activity": "working", "phase": "thinking", "queued": true, "retired": true},
        ])
    );
    assert_eq!(
        json["decisions"][0],
        serde_json::json!({"subject": {"kind": "session", "id": "task-1"}, "state": "open", "stage": "person", "text": "x"})
    );
    assert_eq!(
        json["pause_reason"],
        serde_json::json!({"by": "fuel", "until_secs": 5})
    );
    assert_eq!(
        json["outcome"],
        serde_json::json!({"outcome": "failed", "reason": "exit 2"})
    );
    assert_eq!(json["status"], "active");
}

#[test]
fn a_group_that_needs_you_shows_its_progress() {
    let mut input = kept(vec![
        child("q1", ChildActivity::Ready),
        child("q2", ChildActivity::Ended),
        child("q3", paused(PauseKind::Question)),
    ]);
    input.kept = false;
    input.group = true;
    let row = row(&input, CLOCK);
    assert_eq!(
        (row.state, row.sentence.as_str(), row.waiting_on_you),
        (RowState::NeedsYou, "Asked you \u{b7} 2 of 3 answered", 1)
    );
    input.decisions.push(about("q3", "Answer: legacy branch?"));
    assert_eq!(
        super::sentence(&input, CLOCK),
        "Needs you: Answer: legacy branch? \u{b7} 2 of 3 answered"
    );
    input.decisions.push(mission_record("Combine the answers?"));
    assert_eq!(
        super::sentence(&input, CLOCK),
        "2 need you \u{b7} 2 of 3 answered"
    );
    // A long text is cut so the progress stays.
    input.decisions = vec![about("q3", &"word ".repeat(40))];
    let sentence = super::sentence(&input, CLOCK);
    assert!(sentence.chars().count() <= SENTENCE_LIMIT, "{sentence}");
    assert!(
        sentence.ends_with("\u{2026} \u{b7} 2 of 3 answered"),
        "{sentence}"
    );
}

#[test]
fn a_child_mission_keeps_a_parent_that_is_not_kept_from_ending() {
    for state in [RowState::Idle, RowState::Waiting] {
        let mut input = kept(vec![child("a", ChildActivity::Ended)]);
        input.kept = false;
        input.child_missions = vec![ChildMissionInput {
            state,
            waiting_on_you: 0,
        }];
        assert_eq!(super::state(&input), state);
    }
}

// ---------------------------------------------------------------------------
// The generated truth table
// ---------------------------------------------------------------------------

/// The rulings, written out separately from the function: what a row shows, and how
/// many things wait on the person.
fn oracle(i: &MissionRowInput) -> (RowState, u32) {
    use ChildActivity as A;
    let session = !i.kept && i.children_ever <= 1 && i.child_missions.is_empty();
    let live: Vec<&ChildInput> = i.children.iter().filter(|c| !c.retired).collect();
    let has_ended = i.status == Lifecycle::Ended
        || (session
            && !live.is_empty()
            && live.iter().all(|c| !c.queued && c.activity == A::Ended)
            && i.starts_waiting == 0);
    if has_ended {
        return (RowState::Ended, 0);
    }
    let running: Vec<&&ChildInput> = live.iter().filter(|c| !c.queued).collect();
    let counted: Vec<&DecisionInput> = i
        .decisions
        .iter()
        .filter(|d| d.state == DecisionState::Open && d.stage == DecisionStage::Person)
        .filter(|d| match &d.subject {
            RecordSubject::Mission => true,
            RecordSubject::Session { id } => live.iter().any(|c| &c.session == id),
        })
        .collect();
    let mut uncovered: Vec<&str> = running
        .iter()
        .filter(|c| matches!(c.activity, A::Paused { pause } if pause.needs_person()))
        .filter(|c| {
            !counted.iter().any(|d| {
                d.subject
                    == RecordSubject::Session {
                        id: c.session.clone(),
                    }
            })
        })
        .map(|c| c.session.as_str())
        .collect();
    uncovered.sort_unstable();
    uncovered.dedup();
    let count = u32::try_from(counted.len() + uncovered.len()).unwrap()
        + i.child_missions
            .iter()
            .map(|m| m.waiting_on_you)
            .sum::<u32>();
    if count > 0 {
        return (RowState::NeedsYou, count);
    }
    let any = |f: &dyn Fn(&A) -> bool| running.iter().any(|c| f(&c.activity));
    let is_working = |a: &A| matches!(a, A::Working { .. } | A::Unknown);
    let is_paused = |a: &A| matches!(a, A::Paused { .. });
    let is_ready = |a: &A| *a == A::Ready;
    let queued = live.iter().any(|c| c.queued) || i.starts_waiting > 0;
    if session {
        let state = if any(&is_working) {
            RowState::Working
        } else if any(&is_paused) {
            RowState::Paused
        } else if queued {
            RowState::Queued
        } else if any(&is_ready) {
            RowState::Ready
        } else if live.is_empty() {
            RowState::Idle
        } else {
            RowState::Ended
        };
        return (state, 0);
    }
    let open_missions = i.child_missions.iter().any(|m| {
        matches!(
            m.state,
            RowState::NeedsYou
                | RowState::Working
                | RowState::Paused
                | RowState::Queued
                | RowState::Ready
        )
    });
    let mut holds = vec![];
    if i.deciding || i.status == Lifecycle::Ending || any(&is_working) {
        holds.push(RowState::Working);
    }
    if i.status == Lifecycle::Paused || any(&is_paused) {
        holds.push(RowState::Paused);
    }
    if any(&is_ready) {
        holds.push(RowState::Ready);
    }
    let own_open = any(&is_working) || any(&is_paused) || any(&is_ready);
    if queued && !own_open && !open_missions {
        holds.push(RowState::Queued);
    }
    if i.kept {
        holds.push(if i.next_due.is_some() {
            RowState::Waiting
        } else {
            RowState::Idle
        });
    } else {
        holds.push(RowState::Ended);
    }
    holds.extend(i.child_missions.iter().map(|m| m.state));
    (holds.into_iter().max().unwrap(), 0)
}

#[test]
fn generated_truth_table_matches_the_rulings() {
    let queued = ChildInput {
        queued: true,
        ..child("", working())
    };
    let retired = ChildInput {
        retired: true,
        ..child("", paused(PauseKind::Question))
    };
    let kinds: Vec<ChildInput> = vec![
        child("", working()),
        child("", ChildActivity::Unknown),
        child("", paused(PauseKind::Permission)),
        child("", paused(PauseKind::Lost)),
        child("", paused(PauseKind::Interrupted)),
        child("", ChildActivity::Ready),
        child("", ChildActivity::Ended),
        queued,
        retired,
    ];
    let mut sets: Vec<Vec<ChildInput>> = vec![Vec::new()];
    for (a, first) in kinds.iter().enumerate() {
        sets.push(vec![first.clone()]);
        for second in &kinds[a..] {
            sets.push(vec![first.clone(), second.clone()]);
        }
    }
    for set in &mut sets {
        for (n, c) in set.iter_mut().enumerate() {
            c.session = format!("c{n}");
        }
    }
    sets.push(vec![
        child("c0", paused(PauseKind::Lost)),
        child("c0", paused(PauseKind::Permission)),
        child("c1", paused(PauseKind::Question)),
        child("c0", paused(PauseKind::Permission)),
    ]);
    let shapes = [(false, 0), (false, 1), (false, 2), (true, 1)];
    let child_missions = [
        vec![],
        vec![ChildMissionInput {
            state: RowState::Working,
            waiting_on_you: 0,
        }],
        vec![ChildMissionInput {
            state: RowState::Idle,
            waiting_on_you: 0,
        }],
        vec![ChildMissionInput {
            state: RowState::NeedsYou,
            waiting_on_you: 1,
        }],
    ];
    let decision_sets = [
        vec![],
        vec![mission_record("m")],
        vec![about("c0", "s")],
        vec![DecisionInput {
            stage: DecisionStage::Manager,
            ..mission_record("m")
        }],
    ];
    let statuses = [
        Lifecycle::Active,
        Lifecycle::Paused,
        Lifecycle::Ending,
        Lifecycle::Ended,
    ];
    let (mut cells, mut differ, mut seen) = (0_usize, 0_usize, [false; 8]);
    let mut input = kept(Vec::new());
    for (kept, ever) in shapes {
        for missions in &child_missions {
            for status in statuses {
                for set in &sets {
                    for decisions in &decision_sets {
                        for flags in 0..8_u8 {
                            input.kept = kept;
                            input.children_ever = ever;
                            input.child_missions.clone_from(missions);
                            input.status = status;
                            input.children.clone_from(set);
                            input.decisions.clone_from(decisions);
                            input.deciding = flags & 1 != 0;
                            input.starts_waiting = u32::from(flags & 2 != 0);
                            input.next_due = (flags & 4 != 0).then_some(NextDue {
                                at_secs: at(1, 1, 0),
                                until_secs: None,
                            });
                            let got = (state(&input), waiting_on_you(&input));
                            cells += 1;
                            seen[got.0 as usize] = true;
                            if got != oracle(&input) {
                                differ += 1;
                                if differ == 1 {
                                    eprintln!("{input:?}: {got:?}, rulings {:?}", oracle(&input));
                                }
                            }
                            // The word and the count agree.
                            assert_eq!(got.0 == RowState::NeedsYou, got.1 > 0, "{input:?}");
                        }
                    }
                }
            }
        }
    }
    assert_eq!(
        differ, 0,
        "{differ} of {cells} cells differ from the rulings"
    );
    assert!(seen.iter().all(|s| *s), "every state appears: {seen:?}");
}

// ---------------------------------------------------------------------------
// Properties
// ---------------------------------------------------------------------------

fn any_activity() -> impl Strategy<Value = ChildActivity> {
    prop::sample::select(every_activity())
}

fn any_text() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-z ?.]{0,20}",
        proptest::string::string_regex("\\PC{0,100}").unwrap(),
        ".{0,40}",
        Just("é".repeat(300)),
        Just("a\u{0301}👩\u{200D}💻🇩🇪\u{202E}".repeat(20)),
    ]
}

fn any_child() -> impl Strategy<Value = ChildInput> {
    ("[a-c]", any_activity(), any::<bool>(), any::<bool>()).prop_map(
        |(session, activity, queued, retired)| ChildInput {
            session,
            activity,
            queued,
            retired,
        },
    )
}

fn any_record() -> impl Strategy<Value = DecisionInput> {
    (
        prop::option::of("[a-d]"),
        prop::sample::select(vec![
            DecisionState::Open,
            DecisionState::Answered,
            DecisionState::Expired,
            DecisionState::Withdrawn,
            DecisionState::Other,
        ]),
        prop::sample::select(vec![
            DecisionStage::Rules,
            DecisionStage::Program,
            DecisionStage::Manager,
            DecisionStage::Person,
            DecisionStage::Other,
        ]),
        any_text(),
    )
        .prop_map(|(id, state, stage, text)| DecisionInput {
            subject: id.map_or(RecordSubject::Mission, |id| RecordSubject::Session { id }),
            state,
            stage,
            text,
        })
}

fn any_time() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(0),
        Just(u64::MAX),
        (NOW - 40 * 86_400)..(NOW + 40 * 86_400),
        any::<u64>(),
    ]
}

fn any_child_mission() -> impl Strategy<Value = ChildMissionInput> {
    (
        prop::sample::select(RowState::BY_PRECEDENCE.to_vec()),
        0u32..3,
    )
        .prop_map(|(state, waiting_on_you)| ChildMissionInput {
            state,
            waiting_on_you,
        })
}

fn any_outcome() -> impl Strategy<Value = Option<Outcome>> {
    prop::option::of(prop_oneof![
        Just(Outcome::Finished),
        Just(Outcome::Stopped),
        prop::option::of(any_text()).prop_map(|reason| Outcome::Failed { reason }),
        any_text().prop_map(|to| Outcome::Moved { to }),
    ])
}

prop_compose! {
    fn any_input()(
        status in prop::sample::select(vec![
            Lifecycle::Active,
            Lifecycle::Paused,
            Lifecycle::Ending,
            Lifecycle::Ended,
        ]),
        fuel in prop::option::of(prop::option::of(any_time())),
        kept in any::<bool>(),
        group in any::<bool>(),
        title in any_text(),
        name in prop::option::of("[a-z]{1,8}"),
        children_ever in 0u32..4,
        child_missions in prop::collection::vec(any_child_mission(), 0..2),
        children in prop::collection::vec(any_child(), 0..5),
        deciding in any::<bool>(),
        decisions in prop::collection::vec(any_record(), 0..4),
        starts_waiting in prop_oneof![Just(0u32), Just(u32::MAX), 0u32..3],
        next_due in prop::option::of((any_time(), prop::option::of(any_time()))),
        last_work_secs in prop::option::of(any_time()),
        max_parallel in prop::option::of(any::<u32>()),
        outcome in any_outcome(),
    ) -> MissionRowInput {
        MissionRowInput {
            status,
            pause_reason: fuel.map_or(PauseReason::Person, |until_secs| PauseReason::Fuel { until_secs }),
            kept,
            group,
            title,
            name,
            children_ever,
            child_missions,
            children,
            deciding,
            decisions,
            starts_waiting,
            next_due: next_due.map(|(at_secs, until_secs)| NextDue { at_secs, until_secs }),
            last_work_secs,
            max_parallel,
            outcome,
        }
    }
}

fn any_clock() -> impl Strategy<Value = Clock> {
    (
        any_time(),
        prop_oneof![Just(0), Just(OFFSET), -50_400i32..=50_400, any::<i32>()],
    )
        .prop_map(|(now_secs, utc_offset_secs)| Clock {
            now_secs,
            utc_offset_secs,
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]

    #[test]
    fn sentence_is_bounded_and_deterministic(input in any_input(), clock in any_clock()) {
        let first = row(&input, clock);
        prop_assert!(first.sentence.chars().count() <= SENTENCE_LIMIT, "{:?}", first.sentence);
        prop_assert!(!first.sentence.is_empty());
        prop_assert!(!first.sentence.chars().any(|c| c.is_control() || is_hidden_format(c)));
        prop_assert!(!first.sentence.contains("\u{200D}\u{2026}"), "{:?}", first.sentence);
        prop_assert_eq!(row(&input.clone(), clock), first.clone());
        prop_assert_eq!(first.state, state(&input));
        prop_assert_eq!(first.waiting_on_you, waiting_on_you(&input));
        prop_assert_eq!(first.state == RowState::NeedsYou, first.waiting_on_you > 0);
        if first.shape == Shape::Session {
            prop_assert!(first.name.is_none());
            prop_assert!(!matches!(first.state, RowState::Waiting));
        }
    }

    #[test]
    fn a_decision_never_lowers_a_row_that_has_not_ended(
        input in any_input(),
        record in any_record(),
    ) {
        let before = state(&input);
        let mut more = input.clone();
        more.decisions.push(record);
        if before == RowState::Ended && ended(&input) {
            prop_assert_eq!(state(&more), RowState::Ended);
        } else {
            prop_assert!(state(&more) >= before);
            prop_assert!(waiting_on_you(&more) >= waiting_on_you(&input));
        }
    }
}
