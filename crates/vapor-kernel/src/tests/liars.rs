// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Scenarios for the rules the simulation turns off as named liars: each write that
//! raises a revision a step reads, the commit's entry count, the lost hand-over's
//! clock, the restart window's edge, the end waiting for child entries, a move into
//! a live name of a lower generation, and a session's report settling its start; and
//! for the behaviour the simulation found: the end closing an exited child's waiting
//! entries, and an outcome question opened after the end. Each returns an error when
//! the behaviour it names is missing.

use serde_json::json;

use super::fixes::{bring_up, exit_failed, live, restartable, run_at};
use super::scenarios::{act, end_by_person, launch, planned_starts, prompt_to, unknown};
use super::{
    AT, Check, NOW, NoScript, Script, decision, ensure, last_key, mid, name, rule, run,
    start_intent, world, writing,
};
use crate::decisions::{DecisionState, Stage};
use crate::effects::{EffectState, Intent, Reason, Restart, Settle};
use crate::ids::{ChildRef, MissionId};
use crate::mailbox::{Arrival, ChildChange, EntryState, Occurrence};
use crate::step::{Committed, Prepared, RecordOnly, StepInput, commit, prepare};
use crate::tables::{ChildStatus, Status, Tables};
use crate::txs::{self, MoveRefused, Reconciled, Report};
use crate::{Config, Now};

type Scenario = fn(&Config) -> Check;

macro_rules! scenarios {
    ($($name:ident),* $(,)?) => {
        pub(crate) const ALL: &[(&str, Scenario)] = &[$((stringify!($name), $name as Scenario)),*];
        mod named {
            $(
                #[test]
                fn $name() {
                    super::$name(&crate::Config::default()).unwrap();
                }
            )*
        }
    };
}

scenarios!(
    a_move_makes_its_source_stale,
    a_move_makes_its_target_stale,
    the_executors_record_makes_a_step_stale,
    the_executors_start_makes_a_step_stale,
    a_result_makes_a_step_stale,
    a_timer_makes_a_step_stale,
    an_answer_makes_a_step_stale,
    a_fold_into_the_entry_makes_its_step_stale,
    the_end_waits_for_child_entries,
    the_restart_window_holds_exactly_three_and_closes_at_its_edge,
    the_lost_handover_counts_awake_time_from_when_it_was_set,
    a_move_refuses_a_live_name_of_a_lower_generation,
    the_end_closes_an_exited_childs_waiting_entries,
    an_ephemeral_end_waits_for_child_entries,
    the_sessions_report_is_its_starts_result,
    an_outcome_question_after_the_end_offers_no_retry,
);

/// A message step that changes no child row (it starts a new child, `other`), so
/// only the revision and the entry can tell that the mission moved on.
fn prepare_message(t: &mut Tables, m: &MissionId, config: &Config) -> Result<Prepared, String> {
    t.accept(
        super::arrival(
            m,
            Occurrence::Message {
                firing: format!("rev{}", t.next_seq),
            },
        ),
        config,
    );
    let script = Script(|i: &StepInput| {
        if i.entry.kind == "message" {
            vec![rule(start_intent(
                "other",
                writing("o"),
                Restart::Temporary,
            ))]
        } else {
            Vec::new()
        }
    });
    let p = prepare(t, m, &script, NOW, config).ok_or("nothing to prepare")?;
    ensure(p.input().entry.kind == "message", "the message is stepped")?;
    Ok(p)
}

fn goes_stale(t: &mut Tables, p: Prepared, config: &Config, what: &str) -> Check {
    ensure(
        commit(t, p, &mut RecordOnly, NOW, config) == Committed::Stale,
        what,
    )
}

fn a_move_makes_its_source_stale(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    let p = prepare_message(&mut t, &a, config)?;
    txs::move_child(&mut t, &s, &a, &b, NOW, config).map_err(|e| format!("{e:?}"))?;
    goes_stale(&mut t, p, config, "a step of the mission a child left")
}

fn a_move_makes_its_target_stale(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    let p = prepare_message(&mut t, &b, config)?;
    txs::move_child(&mut t, &s, &a, &b, NOW, config).map_err(|e| format!("{e:?}"))?;
    goes_stale(&mut t, p, config, "a step of the mission a child joined")
}

