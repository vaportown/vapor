// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Scenarios for the commit's condition, names and generations, child ids, the
//! issuer, stages, the two clocks, Decision identity, grants, moves, and the end.
//! Each returns an error when the behaviour it names is missing.

use serde_json::json;

use super::scenarios::{
    act, end_by_person, fire_handover, launch, planned_starts, prompt_to, unknown,
};
use super::{
    AT, Check, NOW, NoScript, Script, Staged, decision, ensure, last_key, mid, name, rule, run,
    start_intent, world, writing,
};
use crate::decisions::{Ask, Asker, Decision, DecisionKind, DecisionState, Stage};
use crate::effects::{ChildSpec, EffectState, Intent, Origin, Outcome, Reason, Restart, Settle};
use crate::grants::{Grant, GrantSet, MAX_GRANTS, MAX_NESTING, Pattern};
use crate::ids::{ChildName, ChildRef, MissionId, OnceKey};
use crate::mailbox::{Arrival, ChildChange, EntryState, Issuer, Occurrence};
use crate::step::{
    Committed, Handler, RecordOnly, Request, StepInput, TIMER_LOST, commit, prepare,
};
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
    a_commit_against_a_moved_mission_writes_nothing,
    missions_not_kept_never_restart_children,
    a_start_under_a_live_name_is_refused,
    a_reused_name_continues_its_generation,
    a_start_in_flight_at_the_handover_leaves_no_orphan,
    a_handler_never_answers_for_the_person,
    a_command_carries_its_issuers_authority,
    a_stage_that_does_not_answer_passes_at_once,
    a_refused_stage_passes_at_once,
    pausing_passes_held_decisions_to_the_person,
    ending_fails_planned_starts,
    a_lost_child_goes_to_root_after_awake_time,
    restart_windows_close_on_awake_time,
    decision_deadlines_run_on_calendar_time,
    decisions_follow_a_moved_session,
    grants_compare_every_field,
    grant_sets_and_nesting_are_bounded,
    a_move_names_its_parent_and_a_live_target,
    a_move_refuses_a_taken_name,
    a_first_start_that_fails_ends_the_ephemeral_mission,
    the_handover_moves_waiting_child_entries,
    a_start_while_ending_is_refused_at_each_layer,
    start_rechecks_unknown_and_once,
    mission_start_stays_within_the_parent,
    a_written_result_is_never_rewritten,
    observing_an_unknown_withdraws_its_decision,
    the_deadline_takes_only_a_safe_choice,
);

fn at(secs: u64) -> Now {
    Now::at(AT + secs)
}

/// One step of `m` at `now`, prepared again while the commit finds it stale.
fn step_at(t: &mut Tables, m: &MissionId, now: Now, config: &Config) -> bool {
    for _ in 0..4 {
        let Some(p) = prepare(t, m, &NoScript, now, config) else {
            return false;
        };
        if commit(t, p, &mut RecordOnly, now, config) != Committed::Stale {
            return true;
        }
    }
    true
}

fn run_at(t: &mut Tables, m: &MissionId, now: Now, config: &Config) {
    for _ in 0..64 {
        txs::route(t, config);
        if !step_at(t, m, now, config) {
            return;
        }
    }
}

fn exit_failed(t: &mut Tables, m: &MissionId, child: &str, now: Now, config: &Config) {
    let generation = t
        .children
        .get(&(m.clone(), name(child)))
        .map_or(1, |r| r.generation);
    t.accept(
        Arrival {
            body: json!({ "reason": "failed" }),
            ..super::arrival(
                m,
                Occurrence::Child {
                    name: name(child),
                    change: ChildChange::Exited { generation },
                },
            )
        },
        config,
    );
    run_at(t, m, now, config);
}

fn restartable(child: &str, max: u32, window: u64) -> Intent {
    Intent::SessionStart {
        child: ChildSpec {
            max_restarts: max,
            window_secs: window,
            ..ChildSpec::new(name(child), Restart::Transient)
        },
        prompt: writing("w1"),
        continues: None,
        generation: 1,
    }
}

