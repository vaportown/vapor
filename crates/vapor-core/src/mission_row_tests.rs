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
    }
}

fn working() -> ChildActivity {
    ChildActivity::Working { phase: None }
}

fn paused(kind: PauseKind) -> ChildActivity {
    ChildActivity::Paused { kind }
}

/// An ephemeral mission with one working session: drawn as that session.
fn session_shaped(activity: ChildActivity) -> MissionRowInput {
    MissionRowInput {
        status: Lifecycle::Active,
        pause_reason: PauseReason::Person,
        kept: false,
        group: false,
        title: "Fix the release asset hash".into(),
        name: None,
        children_ever: 1,
        child_missions: 0,
        children: vec![child("task-1", activity)],
        deciding: false,
        decisions: Vec::new(),
        starts_waiting: 0,
        next_due: None,
        last_work_secs: None,
        max_parallel: None,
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

fn expected_session(activity: ChildActivity) -> (RowState, &'static str) {
    use ChildActivity as A;
    use PauseKind as K;
    match activity {
        A::Working { phase: None } => (RowState::Working, "Working"),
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
        ),
        A::Paused { kind } => match kind {
            K::Permission => (RowState::NeedsYou, "Needs approval"),
            K::Question => (RowState::NeedsYou, "Asked you"),
            K::Plan => (RowState::NeedsYou, "Plan to approve"),
            K::Auth => (RowState::NeedsYou, "Sign-in needed"),
            K::Limit => (RowState::NeedsYou, "Usage limit"),
            K::Error => (RowState::NeedsYou, "Stopped on an error"),
            K::Held => (RowState::NeedsYou, "Held by Vapor"),
            K::Interrupted => (RowState::Paused, "Interrupted"),
            K::Budget => (RowState::Paused, "Out of fuel for this mission"),
            K::Lanes => (RowState::Paused, "Waiting on its agents"),
            K::Lost => (RowState::Paused, "Process lost"),
            K::Other => (RowState::Paused, "Paused"),
        },
        A::Ready => (RowState::Ready, "Ready"),
        A::Ended => (RowState::Ended, "Ended"),
        A::Unknown => (RowState::Working, "No recent signal"),
    }
}

fn expected_mission(activity: ChildActivity) -> (RowState, &'static str) {
    match activity {
        ChildActivity::Working { .. } | ChildActivity::Unknown => {
            (RowState::Working, "1 session working")
        }
        ChildActivity::Ready => (RowState::Ready, "1 session ready"),
        ChildActivity::Ended => (RowState::Idle, "No work yet"),
        paused @ ChildActivity::Paused { .. } => expected_session(paused),
    }
}

#[test]
fn every_activity_on_a_session_shaped_row() {
    for activity in every_activity() {
        let input = session_shaped(activity);
        let row = row(&input, CLOCK);
        let (state, sentence) = expected_session(activity);
        assert_eq!(row.shape, Shape::Session, "{activity:?}");
        assert_eq!(
            (row.state, row.sentence.as_str()),
            (state, sentence),
            "{activity:?}"
        );
        assert_eq!(row.needs_you, 0, "{activity:?}");
    }
}

#[test]
fn every_activity_on_a_mission_shaped_row() {
    for activity in every_activity() {
        let input = kept(vec![child("task-1", activity)]);
        let row = row(&input, CLOCK);
        let (state, sentence) = expected_mission(activity);
        assert_eq!(row.shape, Shape::Mission, "{activity:?}");
        assert_eq!(
            (row.state, row.sentence.as_str()),
            (state, sentence),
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
    assert_eq!(row.needs_you, 0);
}

#[test]
fn todays_session_records_map_to_an_activity() {
    use AttentionKind as K;
    use TaskState as S;
    let cases = [
        (S::Launching, None, working()),
        (S::Working, None, working()),
        (S::Waiting, None, working()),
        (S::Idle, None, ChildActivity::Ready),
        (S::Exited, None, ChildActivity::Ended),
        (S::Failed, None, ChildActivity::Ended),
        (
            S::Waiting,
            Some(K::Permission),
            paused(PauseKind::Permission),
        ),
        (S::Working, Some(K::Question), paused(PauseKind::Question)),
        (S::Idle, Some(K::Auth), paused(PauseKind::Auth)),
        (S::Waiting, Some(K::Limit), paused(PauseKind::Limit)),
        (S::Launching, Some(K::Error), paused(PauseKind::Error)),
        (S::Exited, Some(K::Question), ChildActivity::Ended),
        (S::Failed, Some(K::Error), ChildActivity::Ended),
    ];
    for (state, attention, expected) in cases {
        assert_eq!(
            ChildActivity::from_task(state, attention),
            expected,
            "{state:?} {attention:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Precedence
// ---------------------------------------------------------------------------

/// Adds to `input` what makes `state` hold, on a kept mission.
fn make_hold(input: &mut MissionRowInput, state: RowState) {
    match state {
        RowState::NeedsYou => input.decisions.push(mission_record("publish 1.8.1?")),
        RowState::Working => input.children.push(child("w", working())),
        RowState::Paused => input
            .children
            .push(child("p", paused(PauseKind::Interrupted))),
        RowState::Queued => input.children.push(ChildInput {
            queued: true,
            ..child("q", working())
        }),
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

/// Waiting and idle are defined on a mission that has not ended, and waiting means
/// something is due while idle means nothing is: these pairs cannot both hold.
fn exclusive(a: RowState, b: RowState) -> bool {
    use RowState::{Ended, Idle, Waiting};
    matches!(
        (a, b),
        (Waiting, Idle)
            | (Idle, Waiting)
            | (Waiting, Ended)
            | (Ended, Waiting)
            | (Idle, Ended)
            | (Ended, Idle)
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
fn every_pair_of_states_shows_the_higher() {
    let order = RowState::BY_PRECEDENCE;
    for (i, &high) in order.iter().enumerate() {
        for &low in &order[i + 1..] {
            assert!(high > low);
            let mut input = kept(Vec::new());
            make_hold(&mut input, low);
            make_hold(&mut input, high);
            let shown = super::state(&input);
            if exclusive(high, low) {
                assert!(shown == high || shown == low, "{high:?} with {low:?}");
            } else {
                assert_eq!(shown, high, "{high:?} over {low:?}");
                // The order the conditions were added in does not matter.
                let mut other = kept(Vec::new());
                make_hold(&mut other, high);
                make_hold(&mut other, low);
                assert_eq!(
                    super::state(&other),
                    high,
                    "{high:?} over {low:?}, reversed"
                );
            }
        }
    }
}

#[test]
fn every_pair_on_a_session_shaped_row() {
    // A session-shaped row has one session; the pairs it can hold come from records, the
    // mission's own pause, a queued prompt, and the session's activity.
    let activities = [
        (RowState::Working, working()),
        (RowState::Paused, paused(PauseKind::Lanes)),
        (RowState::Ready, ChildActivity::Ready),
        (RowState::Ended, ChildActivity::Ended),
    ];
    for (state, activity) in activities {
        let mut input = session_shaped(activity);
        input.decisions.push(decision(
            RecordSubject::Session {
                id: "task-1".into(),
            },
            "legacy branch?",
        ));
        assert_eq!(super::state(&input), RowState::NeedsYou, "{state:?}");
        input.decisions.clear();
        input.status = Lifecycle::Paused;
        let expected = state.max(RowState::Paused);
        assert_eq!(super::state(&input), expected, "paused over {state:?}");
    }
    let mut input = session_shaped(ChildActivity::Ended);
    input.children[0].queued = true;
    assert_eq!(super::state(&input), RowState::Queued);
    assert_eq!(super::sentence(&input, CLOCK), "Queued for a free slot");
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
    input.decisions.push(mission_record("raise the budget?"));
    assert_eq!(super::state(&input), RowState::NeedsYou);
    assert_eq!(
        super::sentence(&input, CLOCK),
        "Needs you: raise the budget?"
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
    // All answered: the row is ready and says so the same way.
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
    // Further than a day, the day is named; with no time, none is given.
    input.pause_reason = PauseReason::Fuel {
        until_secs: Some(at(2, 0, 0)),
    };
    assert_eq!(
        super::sentence(&input, CLOCK),
        "Paused for fuel until Fri 00:00"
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
    assert_eq!(row.needs_you, 1);
}

// ---------------------------------------------------------------------------
// Sentences the design leaves open
// ---------------------------------------------------------------------------

#[test]
fn counts_agree_in_number() {
    assert_eq!(sessions(0), "0 sessions");
    assert_eq!(sessions(1), "1 session");
    assert_eq!(sessions(2), "2 sessions");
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
        child("a", paused(PauseKind::Question)),
        child("b", paused(PauseKind::Auth)),
    ];
    assert_eq!(super::sentence(&input, CLOCK), "2 sessions need you");
    input.children = vec![
        child("a", ChildActivity::Ready),
        child("b", ChildActivity::Ready),
    ];
    assert_eq!(super::sentence(&input, CLOCK), "2 sessions ready");
    input.children.clear();
    input.decisions = vec![mission_record("one"), mission_record("two")];
    assert_eq!(super::sentence(&input, CLOCK), "2 need you");
    input.decisions = vec![mission_record(" \n\t ")];
    assert_eq!(super::sentence(&input, CLOCK), "Needs you");
}

#[test]
fn deciding_and_queued() {
    let mut input = kept(Vec::new());
    input.deciding = true;
    assert_eq!(super::state(&input), RowState::Working);
    assert_eq!(super::sentence(&input, CLOCK), "Deciding the next step");
    input.deciding = false;
    let queued = || ChildInput {
        queued: true,
        ..child("q", working())
    };
    input.children = vec![queued()];
    assert_eq!(super::sentence(&input, CLOCK), "Queued for a free slot");
    input.children = vec![queued(), queued()];
    input.max_parallel = Some(4);
    assert_eq!(
        super::sentence(&input, CLOCK),
        "2 queued for a free slot (limit 4)"
    );
}

#[test]
fn ended_and_idle_without_work() {
    let mut input = kept(Vec::new());
    assert_eq!(super::sentence(&input, CLOCK), "No work yet");
    input.status = Lifecycle::Ended;
    input.next_due = Some(NextDue {
        at_secs: at(1, 1, 0),
        until_secs: None,
    });
    assert_eq!(super::state(&input), RowState::Ended);
    assert_eq!(super::sentence(&input, CLOCK), "Ended");
    // An ephemeral mission whose sessions all ended and that waits on a timer.
    let mut group = kept(vec![
        child("a", ChildActivity::Ended),
        child("b", ChildActivity::Ended),
    ]);
    group.kept = false;
    group.next_due = Some(NextDue {
        at_secs: at(1, 15, 0),
        until_secs: None,
    });
    assert_eq!(super::sentence(&group, CLOCK), "Next: tomorrow 15:00");
}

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
    // A window whose end is before its start has no end.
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
// Shape, count, and the limit
// ---------------------------------------------------------------------------

// The statement that an ephemeral mission with one session looks like that session is
// not yet in the public spec.
#[test]
fn shape_follows_history_not_state() {
    let one = session_shaped(working());
    assert_eq!(shape(&one), Shape::Session);
    // Kept with one session: a mission.
    assert_eq!(shape(&kept(vec![child("a", working())])), Shape::Mission);
    // Had two sessions and one moved out: still a mission.
    let moved = MissionRowInput {
        children_ever: 2,
        ..session_shaped(working())
    };
    assert_eq!(shape(&moved), Shape::Mission);
    let parent = MissionRowInput {
        child_missions: 1,
        ..session_shaped(working())
    };
    assert_eq!(shape(&parent), Shape::Mission);
    // A session-shaped row shows no mission name.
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
fn needs_you_counts_the_mission_and_its_sessions_only() {
    let mut input = kept(vec![child("task-1", working())]);
    input.decisions = vec![
        mission_record("a"),
        decision(
            RecordSubject::Session {
                id: "task-1".into(),
            },
            "b",
        ),
        decision(
            RecordSubject::Session {
                id: "moved-out".into(),
            },
            "c",
        ),
    ];
    assert_eq!(needs_you(&input), 2);
    input.decisions.truncate(1);
    input.decisions[0].subject = RecordSubject::Session {
        id: "moved-out".into(),
    };
    assert_eq!(needs_you(&input), 0);
    assert_eq!(super::state(&input), RowState::Working);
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
    // Exactly at the limit, nothing is cut.
    let exact = format!("{}{}", "Needs you: ", "é".repeat(SENTENCE_LIMIT - 11));
    assert_eq!(fit(&exact), exact);
}

#[test]
fn needs_you_counts_open_decisions_at_the_person_stage_of_any_kind() {
    // The filter is in this function: the caller passes every Decision with its state
    // and stage. Only open ones at the person stage count.
    use DecisionStage as G;
    use DecisionState as S;
    let states = [S::Open, S::Answered, S::Expired, S::Withdrawn, S::Other];
    let stages = [G::Rules, G::Program, G::Manager, G::Person, G::Other];
    for state in states {
        for stage in stages {
            let mut input = kept(vec![child("task-1", working())]);
            input.decisions = vec![DecisionInput {
                subject: RecordSubject::Session {
                    id: "task-1".into(),
                },
                state,
                stage,
                text: "approve?".into(),
            }];
            let counts = state == S::Open && stage == G::Person;
            assert_eq!(needs_you(&input), u32::from(counts), "{state:?} {stage:?}");
            let expected = if counts {
                RowState::NeedsYou
            } else {
                RowState::Working
            };
            assert_eq!(super::state(&input), expected, "{state:?} {stage:?}");
        }
    }
}

#[test]
fn a_resumed_conversation_stays_one_child() {
    // One conversation resumed twice: three records, one child ever.
    let mut input = session_shaped(ChildActivity::Ended);
    input.children = vec![
        child("task-1", ChildActivity::Ended),
        child("task-2", ChildActivity::Ended),
        child("task-3", working()),
    ];
    input.children_ever = 1;
    let row = row(&input, CLOCK);
    assert_eq!(row.shape, Shape::Session);
    assert_eq!(
        (row.state, row.sentence.as_str()),
        (RowState::Working, "Working")
    );
    input.children_ever = 2;
    assert_eq!(shape(&input), Shape::Mission);
}

#[test]
fn ending_shows_as_working() {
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
    // A Decision waiting on the person still comes first.
    let mut input = kept(vec![child("a", working())]);
    input.status = Lifecycle::Ending;
    input.decisions.push(mission_record("stop now?"));
    assert_eq!(super::state(&input), RowState::NeedsYou);
    assert_eq!(Lifecycle::from(MissionStatus::Paused), Lifecycle::Paused);
    assert_eq!(Lifecycle::from(MissionStatus::Active), Lifecycle::Active);
    assert_eq!(Lifecycle::from(MissionStatus::Ended), Lifecycle::Ended);
}

#[test]
fn a_start_waiting_for_a_slot_is_queued() {
    let cases = [
        (0, false, None, None),
        (1, false, None, Some("Queued for a free slot")),
        (1, false, Some(4), Some("Queued for a free slot (limit 4)")),
        (0, true, Some(4), Some("Queued for a free slot (limit 4)")),
        (2, true, Some(8), Some("3 queued for a free slot (limit 8)")),
    ];
    for (starts_waiting, pending_dispatch, max_parallel, expected) in cases {
        let mut input = kept(vec![child("r", ChildActivity::Ready)]);
        input.starts_waiting = starts_waiting;
        input.max_parallel = max_parallel;
        if pending_dispatch {
            input.children.push(ChildInput {
                queued: true,
                ..child("q", working())
            });
        }
        let row = row(&input, CLOCK);
        match expected {
            Some(sentence) => {
                assert_eq!(
                    (row.state, row.sentence.as_str()),
                    (RowState::Queued, sentence)
                );
            }
            None => assert_eq!(row.state, RowState::Ready),
        }
    }
}

// ---------------------------------------------------------------------------
// The wire
// ---------------------------------------------------------------------------

#[test]
fn row_serialises_with_snake_case_words() {
    let mut input = kept(vec![child("task-1", paused(PauseKind::Question))]);
    input.decisions.push(mission_record("publish 1.8.1?"));
    let row = row(&input, CLOCK);
    let json = serde_json::to_value(&row).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "shape": "mission",
            "state": "needs_you",
            "sentence": "Needs you: publish 1.8.1?",
            "needs_you": 1,
            "title": "Billing",
            "name": "billing",
        })
    );
    let back: MissionRow = serde_json::from_value(json).unwrap();
    assert_eq!(back, row);
    let session = super::row(&session_shaped(working()), CLOCK);
    let json = serde_json::to_value(&session).unwrap();
    assert!(json.get("name").is_none());
}

#[test]
fn input_reads_values_this_build_does_not_know() {
    let input: MissionRowInput = serde_json::from_value(serde_json::json!({
        "status": "active",
        "kept": false,
        "title": "t",
        "children_ever": 1,
        "children": [
            {"session": "a", "activity": "drifting"},
            {"session": "b", "activity": "paused", "kind": "sleeping"},
            {"session": "c", "activity": "working", "phase": "dreaming"},
            {"session": "d", "activity": "ready", "queued": true},
        ],
        "decisions": [{"subject": {"kind": "session", "id": "a"}, "state": "open", "stage": "person", "text": "x"}],
        "next_due": {"at_secs": 5},
    }))
    .unwrap();
    assert_eq!(input.children[0].activity, ChildActivity::Unknown);
    assert_eq!(input.children[1].activity, paused(PauseKind::Other));
    assert_eq!(
        input.children[2].activity,
        ChildActivity::Working {
            phase: Some(Phase::Other)
        }
    );
    assert!(input.children[3].queued);
    assert_eq!(input.pause_reason, PauseReason::Person);
    let round: MissionRowInput =
        serde_json::from_str(&serde_json::to_string(&input).unwrap()).unwrap();
    assert_eq!(round, input);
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
        "\\PC{0,100}",
        ".{0,40}",
        Just("é".repeat(300)),
    ]
}

fn any_child() -> impl Strategy<Value = ChildInput> {
    ("[a-c]", any_activity(), any::<bool>()).prop_map(|(session, activity, queued)| ChildInput {
        session,
        activity,
        queued,
    })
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
        child_missions in 0u32..2,
        children in prop::collection::vec(any_child(), 0..5),
        deciding in any::<bool>(),
        decisions in prop::collection::vec(any_record(), 0..4),
        starts_waiting in prop_oneof![Just(0u32), Just(u32::MAX), 0u32..3],
        next_due in prop::option::of((any_time(), prop::option::of(any_time()))),
        last_work_secs in prop::option::of(any_time()),
        max_parallel in prop::option::of(any::<u32>()),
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
        prop_assert!(!first.sentence.chars().any(char::is_control));
        prop_assert_eq!(row(&input.clone(), clock), first.clone());
        prop_assert_eq!(first.state, state(&input));
        prop_assert_eq!(first.needs_you, needs_you(&input));
        if first.shape == Shape::Session {
            prop_assert!(first.name.is_none());
        }
        prop_assert!(first.shape == Shape::Mission || !matches!(first.state, RowState::Waiting | RowState::Idle));
    }

    #[test]
    fn a_needs_you_record_never_lowers_the_state(
        input in any_input(),
        record in any_record(),
    ) {
        let before = state(&input);
        let mut more = input.clone();
        more.decisions.push(record);
        prop_assert!(state(&more) >= before);
        prop_assert!(needs_you(&more) >= needs_you(&input));
        if needs_you(&more) > 0 {
            prop_assert_eq!(state(&more), RowState::NeedsYou);
        }
    }
}