fn the_executors_record_makes_a_step_stale(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(start_intent("fix", writing("w1"), Restart::Temporary))],
        config,
    );
    let key = last_key(&t, &m);
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    let p = prepare_message(&mut t, &m, config)?;
    txs::dispatched(
        &mut t,
        &m,
        key,
        &ChildRef::minted_session(&m, key),
        1,
        config,
    );
    goes_stale(
        &mut t,
        p,
        config,
        "a step prepared before the session record",
    )
}

fn the_executors_start_makes_a_step_stale(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(start_intent("fix", writing("w1"), Restart::Temporary))],
        config,
    );
    let key = last_key(&t, &m);
    let p = prepare_message(&mut t, &m, config)?;
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    goes_stale(
        &mut t,
        p,
        config,
        "a step prepared before an effect started",
    )
}

fn a_result_makes_a_step_stale(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    act(&mut t, &m, vec![rule(prompt_to(&s, "one"))], config);
    let key = last_key(&t, &m);
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    let p = prepare_message(&mut t, &m, config)?;
    txs::settle(&mut t, &m, key, Settle::Ok(json!({})), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    goes_stale(&mut t, p, config, "a step prepared before a result")
}

fn a_timer_makes_a_step_stale(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(Intent::TimerSet {
            key: "tick".to_owned(),
            due: AT,
        })],
        config,
    );
    let p = prepare_message(&mut t, &m, config)?;
    txs::fire_timers(&mut t, NOW, config);
    goes_stale(&mut t, p, config, "a step prepared before a timer fired")
}

fn an_answer_makes_a_step_stale(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    run(&mut t, &m, &NoScript, config);
    let id = decision(&t, &key.address(&m));
    let p = prepare_message(&mut t, &m, config)?;
    txs::answer_as_person(&mut t, &id, "it_happened", NOW, config).map_err(|e| format!("{e:?}"))?;
    goes_stale(&mut t, p, config, "a step prepared before an answer")
}

fn a_fold_into_the_entry_makes_its_step_stale(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let update = |seq: u64| Arrival {
        coalesce_state: true,
        body: json!({ "seq": seq }),
        ..super::arrival(
            &m,
            Occurrence::Log {
                seq,
                kind: "session.updated".to_owned(),
            },
        )
    };
    t.accept(update(1), config);
    let p = prepare(&t, &m, &NoScript, NOW, config).ok_or("nothing to prepare")?;
    t.accept(update(2), config);
    goes_stale(&mut t, p, config, "a step whose entry took a fold")
}

/// A mission that is ending ends only when no entry about its children waits.
fn the_end_waits_for_child_entries(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    end_by_person(&mut t, &m, config);
    let generation = t
        .children
        .get(&(m.clone(), name("fix")))
        .map(|r| r.generation)
        .ok_or("no child")?;
    let child = |change| Arrival {
        body: json!({ "reason": "stopped" }),
        ..super::arrival(
            &m,
            Occurrence::Child {
                name: name("fix"),
                change,
            },
        )
    };
    t.accept(child(ChildChange::Exited { generation }), config);
    t.accept(
        child(ChildChange::Paused {
            log_seq: 77,
            generation,
        }),
        config,
    );
    super::step(&mut t, &m, &NoScript, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ending),
        "a child entry still waits, so the mission has not ended",
    )?;
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "it ends once the entry is consumed",
    )?;
    ensure(
        !t.mailbox.values().any(|e| {
            e.mission == m
                && matches!(e.occurrence, Occurrence::Child { .. })
                && e.state == EntryState::Dropped
        }),
        "no child entry was dropped by the end",
    )
}