/// Starts the latest planned start of `m` and reports it running.
fn bring_up(t: &mut Tables, m: &MissionId, config: &Config) -> Result<ChildRef, String> {
    let key = last_key(t, m);

    txs::start(t, m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::settle(t, m, key, Settle::Ok(json!({})), NOW, config).map_err(|e| format!("{e:?}"))?;
    let row = t
        .children
        .values()
        .find(|r| r.start_fx == Some(key))
        .cloned()
        .ok_or("no row for the start")?;
    txs::report(t, &row.child, row.generation, Report::Started, NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    txs::route(t, config);
    run(t, m, &NoScript, config);
    Ok(row.child)
}

fn live(t: &Tables, m: &MissionId, child: &str) -> bool {
    t.children
        .get(&(m.clone(), name(child)))
        .is_some_and(|r| r.status.live())
}

// The step that restarts a failed child is prepared, the child moves to another
// mission, and only then does the step commit: it must not write the child back.
fn a_commit_against_a_moved_mission_writes_nothing(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    act(&mut t, &a, vec![rule(restartable("fix", 3, 3_600))], config);
    let s = bring_up(&mut t, &a, config)?;
    let generation = t
        .children
        .get(&(a.clone(), name("fix")))
        .map_or(1, |r| r.generation);
    t.accept(
        Arrival {
            body: json!({ "reason": "failed" }),
            ..super::arrival(
                &a,
                Occurrence::Child {
                    name: name("fix"),
                    change: ChildChange::Exited { generation },
                },
            )
        },
        config,
    );
    let prepared = prepare(&t, &a, &NoScript, NOW, config).ok_or("nothing to step")?;
    txs::move_child(&mut t, &s, &a, &b, NOW, config).map_err(|e| format!("{e:?}"))?;
    let out = commit(&mut t, prepared, &mut RecordOnly, NOW, config);
    ensure(
        out == Committed::Stale,
        "the commit finds the mission moved on",
    )?;
    run(&mut t, &a, &NoScript, config);
    ensure(!live(&t, &a, "fix"), "the moved child is not written back")?;
    ensure(
        planned_starts(&t, &a) == 0,
        "no restart of a child it no longer has",
    )?;
    ensure(live(&t, &b, "fix"), "the child is the new parent's")
}

fn missions_not_kept_never_restart_children(config: &Config) -> Check {
    let mut t = world(false, config);
    let m = mid(1);
    act(&mut t, &m, vec![rule(restartable("fix", 3, 3_600))], config);
    bring_up(&mut t, &m, config)?;
    exit_failed(&mut t, &m, "fix", NOW, config);
    ensure(
        planned_starts(&t, &m) == 0,
        "no restart in a mission that is not kept",
    )?;
    ensure(
        t.missions.get(&m).map(|r| (r.status, r.outcome))
            == Some((Status::Ended, Some(Outcome::Failed))),
        "it ends with its last child",
    )
}

fn a_start_under_a_live_name_is_refused(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    act(
        &mut t,
        &m,
        vec![
            rule(start_intent("fix", writing("w2"), Restart::Temporary)),
            rule(Intent::MissionStart {
                name: name("fix"),
                grants: GrantSet::default(),
                kept: true,
            }),
        ],
        config,
    );
    let refused = t
        .effects
        .values()
        .filter(|r| r.state == EffectState::Failed && r.reason == Some(Reason::NameTaken))
        .count();
    ensure(refused == 2, "both starts under the live name are refused")?;
    ensure(
        t.children
            .get(&(m.clone(), name("fix")))
            .map(|r| r.child.clone())
            == Some(s),
        "the live row is not replaced",
    )
}

fn a_reused_name_continues_its_generation(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    let first = t
        .children
        .get(&(a.clone(), name("fix")))
        .map_or(0, |r| r.generation);
    txs::move_child(&mut t, &s, &a, &b, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::route(&mut t, config);
    run(&mut t, &a, &NoScript, config);
    act(
        &mut t,
        &a,
        vec![rule(start_intent("fix", writing("w2"), Restart::Temporary))],
        config,
    );
    let second = t
        .children
        .get(&(a.clone(), name("fix")))
        .map_or(0, |r| r.generation);
    ensure(second > first, "the reused name continues its generation")?;
    bring_up(&mut t, &a, config)?;
    ensure(
        t.children.get(&(a.clone(), name("fix"))).map(|r| r.status) == Some(ChildStatus::Running),
        "the new child's started entry is not dropped as a repeat",
    )?;
    // The moved child cannot come back under the name now that it is taken past it.
    let back = txs::move_child(&mut t, &s, &b, &a, NOW, config);
    ensure(
        back == Err(MoveRefused::NameTaken),
        "a move back is refused",
    )
}

fn a_start_in_flight_at_the_handover_leaves_no_orphan(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(start_intent("fix", writing("w1"), Restart::Temporary))],
        config,
    );
    let key = last_key(&t, &m);
    let minted = ChildRef::minted_session(&m, key);
    ensure(
        t.children
            .get(&(m.clone(), name("fix")))
            .map(|r| r.child.clone())
            == Some(minted.clone()),
        "the row has its child id from the plan",
    )?;
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    end_by_person(&mut t, &m, config);
    let stop_held = t.effects.values().any(|r| {
        r.mission == m
            && matches!(&r.intent, Intent::SessionStop { session, .. } if *session == minted)
    });
    ensure(stop_held, "the end stops the starting child by its id")?;
    fire_handover(&mut t, &m, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "ended at the hand-over",
    )?;
    // The executor writes the record after the hand-over.
    txs::dispatched(&mut t, &m, key, &minted, 1, config);
    let handed = t
        .parent_of(&minted)
        .cloned()
        .ok_or("the child has no parent")?;
    ensure(handed.mission.is_root(), "the child is root's")?;
    ensure(
        handed.name.as_str() == format!("{m}/fix"),
        "a handed name carries its mission",
    )?;
    ensure(
        t.stay_at(&minted, u64::MAX)
            .is_some_and(|s| s.mission.is_root()),
        "its events go to root",
    )
}

/// A non-repeat-safe start whose outcome is unknown: its Decision has person-only
/// choices.
fn unknown_start(
    t: &mut Tables,
    m: &MissionId,
    config: &Config,
) -> Result<crate::ids::DecisionId, String> {
    let key = unknown(
        t,
        m,
        start_intent("fix", writing("w1"), Restart::Temporary),
        config,
    )?;
    run(t, m, &NoScript, config);
    Ok(decision(t, &key.address(m)))
}

fn a_handler_never_answers_for_the_person(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let id = unknown_start(&mut t, &m, config)?;
    for handler in [
        Handler::Rule("r".to_owned()),
        Handler::Program,
        Handler::Manager,
    ] {
        let id = id.clone();
        let script = Staged(move |input: &StepInput| {
            if input.entry.kind == "message" {
                vec![(
                    handler.clone(),
                    Request::new(Intent::DecisionAnswer {
                        decision: id.clone(),
                        choice: "it_did_not".to_owned(),
                    }),
                )]
            } else {
                Vec::new()
            }
        });
        t.accept(
            super::arrival(
                &m,
                Occurrence::Message {
                    firing: format!("x{}", t.next_seq),
                },
            ),
            config,
        );
        run(&mut t, &m, &script, config);
    }
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Open),
        "no handler answers a person-only choice",
    )
}

fn command(t: &mut Tables, m: &MissionId, issuer: Issuer, intent: &Intent, config: &Config) {
    let request = format!("cmd{}", t.next_seq);
    t.accept(
        Arrival {
            issuer,
            body: json!({ "intent": intent }),
            ..super::arrival(m, Occurrence::Command { request })
        },
        config,
    );
    run(t, m, &NoScript, config);
}

fn a_command_carries_its_issuers_authority(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let id = unknown_start(&mut t, &m, config)?;
    let answer = Intent::DecisionAnswer {
        decision: id.clone(),
        choice: "it_did_not".to_owned(),
    };
    let other = crate::mailbox::Admission::for_admitting_code();
    for issuer in [
        Issuer::kernel(),
        other.session(super::session("other")),
        other.root_rule("rule/x"),
    ] {
        command(&mut t, &m, issuer, &answer, config);
    }
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Open),
        "a command not from the person does not answer for the person",
    )?;
    // Content cannot claim the person: the body's issuer field is ignored.
    t.accept(
        Arrival {
            body: json!({ "intent": answer, "issuer": "person" }),
            ..super::arrival(
                &m,
                Occurrence::Command {
                    request: "forged".to_owned(),
                },
            )
        },
        config,
    );
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Open),
        "a body cannot name its issuer",
    )?;
    command(&mut t, &m, other.person(), &answer, config);
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Answered),
        "the person's command answers at the person stage",
    )
}

fn a_stage_that_does_not_answer_passes_at_once(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let id = decision(&t, &key.address(&m));
    ensure(
        t.decisions.get(&id).map(|d| d.stage) == Some(Stage::Rules),
        "asked of the mission's rules first",
    )?;
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.decisions.get(&id).map(|d| d.stage) == Some(Stage::Person),
        "no stage answered, so it is the person's at once",
    )?;
    txs::answer_as_person(&mut t, &id, "it_happened", NOW, config)
        .map_err(|e| format!("the person is locked out: {e:?}"))
}

fn a_refused_stage_passes_at_once(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let id = decision(&t, &key.address(&m));
    if let Some(r) = t.missions.get_mut(&m) {
        r.held = GrantSet(vec![Grant::families("plain", &["session.*"])]);
    }
    let r = txs::answer_at(&mut t, &id, Stage::Rules, "it_happened", NOW, config);
    ensure(r.is_err(), "no decide grant, no answer")?;
    ensure(
        t.decisions.get(&id).map(|d| d.stage) != Some(Stage::Rules),
        "the refusal passes the Decision on",
    )
}

fn pausing_passes_held_decisions_to_the_person(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let id = decision(&t, &key.address(&m));
    t.accept(
        Arrival {
            issuer: Issuer::person(),
            ..super::arrival(
                &m,
                Occurrence::Control {
                    request: "pause".to_owned(),
                    command: crate::mailbox::Control::Paused,
                },
            )
        },
        config,
    );
    super::step(&mut t, &m, &NoScript, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Paused),
        "paused",
    )?;
    txs::answer_as_person(&mut t, &id, "it_happened", NOW, config)
        .map_err(|e| format!("a paused mission holds the Decision: {e:?}"))
}

fn ending_fails_planned_starts(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(start_intent("fix", writing("w1"), Restart::Temporary))],
        config,
    );
    let key = last_key(&t, &m);
    end_by_person(&mut t, &m, config);
    ensure(
        t.effects
            .get(&(m.clone(), key))
            .map(|r| (r.state, r.reason.clone()))
            == Some((EffectState::Failed, Some(Reason::Ending))),
        "the planned start fails with the end",
    )?;
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "nothing live is left, so it ends",
    )
}

fn a_lost_child_goes_to_root_after_awake_time(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Transient, config)?;
    txs::reconcile(
        &mut t,
        &m,
        &name("fix"),
        Reconciled::Lost { gone: false },
        NOW,
        config,
    );
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.children.get(&(m.clone(), name("fix"))).map(|r| r.status) == Some(ChildStatus::Lost),
        "lost, not exited",
    )?;
    ensure(
        t.timers
            .keys()
            .any(|(mm, k)| mm == &m && k.starts_with(TIMER_LOST)),
        "a hand-over timer is set",
    )?;
    // A day of calendar time with the machine asleep: nothing happens.
    txs::fire_timers(
        &mut t,
        Now {
            awake: AT + 60,
            calendar: AT + 86_400,
        },
        config,
    );
    run(&mut t, &m, &NoScript, config);
    ensure(live(&t, &m, "fix"), "calendar time does not hand it over")?;
    txs::fire_timers(
        &mut t,
        Now {
            awake: AT + 120,
            calendar: AT + 86_400,
        },
        config,
    );
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.parent_of(&s).is_some_and(|r| r.mission.is_root()),
        "after 120 awake seconds it is root's",
    )
}