/// Three restarts in the window; a fourth failure inside it is not restarted, and one
/// exactly at the window's edge in awake time is.
fn the_restart_window_holds_exactly_three_and_closes_at_its_edge(config: &Config) -> Check {
    let m = mid(1);
    let fail_at = |t: &mut Tables, secs: u64| -> Result<usize, String> {
        bring_up(t, &m, config)?;
        exit_failed(
            t,
            &m,
            "fix",
            Now {
                awake: AT + secs,
                calendar: AT,
            },
            config,
        );
        Ok(planned_starts(t, &m))
    };
    for (edge, restarted) in [(3_599, 0), (3_600, 1)] {
        let mut t = world(true, config);
        act(&mut t, &m, vec![rule(restartable("fix", 3, 3_600))], config);
        for secs in 0..3 {
            ensure(fail_at(&mut t, secs)? == 1, "each of three restarts")?;
        }
        ensure(
            fail_at(&mut t, edge)? == restarted,
            &format!("a failure {edge} awake seconds after the window opened"),
        )?;
    }
    Ok(())
}

/// The lost child's hand-over runs on awake time counted from the awake reading
/// when it was set, whatever the calendar read then.
fn the_lost_handover_counts_awake_time_from_when_it_was_set(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    launch(&mut t, &m, "fix", writing("w1"), Restart::Transient, config)?;
    // The calendar was set back while the machine ran: it reads behind awake time.
    let set = Now {
        awake: AT + 5_000,
        calendar: AT,
    };
    txs::reconcile(
        &mut t,
        &m,
        &name("fix"),
        Reconciled::Lost { gone: false },
        set,
        config,
    );
    run_at(&mut t, &m, set, config);
    ensure(
        t.children.get(&(m.clone(), name("fix"))).map(|r| r.status) == Some(ChildStatus::Lost),
        "lost, not exited",
    )?;
    let later = Now {
        awake: set.awake + 60,
        calendar: set.calendar + 60,
    };
    txs::fire_timers(&mut t, later, config);
    run_at(&mut t, &m, later, config);
    ensure(
        live(&t, &m, "fix"),
        "60 awake seconds after the timer was set, it is not handed over",
    )
}

/// A move never replaces a live child of the target, even one whose generation is
/// below the moving child's (the generation floor alone does not catch it).
fn a_move_refuses_a_live_name_of_a_lower_generation(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    act(&mut t, &a, vec![rule(restartable("fix", 3, 3_600))], config);
    bring_up(&mut t, &a, config)?;
    exit_failed(&mut t, &a, "fix", NOW, config);
    let s = bring_up(&mut t, &a, config)?;
    launch(&mut t, &b, "fix", writing("w2"), Restart::Temporary, config)?;
    let generation = |m: &MissionId| {
        t.children
            .get(&(m.clone(), name("fix")))
            .map(|r| r.generation)
    };
    ensure(
        generation(&a) == Some(2) && generation(&b) == Some(1),
        "the moving child is a generation ahead of the target's",
    )?;
    ensure(
        txs::move_child(&mut t, &s, &a, &b, NOW, config) == Err(MoveRefused::NameTaken),
        "the target's live child of a lower generation is not replaced",
    )
}

fn child_entry(m: &MissionId, child: &str, change: ChildChange) -> Arrival {
    Arrival {
        body: json!({ "reason": "stopped" }),
        ..super::arrival(
            m,
            Occurrence::Child {
                name: name(child),
                change,
            },
        )
    }
}

fn no_child_entry_dropped(t: &Tables) -> Check {
    ensure(
        !t.mailbox.values().any(|e| {
            matches!(e.occurrence, Occurrence::Child { .. }) && e.state == EntryState::Dropped
        }),
        "no child entry was dropped by the end",
    )
}