fn restart_windows_close_on_awake_time(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(&mut t, &m, vec![rule(restartable("fix", 1, 3_600))], config);
    bring_up(&mut t, &m, config)?;
    exit_failed(&mut t, &m, "fix", NOW, config);
    ensure(
        planned_starts(&t, &m) == 1,
        "the first restart opens the window",
    )?;
    bring_up(&mut t, &m, config)?;
    exit_failed(&mut t, &m, "fix", at(10), config);
    ensure(planned_starts(&t, &m) == 0, "the window's limit holds")?;
    // A second child, failing after its window passed, restarts again.
    act(&mut t, &m, vec![rule(restartable("two", 1, 3_600))], config);
    bring_up(&mut t, &m, config)?;
    exit_failed(&mut t, &m, "two", NOW, config);
    bring_up(&mut t, &m, config)?;
    exit_failed(
        &mut t,
        &m,
        "two",
        Now {
            awake: AT + 3_700,
            calendar: AT,
        },
        config,
    );
    ensure(
        planned_starts(&t, &m) == 1,
        "a closed window restarts the count",
    )
}

fn decision_deadlines_run_on_calendar_time(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let id = decision(&t, &key.address(&m));
    let due = t
        .decisions
        .get(&id)
        .and_then(|d| d.deadline)
        .ok_or("no deadline")?;
    txs::deadlines(
        &mut t,
        Now {
            awake: due + 10,
            calendar: due - 1,
        },
        config,
    );
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Open),
        "awake time does not run a Decision's deadline",
    )?;
    txs::deadlines(
        &mut t,
        Now {
            awake: AT,
            calendar: due,
        },
        config,
    );
    ensure(
        t.decisions.get(&id).map(|d| d.state) != Some(DecisionState::Open),
        "calendar time does",
    )
}

fn decisions_follow_a_moved_session(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    let ask = Ask {
        kind: DecisionKind::Question,
        about: s.to_string(),
        choices: vec![crate::decisions::Choice::new("yes", true, false)],
        stages: vec![Stage::Rules, Stage::Person],
        deadline: None,
        on_deadline: None,
    };
    let held = t
        .missions
        .get(&a)
        .map(|r| r.held.clone())
        .unwrap_or_default();
    let old = Decision::open(
        "ask-1",
        0,
        a.clone(),
        a.clone(),
        Asker::Mission(a.clone()),
        ask,
        &held,
        true,
    );
    let old_id = old.id.clone();
    t.decisions.insert(old_id.clone(), old);
    txs::move_child(&mut t, &s, &a, &b, NOW, config).map_err(|e| format!("{e:?}"))?;
    ensure(
        t.decisions
            .get(&old_id)
            .map(|d| (d.state, d.reason.clone()))
            == Some((DecisionState::Withdrawn, Some("moved".to_owned()))),
        "withdrawn under the old parent",
    )?;
    let new = t.decision_for("ask-1").ok_or("no record")?;
    ensure(
        new.reopen == 1
            && new.concerns == b
            && new.state == DecisionState::Open
            && new.id != old_id,
        "re-opened in the new parent with its own id",
    )?;
    ensure(new.stage == Stage::Rules, "from its first stage")
}

fn grants_compare_every_field(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let mut g = Grant::families("narrow", &["session.*"]);
    g.harness = Some(vec![Pattern::new("claude:home")]);
    g.paths = Some(vec!["/work".to_owned()]);
    g.until = Some(AT + 10);
    if let Some(r) = t.missions.get_mut(&m) {
        r.held = GrantSet(vec![g]);
    }
    let start = |harness: &str, cwd: &str, n: &str| {
        rule(Intent::SessionStart {
            child: ChildSpec {
                harness: Some(harness.to_owned()),
                cwd: Some(cwd.to_owned()),
                ..ChildSpec::new(name(n), Restart::Temporary)
            },
            prompt: writing(n),
            continues: None,
            generation: 1,
        })
    };
    act(
        &mut t,
        &m,
        vec![
            start("codex:work", "/work", "a"),
            start("claude:home", "/elsewhere", "b"),
            start("claude:home", "/work/sub", "c"),
        ],
        config,
    );
    let reasons: Vec<_> = t
        .effects
        .values()
        .filter(|r| r.mission == m)
        .map(|r| r.reason.clone())
        .collect();
    ensure(
        reasons == vec![Some(Reason::Grant), Some(Reason::Grant), None],
        "harness and path are checked",
    )?;
    let mut t2 = t.clone();
    let later = Now::at(AT + 20);
    t2.accept(
        super::arrival(
            &m,
            Occurrence::Message {
                firing: "late".to_owned(),
            },
        ),
        config,
    );
    let script = Script(|i: &StepInput| {
        if i.entry.kind == "message" {
            vec![rule(start_intent("d", writing("d"), Restart::Temporary))]
        } else {
            Vec::new()
        }
    });
    let p = prepare(&t2, &m, &script, later, config).ok_or("nothing to step")?;
    commit(&mut t2, p, &mut RecordOnly, later, config);
    ensure(
        t2.effects
            .values()
            .rfind(|r| r.mission == m)
            .and_then(|r| r.reason.clone())
            == Some(Reason::Grant),
        "an expired grant permits nothing",
    )
}

fn grant_sets_and_nesting_are_bounded(config: &Config) -> Check {
    let mut t = world(true, config);
    let many = GrantSet(
        (0..=MAX_GRANTS)
            .map(|i| Grant::families(&format!("g{i}"), &[&format!("family{i}.*")]))
            .collect(),
    );
    ensure(
        t.create_mission(mid(30), MissionId::root(), true, many, AT, config)
            .is_none(),
        "more than the bound of grants is refused",
    )?;
    let dup = GrantSet(vec![
        Grant::families("wide", &["session.*"]),
        Grant::families("narrow", &["session.*"]),
    ]);
    ensure(
        dup.meet(&dup).0.len() == 1,
        "the meet drops a grant contained in another",
    )?;
    let mut parent = MissionId::root();
    for depth in 1..=MAX_NESTING + 1 {
        let id = mid(40 + u32::try_from(depth).unwrap_or(0));
        let made = t
            .create_mission(
                id.clone(),
                parent.clone(),
                true,
                super::mission_grants(),
                AT,
                config,
            )
            .is_some();
        ensure(
            made == (depth <= MAX_NESTING),
            "nesting is bounded below root",
        )?;
        parent = id;
    }
    Ok(())
}

fn a_move_names_its_parent_and_a_live_target(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    ensure(
        txs::move_child(&mut t, &s, &b, &a, NOW, config) == Err(MoveRefused::Moved),
        "a move from the wrong parent is refused",
    )?;
    end_by_person(&mut t, &b, config);
    ensure(
        txs::move_child(&mut t, &s, &a, &b, NOW, config) == Err(MoveRefused::Ending),
        "a move into an ended mission is refused",
    )
}

fn a_move_refuses_a_taken_name(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    launch(&mut t, &b, "fix", writing("w2"), Restart::Temporary, config)?;
    ensure(
        txs::move_child(&mut t, &s, &a, &b, NOW, config) == Err(MoveRefused::NameTaken),
        "the target's live name is not replaced",
    )
}

fn a_first_start_that_fails_ends_the_ephemeral_mission(config: &Config) -> Check {
    let mut t = world(false, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(start_intent("fix", writing("w1"), Restart::Temporary))],
        config,
    );
    let key = last_key(&t, &m);
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::settle(
        &mut t,
        &m,
        key,
        Settle::Failed(Reason::Named("no_harness".to_owned())),
        NOW,
        config,
    )
    .map_err(|e| format!("{e:?}"))?;
    run(&mut t, &m, &NoScript, config);
    let r = t.missions.get(&m).ok_or("no mission")?;
    ensure(
        r.status == Status::Ended
            && r.outcome == Some(Outcome::Failed)
            && r.outcome_reason.is_some(),
        "a mission whose only start failed ends failed with the reason",
    )?;
    // A refused first start too.
    let mut t = world(false, config);
    if let Some(r) = t.missions.get_mut(&m) {
        r.held = GrantSet::default();
    }
    act(
        &mut t,
        &m,
        vec![rule(start_intent("fix", writing("w1"), Restart::Temporary))],
        config,
    );
    let r = t.missions.get(&m).ok_or("no mission")?;
    ensure(
        r.status == Status::Ended && r.outcome_reason.as_deref() == Some("grant"),
        "a refused first start ends it with reason grant",
    )
}

fn the_handover_moves_waiting_child_entries(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    end_by_person(&mut t, &m, config);
    let due = t
        .timers
        .get(&(m.clone(), crate::step::TIMER_HANDOVER.to_owned()))
        .map_or(0, |t| t.due);
    txs::fire_timers(&mut t, Now::at(due), config);
    let generation = t
        .children
        .get(&(m.clone(), name("fix")))
        .map_or(1, |r| r.generation);
    t.accept(
        super::arrival(
            &m,
            Occurrence::Child {
                name: name("fix"),
                change: ChildChange::Paused {
                    log_seq: 99,
                    generation,
                },
            },
        ),
        config,
    );
    run(&mut t, &m, &NoScript, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "ended",
    )?;
    ensure(
        t.parent_of(&s).is_some_and(|r| r.mission.is_root()),
        "the child is root's",
    )?;
    ensure(
        t.mailbox.values().any(|e| {
            e.mission.is_root()
                && e.state == EntryState::Pending
                && matches!(e.occurrence, Occurrence::Child { .. })
        }),
        "its waiting entry went with it",
    )
}

fn a_start_while_ending_is_refused_at_each_layer(config: &Config) -> Check {
    // The plan: a handler's start in an ending mission.
    let mut t = world(true, config);
    let m = mid(1);
    launch(&mut t, &m, "fix", writing("w1"), Restart::Transient, config)?;
    end_by_person(&mut t, &m, config);
    t.accept(
        super::arrival(
            &m,
            Occurrence::Message {
                firing: "late".to_owned(),
            },
        ),
        config,
    );
    let script = Script(|i: &StepInput| {
        if i.entry.kind == "message" {
            vec![rule(start_intent("two", writing("w2"), Restart::Temporary))]
        } else {
            Vec::new()
        }
    });
    run(&mut t, &m, &script, config);
    ensure(
        planned_starts(&t, &m) == 0,
        "no start is planned while ending",
    )?;
    // Supervision: a failed child of an ending mission is not restarted.
    exit_failed(&mut t, &m, "fix", NOW, config);
    ensure(
        !t.effects
            .values()
            .any(|r| r.origin == Origin::Kernel && matches!(r.intent, Intent::SessionStart { .. })),
        "no restart is even tried while ending",
    )?;
    // The executor: a planned start whose mission is ending by the time it starts.
    let mut t = world(true, config);
    act(
        &mut t,
        &m,
        vec![rule(start_intent("fix", writing("w1"), Restart::Temporary))],
        config,
    );
    let key = last_key(&t, &m);
    if let Some(r) = t.missions.get_mut(&m) {
        r.status = Status::Ending;
    }
    let r = txs::start(&mut t, &m, key, NOW, config);
    ensure(
        r == Ok(Some(Reason::Ending)),
        "the executor re-checks the status",
    )
}