/// Found by the kernel simulation: at the hand-over, a child that had exited but
/// still had an entry waiting stayed behind, and the end dropped its entry. The end
/// closes such an entry as done, reason ended, and root (which never steps) is not
/// given it.
fn the_end_closes_an_exited_childs_waiting_entries(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    launch(&mut t, &m, "two", writing("w2"), Restart::Temporary, config)?;
    end_by_person(&mut t, &m, config);
    let generation = |t: &Tables| {
        t.children
            .get(&(m.clone(), name("fix")))
            .map_or(1, |r| r.generation)
    };
    let g = generation(&t);
    t.accept(
        child_entry(&m, "fix", ChildChange::Exited { generation: g }),
        config,
    );
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ending),
        "`two` still runs, so the mission waits",
    )?;
    let due = t
        .timers
        .get(&(m.clone(), crate::step::TIMER_HANDOVER.to_owned()))
        .map_or(0, |t| t.due);
    txs::fire_timers(&mut t, Now::at(due), config);
    t.accept(
        child_entry(
            &m,
            "fix",
            ChildChange::Paused {
                log_seq: 98,
                generation: g,
            },
        ),
        config,
    );
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "ended at the hand-over",
    )?;
    no_child_entry_dropped(&t)?;
    let about_fix = |e: &crate::mailbox::Entry| matches!(&e.occurrence, Occurrence::Child { name: n, .. } if *n == name("fix"));
    ensure(
        t.mailbox.values().any(|e| {
            e.mission == m
                && about_fix(e)
                && e.state == EntryState::Done
                && e.reason.as_deref() == Some("ended")
        }),
        "the exited child's waiting entry is closed as done, reason ended",
    )?;
    ensure(
        !t.mailbox
            .values()
            .any(|e| e.mission.is_root() && about_fix(e)),
        "root is not given the exited child's entry",
    )
}

/// Found by the kernel simulation: an ephemeral mission ended at its last child's
/// exit while an entry about that child still waited, and dropped the entry.
fn an_ephemeral_end_waits_for_child_entries(config: &Config) -> Check {
    let mut t = world(false, config);
    let m = mid(1);
    launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let g = t
        .children
        .get(&(m.clone(), name("fix")))
        .map_or(1, |r| r.generation);
    t.accept(
        child_entry(&m, "fix", ChildChange::Exited { generation: g }),
        config,
    );
    t.accept(
        child_entry(
            &m,
            "fix",
            ChildChange::Paused {
                log_seq: 97,
                generation: g,
            },
        ),
        config,
    );
    super::step(&mut t, &m, &NoScript, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Active),
        "an entry about the child still waits, so the mission has not ended",
    )?;
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "it ends once the entry is consumed",
    )?;
    no_child_entry_dropped(&t)
}

/// A session's own report is its start's result: once the step that consumes the
/// report commits, the start is no longer in flight, whatever the executor has
/// written so far, and the executor's later answer finds the result written.
fn the_sessions_report_is_its_starts_result(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(start_intent("fix", writing("w1"), Restart::Transient))],
        config,
    );
    let key = last_key(&t, &m);
    let s = ChildRef::minted_session(&m, key);
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::dispatched(&mut t, &m, key, &s, 1, config);
    txs::report(&mut t, &s, 1, Report::Started, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::route(&mut t, config);
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.effects.get(&(m.clone(), key)).map(|fx| fx.state) == Some(EffectState::Ok),
        "the step that consumed the session's report wrote its start ok",
    )?;
    ensure(
        txs::settle(&mut t, &m, key, Settle::Ok(json!({})), NOW, config).is_err(),
        "the executor's later answer finds the result written",
    )
}

/// An outcome question opened after its mission ended is the person's and a record
/// only: nothing can start again for an ended mission, so it offers no retry.
fn an_outcome_question_after_the_end_offers_no_retry(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    act(&mut t, &m, vec![rule(prompt_to(&s, "go on"))], config);
    let key = last_key(&t, &m);
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    end_by_person(&mut t, &m, config);
    let due = t
        .timers
        .get(&(m.clone(), crate::step::TIMER_HANDOVER.to_owned()))
        .map_or(0, |t| t.due);
    txs::fire_timers(&mut t, Now::at(due), config);
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "the mission ended",
    )?;
    txs::settle(
        &mut t,
        &m,
        key,
        Settle::Unknown(Reason::Unclear),
        NOW,
        config,
    )
    .map_err(|e| format!("{e:?}"))?;
    let d = t
        .decisions
        .get(&decision(&t, &key.address(&m)))
        .cloned()
        .ok_or("no outcome question")?;
    ensure(
        d.state == DecisionState::Open && d.stage == Stage::Person,
        "the question is open, with the person",
    )?;
    ensure(
        !d.choices.iter().any(|c| c.id == "retry"),
        "it offers no retry",
    )
}