fn start_rechecks_unknown_and_once(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    act(
        &mut t,
        &m,
        vec![rule(prompt_to(&s, "one")), rule(prompt_to(&s, "two"))],
        config,
    );
    let second = last_key(&t, &m);
    let first = crate::ids::EffectKey {
        index: second.index - 1,
        ..second
    };
    txs::start(&mut t, &m, first, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::settle(
        &mut t,
        &m,
        first,
        Settle::Unknown(Reason::Unclear),
        NOW,
        config,
    )
    .map_err(|e| format!("{e:?}"))?;
    ensure(
        txs::start(&mut t, &m, second, NOW, config) == Ok(Some(Reason::UnknownPending)),
        "an unknown found at start refuses the second",
    )?;
    let once = OnceKey::parse("greet").map_err(|e| format!("{e:?}"))?;
    let mut t = world(true, config);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    act(
        &mut t,
        &m,
        vec![rule(prompt_to(&s, "hi")).once(once.clone())],
        config,
    );
    let a = last_key(&t, &m);
    act(
        &mut t,
        &m,
        vec![
            rule(Intent::StateSet {
                key: "k".to_owned(),
                value: json!(1),
            }),
            rule(prompt_to(&s, "hi again")).once(once),
        ],
        config,
    );
    let b = last_key(&t, &m);
    txs::start(&mut t, &m, a, NOW, config).map_err(|e| format!("{e:?}"))?;
    ensure(
        txs::start(&mut t, &m, b, NOW, config) == Ok(Some(Reason::Duplicate)),
        "a once key claimed at start refuses the second",
    )
}

fn mission_start_stays_within_the_parent(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(Intent::MissionStart {
            name: name("sub"),
            grants: GrantSet(vec![Grant::families("wide", &["record.*"])]),
            kept: true,
        })],
        config,
    );
    let key = last_key(&t, &m);
    ensure(
        t.effects
            .get(&(m.clone(), key))
            .and_then(|r| r.reason.clone())
            == Some(Reason::Grant),
        "a child mission asking for more than its parent holds is refused",
    )?;
    ensure(!live(&t, &m, "sub"), "no child mission")
}

fn a_written_result_is_never_rewritten(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    act(&mut t, &m, vec![rule(prompt_to(&s, "one"))], config);
    let key = last_key(&t, &m);
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::settle(&mut t, &m, key, Settle::Ok(json!({})), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    let again = txs::settle(
        &mut t,
        &m,
        key,
        Settle::Failed(Reason::Cancelled),
        NOW,
        config,
    );
    ensure(again.is_err(), "a second result is refused")?;
    ensure(
        t.effects.get(&(m.clone(), key)).map(|r| r.state) == Some(EffectState::Ok),
        "the first stays",
    )
}

fn observing_an_unknown_withdraws_its_decision(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let id = decision(&t, &key.address(&m));
    ensure(
        txs::settle(
            &mut t,
            &m,
            key,
            Settle::Failed(Reason::Unclear),
            NOW,
            config,
        )
        .is_err(),
        "failed only after the fence",
    )?;
    txs::settle(&mut t, &m, key, Settle::Ok(json!({})), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Withdrawn),
        "the observation withdraws the Decision",
    )
}

fn the_deadline_takes_only_a_safe_choice(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let mut ask = Ask::supervision(
        format!("{}#child=x", m.address()),
        &[("restart_once", false), ("leave_stopped", true)],
        "leave_stopped",
        AT,
    );
    ask.on_deadline = Some("restart_once".to_owned());
    let due = ask.deadline.unwrap_or(AT);
    let d = Decision::open(
        "late",
        0,
        MissionId::root(),
        m.clone(),
        Asker::Kernel,
        ask,
        &GrantSet::default(),
        false,
    );
    let id = d.id.clone();
    t.decisions.insert(id.clone(), d);
    txs::deadlines(&mut t, Now::at(due), config);
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Expired),
        "an unsafe default is never taken",
    )
}

#[test]
fn handed_names_round_trip_and_encode_in_fragments() {
    let m = mid(1);
    let handed = ChildName::handed(&m, &name("fix"));
    assert_eq!(handed.as_str(), format!("{m}/fix"));
    assert_eq!(
        ChildName::try_from(handed.as_str().to_owned()).ok(),
        Some(handed.clone())
    );
    assert!(!handed.fragment().contains('/'));
    let json = serde_json::to_string(&handed).unwrap();
    assert_eq!(serde_json::from_str::<ChildName>(&json).ok(), Some(handed));
}

#[test]
fn json_objects_serialize_with_sorted_keys() {
    let v: serde_json::Value = serde_json::from_str(r#"{"b":1,"a":2}"#).unwrap();
    assert_eq!(
        v.to_string(),
        r#"{"a":2,"b":1}"#,
        "effect digests rely on sorted keys; a dependency turning on preserve_order breaks them"
    );
}

#[test]
fn a_record_already_another_missions_child_is_not_taken() {
    let config = Config::default();
    let mut t = world(true, &config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(
        &mut t,
        &a,
        "fix",
        writing("w1"),
        Restart::Temporary,
        &config,
    )
    .unwrap();
    act(
        &mut t,
        &b,
        vec![rule(start_intent("fix", writing("w2"), Restart::Temporary))],
        &config,
    );
    let key = last_key(&t, &b);
    txs::start(&mut t, &b, key, NOW, &config).unwrap();
    txs::dispatched(&mut t, &b, key, &s, 0, &config);
    assert!(
        t.parent_of(&s).is_some_and(|r| r.mission == a),
        "one parent"
    );
}

#[test]
fn a_key_already_written_is_never_overwritten() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    t.accept(
        super::arrival(
            &m,
            Occurrence::Message {
                firing: "a".to_owned(),
            },
        ),
        &config,
    );
    let script = Script(|i: &StepInput| {
        if i.entry.kind == "message" {
            vec![rule(start_intent("fix", writing("w"), Restart::Temporary))]
        } else {
            Vec::new()
        }
    });
    let p = prepare(&t, &m, &script, NOW, &config).unwrap();
    let key = p.keys()[0];
    let mut other = t.clone();
    run(&mut other, &m, &NoScript, &config);
    // A different step wrote the same key (as another host under the same claim would).
    if let Some(row) = other.effects.values().next().cloned() {
        t.effects.insert((m.clone(), key), row);
    }
    let before = t.effects.get(&(m.clone(), key)).cloned();
    if before.is_some() {
        assert_eq!(
            commit(&mut t, p, &mut RecordOnly, NOW, &config),
            Committed::Stale
        );
        assert_eq!(t.effects.get(&(m.clone(), key)).cloned(), before);
    }
}

#[test]
fn a_result_and_an_answer_each_become_an_entry() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    let (_, s) = launch(
        &mut t,
        &m,
        "fix",
        writing("w1"),
        Restart::Temporary,
        &config,
    )
    .unwrap();
    act(&mut t, &m, vec![rule(prompt_to(&s, "one"))], &config);
    let key = last_key(&t, &m);
    txs::start(&mut t, &m, key, NOW, &config).unwrap();
    txs::settle(
        &mut t,
        &m,
        key,
        Settle::Failed(Reason::Cancelled),
        NOW,
        &config,
    )
    .unwrap();
    assert!(
        t.mailbox
            .values()
            .any(|e| matches!(e.occurrence, Occurrence::Effect { key: k, .. } if k == key))
    );
    let key = unknown(&mut t, &m, prompt_to(&s, "two"), &config).unwrap();
    let id = decision(&t, &key.address(&m));
    run(&mut t, &m, &NoScript, &config);
    txs::answer_as_person(&mut t, &id, "it_happened", NOW, &config).unwrap();
    assert!(t.mailbox.values().any(|e| e.mission == m
        && matches!(&e.occurrence, Occurrence::Decision { id: d, event: crate::mailbox::DecisionEvent::Answered } if *d == id)));
}

#[test]
fn the_router_moves_its_cursor_only_past_what_it_delivered() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    let (_, s) = launch(
        &mut t,
        &m,
        "fix",
        writing("w1"),
        Restart::Temporary,
        &config,
    )
    .unwrap();
    let generation = t.children[&(m.clone(), name("fix"))].generation;
    for _ in 0..(txs::ROUTE_BATCH + 3) {
        txs::report(&mut t, &s, generation, Report::NeedsYou(true), NOW, &config).unwrap();
    }
    let before = t.cursor;
    let passed = txs::route(&mut t, &config);
    assert_eq!(passed, txs::ROUTE_BATCH);
    assert_eq!(t.cursor, before + txs::ROUTE_BATCH as u64);
    let delivered = t
        .mailbox
        .values()
        .filter(|e| {
            matches!(
                e.occurrence,
                Occurrence::Child {
                    change: ChildChange::Paused { .. },
                    ..
                }
            )
        })
        .count();
    assert_eq!(
        delivered,
        txs::ROUTE_BATCH,
        "each passed event is delivered"
    );
}

/// A message step that changes no child row (it starts a new child, `other`), so
/// only the revision and the entry can tell that the mission moved on.
fn prepare_message(t: &mut Tables, m: &MissionId, config: &Config) -> crate::step::Prepared {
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
    let p = prepare(t, m, &script, NOW, config).unwrap();
    assert_eq!(p.input().entry.kind, "message");
    p
}

/// Every transaction that writes a row a step reads raises the revision: a step
/// prepared before it goes stale, with no child row of its own to compare.
#[test]
fn every_transaction_that_writes_what_a_step_reads_makes_it_stale() {
    type Case = (&'static str, fn(&Config) -> (Tables, crate::step::Prepared));
    let cases: [Case; 8] = [
        ("a move, its source", |c| {
            let mut t = world(true, c);
            let (a, b) = (mid(1), mid(2));
            let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, c).unwrap();
            let p = prepare_message(&mut t, &a, c);
            txs::move_child(&mut t, &s, &a, &b, NOW, c).unwrap();
            (t, p)
        }),
        ("a move, its target", |c| {
            let mut t = world(true, c);
            let (a, b) = (mid(1), mid(2));
            let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, c).unwrap();
            let p = prepare_message(&mut t, &b, c);
            txs::move_child(&mut t, &s, &a, &b, NOW, c).unwrap();
            (t, p)
        }),
        ("the executor's record", |c| {
            let mut t = world(true, c);
            let m = mid(1);
            act(
                &mut t,
                &m,
                vec![rule(start_intent("fix", writing("w1"), Restart::Temporary))],
                c,
            );
            let key = last_key(&t, &m);
            txs::start(&mut t, &m, key, NOW, c).unwrap();
            let p = prepare_message(&mut t, &m, c);
            txs::dispatched(&mut t, &m, key, &ChildRef::minted_session(&m, key), 1, c);
            (t, p)
        }),
        ("the executor's start", |c| {
            let mut t = world(true, c);
            let m = mid(1);
            act(
                &mut t,
                &m,
                vec![rule(start_intent("fix", writing("w1"), Restart::Temporary))],
                c,
            );
            let key = last_key(&t, &m);
            let p = prepare_message(&mut t, &m, c);
            txs::start(&mut t, &m, key, NOW, c).unwrap();
            (t, p)
        }),
        ("a result", |c| {
            let mut t = world(true, c);
            let m = mid(1);
            let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, c).unwrap();
            act(&mut t, &m, vec![rule(prompt_to(&s, "one"))], c);
            let key = last_key(&t, &m);
            txs::start(&mut t, &m, key, NOW, c).unwrap();
            let p = prepare_message(&mut t, &m, c);
            txs::settle(&mut t, &m, key, Settle::Ok(json!({})), NOW, c).unwrap();
            (t, p)
        }),
        ("a timer", |c| {
            let mut t = world(true, c);
            let m = mid(1);
            act(
                &mut t,
                &m,
                vec![rule(Intent::TimerSet {
                    key: "tick".to_owned(),
                    due: AT,
                })],
                c,
            );
            let p = prepare_message(&mut t, &m, c);
            txs::fire_timers(&mut t, NOW, c);
            (t, p)
        }),
        ("an answer", |c| {
            let mut t = world(true, c);
            let m = mid(1);
            let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, c).unwrap();
            let key = unknown(&mut t, &m, prompt_to(&s, "go on"), c).unwrap();
            run(&mut t, &m, &NoScript, c);
            let id = decision(&t, &key.address(&m));
            let p = prepare_message(&mut t, &m, c);
            txs::answer_as_person(&mut t, &id, "it_happened", NOW, c).unwrap();
            (t, p)
        }),
        ("a fold into the entry being stepped", |c| {
            let mut t = world(true, c);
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
            t.accept(update(1), c);
            let p = prepare(&t, &m, &NoScript, NOW, c).unwrap();
            t.accept(update(2), c);
            (t, p)
        }),
    ];
    let config = Config::default();
    for (label, case) in cases {
        let (mut t, p) = case(&config);
        assert_eq!(
            commit(&mut t, p, &mut RecordOnly, NOW, &config),
            Committed::Stale,
            "{label}: a step prepared before it must go stale"
        );
    }
}

/// A mission that is ending ends only when no entry about its children waits.
#[test]
fn the_end_waits_for_child_entries() {
    let config = Config::default();
    let mut t = world(true, &config);
    let m = mid(1);
    launch(
        &mut t,
        &m,
        "fix",
        writing("w1"),
        Restart::Temporary,
        &config,
    )
    .unwrap();
    end_by_person(&mut t, &m, &config);
    let generation = t.children[&(m.clone(), name("fix"))].generation;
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
    t.accept(child(ChildChange::Exited { generation }), &config);
    t.accept(
        child(ChildChange::Paused {
            log_seq: 77,
            generation,
        }),
        &config,
    );
    super::step(&mut t, &m, &NoScript, &config);
    assert_eq!(
        t.missions[&m].status,
        Status::Ending,
        "a child entry still waits, so the mission has not ended"
    );
    run(&mut t, &m, &NoScript, &config);
    assert_eq!(t.missions[&m].status, Status::Ended);
    assert!(
        !t.mailbox.values().any(|e| e.mission == m
            && matches!(e.occurrence, Occurrence::Child { .. })
            && e.state == EntryState::Dropped),
        "no child entry was dropped by the end"
    );
}

/// Three restarts in the window; a fourth failure inside it is not restarted, and one
/// exactly at the window's edge in awake time is.
#[test]
fn the_restart_window_holds_exactly_three_and_closes_at_its_edge() {
    let config = Config::default();
    let m = mid(1);
    let fail_at = |t: &mut Tables, child: &str, secs: u64| {
        bring_up(t, &m, &config).unwrap();
        exit_failed(
            t,
            &m,
            child,
            Now {
                awake: AT + secs,
                calendar: AT,
            },
            &config,
        );
        planned_starts(t, &m)
    };
    for (edge, restarted) in [(3_599, 0), (3_600, 1)] {
        let mut t = world(true, &config);
        act(
            &mut t,
            &m,
            vec![rule(restartable("fix", 3, 3_600))],
            &config,
        );
        for secs in 0..3 {
            assert_eq!(fail_at(&mut t, "fix", secs), 1, "restart {} of 3", secs + 1);
        }
        assert_eq!(
            fail_at(&mut t, "fix", edge),
            restarted,
            "a failure {edge} awake seconds after the window opened"
        );
    }
}
