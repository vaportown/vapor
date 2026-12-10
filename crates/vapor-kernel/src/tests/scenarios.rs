// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One scenario per rule and per defect. Each returns an error when the behaviour the
//! rule exists for is missing, so the mutation check can run them with a rule off.

use serde_json::json;

use super::{
    AT, Check, NOW, NoScript, Script, decision, ensure, last_key, mid, name, rule, run, session,
    start_intent, step, world, writing,
};
use crate::Config;
use crate::decisions::{AnswerRefused, DecisionKind, DecisionState, Stage};
use crate::effects::{
    EffectState, Intent, Judgement, Probe, PromptRef, Reason, Restart, Settle, after_fence, judge,
};
use crate::grants::{ApplyRefused, Grant, GrantSet, apply_waiting_change, self_change_within};
use crate::ids::{ChildRef, EffectKey, MissionId, OnceKey};
use crate::mailbox::Issuer;
use crate::mailbox::{Accepted, Arrival, ChildChange, Control, EntryState, Occurrence};
use crate::step::{Committed, Request, StepInput, TIMER_HANDOVER};
use crate::tables::{ChildStatus, Status, Tables};
use crate::txs::{self, Reconciled, Report};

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
    repeated_pause_in_one_generation_is_a_new_entry,
    control_lane_is_consumed_first,
    queued_request_fails_only_with_the_fence,
    a_rule_cannot_say_an_unknown_did_not_happen,
    consuming_effect_unknown_gives_no_retry,
    leave_unknown_keeps_the_refusal,
    renamed_child_with_the_same_prompt_is_refused,
    unknown_prompt_blocks_a_continuation_and_a_start_blocks_its_prompt,
    refusal_never_uses_up_a_once_key,
    missing_reference_fails_only_its_effect,
    continuation_counts_restarts_on_the_logical_child,
    lost_child_restarts_only_when_observed_gone,
    lost_child_stays_lost_and_holds_the_end,
    end_timeout_hands_children_to_root,
    no_restart_while_ending,
    restarts_stay_within_the_limit,
    no_automatic_restart_after_an_unknown_start,
    ephemeral_mission_ends_with_its_last_child,
    report_from_an_old_generation_is_refused,
    ending_withdraws_open_decisions,
    answer_is_one_conditional_write,
    a_stage_answers_only_with_a_decide_grant,
    child_left_follows_every_earlier_event,
    move_fails_old_parents_planned_effects,
    start_rechecks_the_parent,
    move_settles_the_old_reservation,
    self_change_compares_with_held_grants,
    waiting_self_change_is_checked_again_at_apply,
    rerun_step_has_the_same_keys,
);

/// Puts a message entry in `m`'s mailbox so that the next step runs a script.
pub(super) fn poke(t: &mut Tables, m: &MissionId, tag: &str, config: &Config) {
    t.accept(
        Arrival {
            mission: m.clone(),
            issuer: Issuer::kernel(),
            occurrence: Occurrence::Message {
                firing: tag.to_owned(),
            },
            subject: m.address(),
            body: json!({}),
            at: AT,
            coalesce_state: false,
            hold: None,
        },
        config,
    );
}

/// One step of `m` that runs `effects` for a poke.
pub(super) fn act(
    t: &mut Tables,
    m: &MissionId,
    effects: Vec<Request>,
    config: &Config,
) -> Option<Committed> {
    run(t, m, &NoScript, config);
    poke(t, m, &format!("p{}", t.next_seq), config);
    let script = Script(move |input: &StepInput| {
        if input.entry.kind == "message" {
            effects.clone()
        } else {
            Vec::new()
        }
    });
    let out = step(t, m, &script, config);
    run(t, m, &NoScript, config);
    out
}

pub(super) fn row_state(
    t: &Tables,
    m: &MissionId,
    key: EffectKey,
) -> Option<(EffectState, Option<Reason>)> {
    t.effects
        .get(&(m.clone(), key))
        .map(|r| (r.state, r.reason.clone()))
}

/// Starts child `child` of `m` through the whole path: plan, start, dispatch, the
/// wrapper's first report, routing, and the step that sees `child.started`.
pub(super) fn launch(
    t: &mut Tables,
    m: &MissionId,
    child: &str,
    prompt: PromptRef,
    restart: Restart,
    config: &Config,
) -> Result<(EffectKey, ChildRef), String> {
    act(
        t,
        m,
        vec![rule(start_intent(child, prompt, restart))],
        config,
    );
    let key = last_key(t, m);
    let s = ChildRef::minted_session(m, key);
    txs::start(t, m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::dispatched(t, m, key, &s, 1, config);
    txs::settle(
        t,
        m,
        key,
        Settle::Ok(json!({ "session": s.to_string() })),
        NOW,
        config,
    )
    .map_err(|e| format!("{e:?}"))?;
    let generation = t
        .children
        .get(&(m.clone(), name(child)))
        .map_or(1, |r| r.generation);
    txs::report(t, &s, generation, Report::Started, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::route(t, config);
    run(t, m, &NoScript, config);
    Ok((key, s))
}

pub(super) fn child_status(t: &Tables, m: &MissionId, child: &str) -> Option<ChildStatus> {
    t.children.get(&(m.clone(), name(child))).map(|r| r.status)
}

pub(super) fn deliver_child(
    t: &mut Tables,
    m: &MissionId,
    child: &str,
    change: ChildChange,
    body: serde_json::Value,
    config: &Config,
) {
    t.accept(
        Arrival {
            mission: m.clone(),
            issuer: Issuer::kernel(),
            occurrence: Occurrence::Child {
                name: name(child),
                change,
            },
            subject: String::new(),
            body,
            at: AT,
            coalesce_state: false,
            hold: None,
        },
        config,
    );
    run(t, m, &NoScript, config);
}

pub(super) fn planned_starts(t: &Tables, m: &MissionId) -> usize {
    t.effects
        .values()
        .filter(|r| {
            &r.mission == m
                && matches!(r.intent, Intent::SessionStart { .. })
                && r.state == EffectState::Planned
        })
        .count()
}

/// Makes an outside effect of `m` unknown: plan it, start it, settle it unknown.
pub(super) fn unknown(
    t: &mut Tables,
    m: &MissionId,
    intent: Intent,
    config: &Config,
) -> Result<EffectKey, String> {
    act(t, m, vec![rule(intent)], config);
    let key = last_key(t, m);
    txs::start(t, m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::settle(t, m, key, Settle::Unknown(Reason::Unclear), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    Ok(key)
}

pub(super) fn prompt_to(s: &ChildRef, text: &str) -> Intent {
    Intent::SessionPrompt {
        session: s.clone(),
        prompt: PromptRef::literal(text),
    }
}

fn repeated_pause_in_one_generation_is_a_new_entry(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let pause = |seq| Arrival {
        mission: m.clone(),
        issuer: Issuer::kernel(),
        occurrence: Occurrence::Child {
            name: name("fix"),
            change: ChildChange::Paused {
                log_seq: seq,
                generation: 1,
            },
        },
        subject: String::new(),
        body: json!({}),
        at: AT,
        coalesce_state: false,
        hold: None,
    };
    let first = t.accept(pause(10), config);
    let again = t.accept(pause(10), config);
    let second = t.accept(pause(12), config);
    ensure(matches!(first, Accepted::New(_)), "first pause accepted")?;
    ensure(
        again == Accepted::Duplicate,
        "the same pause delivered twice is one entry",
    )?;
    ensure(
        matches!(second, Accepted::New(_)),
        "a second pause in the same generation is a new entry",
    )
}

fn control_lane_is_consumed_first(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    poke(&mut t, &m, "first", config);
    t.accept(
        Arrival {
            mission: m.clone(),
            issuer: Issuer::person(),
            occurrence: Occurrence::Control {
                request: "r1".to_owned(),
                command: Control::Paused,
            },
            subject: m.address(),
            body: json!({}),
            at: AT,
            coalesce_state: false,
            hold: None,
        },
        config,
    );
    let next = t.next_entry(&m, config).map(|e| e.kind.clone());
    ensure(
        next.as_deref() == Some("mission.paused"),
        "the person's pause is taken before an earlier normal entry",
    )
}

fn queued_request_fails_only_with_the_fence(config: &Config) -> Check {
    let command = crate::effects::Command::SessionPrompt;
    ensure(
        judge(command, Probe::NotTaken, config) == Judgement::Fence,
        "a request not yet taken needs the fence",
    )?;
    ensure(
        after_fence(false) == Settle::Unknown(Reason::Unclear),
        "a claim that won the race gives unknown",
    )?;
    ensure(
        after_fence(true) == Settle::Failed(Reason::Cancelled),
        "a cancelled request gives failed",
    )?;
    ensure(
        judge(command, Probe::Unclear, config)
            == Judgement::Write(Settle::Unknown(Reason::Unclear)),
        "a claimed, unsettled request is unknown",
    )
}

fn a_rule_cannot_say_an_unknown_did_not_happen(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let id = decision(&t, &key.address(&m));
    let stage = t.decisions.get(&id).map(|d| d.stage);
    ensure(
        stage == Some(Stage::Rules),
        "the rules stage is entered with the decide grant",
    )?;
    let by_rule = txs::answer_at(&mut t, &id, Stage::Rules, "it_did_not", NOW, config);
    ensure(
        by_rule == Err(AnswerRefused::PersonOnly),
        "a rule may not choose it_did_not",
    )?;
    let by_rule = txs::answer_at(&mut t, &id, Stage::Rules, "retry", NOW, config);
    ensure(by_rule.is_err(), "a rule may not choose retry")?;
    ensure(
        row_state(&t, &m, key).map(|r| r.0) == Some(EffectState::Unknown),
        "the row stays unknown",
    )
}

fn consuming_effect_unknown_gives_no_retry(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let retry_on_unknown = {
        let s = s.clone();
        Script(move |input: &StepInput| {
            if input.entry.kind == "effect.unknown" {
                vec![rule(prompt_to(&s, "go on"))]
            } else {
                Vec::new()
            }
        })
    };
    act(&mut t, &m, vec![rule(prompt_to(&s, "go on"))], config);
    let key = last_key(&t, &m);
    txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
    txs::settle(
        &mut t,
        &m,
        key,
        Settle::Unknown(Reason::Unclear),
        NOW,
        config,
    )
    .map_err(|e| format!("{e:?}"))?;
    run(&mut t, &m, &retry_on_unknown, config);
    let retry = last_key(&t, &m);
    ensure(retry != key, "the rule proposed a retry")?;
    ensure(
        row_state(&t, &m, retry) == Some((EffectState::Failed, Some(Reason::UnknownPending))),
        "the retry is refused while the first prompt is unknown",
    )
}

fn leave_unknown_keeps_the_refusal(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let id = decision(&t, &key.address(&m));
    txs::answer_at(&mut t, &id, Stage::Rules, "leave_unknown", NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    act(&mut t, &m, vec![rule(prompt_to(&s, "go on"))], config);
    let again = last_key(&t, &m);
    ensure(
        row_state(&t, &m, again) == Some((EffectState::Failed, Some(Reason::UnknownPending))),
        "leave_unknown closes the Decision but the row stays unknown and refuses the same prompt",
    )
}

// renaming the child does not escape the refusal.
fn renamed_child_with_the_same_prompt_is_refused(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    unknown(
        &mut t,
        &m,
        start_intent("fix", writing("w1"), Restart::Temporary),
        config,
    )?;
    act(
        &mut t,
        &m,
        vec![rule(start_intent(
            "fix2",
            writing("w1"),
            Restart::Temporary,
        ))],
        config,
    );
    let renamed = last_key(&t, &m);
    ensure(
        row_state(&t, &m, renamed) == Some((EffectState::Failed, Some(Reason::UnknownPending))),
        "a start of the same prompt under another name is refused",
    )
}

// an unknown prompt also blocks `continue` on that session, and an
// unknown start blocks a prompt of the same text.
fn unknown_prompt_blocks_a_continuation_and_a_start_blocks_its_prompt(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let continuation = Intent::SessionStart {
        child: crate::effects::ChildSpec::new(name("fix2"), Restart::Temporary),
        prompt: writing("w9"),
        continues: Some(s.clone()),
        generation: 1,
    };
    act(&mut t, &m, vec![rule(continuation)], config);
    let k = last_key(&t, &m);
    ensure(
        row_state(&t, &m, k) == Some((EffectState::Failed, Some(Reason::UnknownPending))),
        "a continuation of a session with an unknown prompt is refused",
    )?;
    let mut t = world(true, config);
    let (_, s) = launch(
        &mut t,
        &m,
        "other",
        writing("w0"),
        Restart::Temporary,
        config,
    )?;
    unknown(
        &mut t,
        &m,
        start_intent("fix", PromptRef::literal("do it"), Restart::Temporary),
        config,
    )?;
    act(&mut t, &m, vec![rule(prompt_to(&s, "do it"))], config);
    let k = last_key(&t, &m);
    ensure(
        row_state(&t, &m, k) == Some((EffectState::Failed, Some(Reason::UnknownPending))),
        "a prompt of the text an unknown start carried is refused",
    )
}

fn refusal_never_uses_up_a_once_key(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let once = OnceKey::parse("pr-1234-fix").map_err(|e| e.to_string())?;
    let start = || rule(start_intent("fix", writing("w1"), Restart::Temporary)).once(once.clone());
    let held = t
        .missions
        .get(&m)
        .map(|r| r.held.clone())
        .unwrap_or_default();
    if let Some(r) = t.missions.get_mut(&m) {
        r.held = GrantSet(vec![Grant::families("narrow", &["notify"])]);
    }
    act(&mut t, &m, vec![start()], config);
    let refused = last_key(&t, &m);
    ensure(
        row_state(&t, &m, refused).map(|r| r.1) == Some(Some(Reason::Grant)),
        "refused by its grant",
    )?;
    if let Some(r) = t.missions.get_mut(&m) {
        r.held = held;
    }
    act(&mut t, &m, vec![start()], config);
    let first = last_key(&t, &m);
    ensure(
        row_state(&t, &m, first).map(|r| r.0) == Some(EffectState::Planned),
        "the key is free after a refusal",
    )?;
    txs::start(&mut t, &m, first, NOW, config).map_err(|e| format!("{e:?}"))?;
    ensure(
        row_state(&t, &m, first).map(|r| r.0) == Some(EffectState::Started),
        "the first start claims the key",
    )?;
    txs::settle(
        &mut t,
        &m,
        first,
        Settle::Failed(Reason::Named("dispatch".to_owned())),
        NOW,
        config,
    )
    .map_err(|e| format!("{e:?}"))?;
    run(&mut t, &m, &NoScript, config);
    act(&mut t, &m, vec![start()], config);
    let third = last_key(&t, &m);
    ensure(
        row_state(&t, &m, third) == Some((EffectState::Failed, Some(Reason::Duplicate))),
        "a claim is never released, even after the effect failed",
    )?;
    ensure(
        t.once.len() == 1 && t.effects.len() >= 3,
        "the duplicate row sits beside the claim",
    )
}

fn missing_reference_fails_only_its_effect(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let unresolved = Request {
        intent: Err(crate::step::Unresolved {
            command: crate::effects::Command::SessionStart,
            path: "entry.body.outcome".to_owned(),
        }),
        once: None,
        notify: false,
    };
    let set = rule(Intent::StateSet {
        key: "seen".to_owned(),
        value: json!(true),
    });
    let out = act(&mut t, &m, vec![unresolved, set], config);
    ensure(matches!(out, Some(Committed::Step(_))), "the step commits")?;
    let failed = t
        .effects
        .values()
        .any(|r| r.reason == Some(Reason::Reference));
    ensure(
        failed,
        "the effect with the missing reference is failed, reference",
    )?;
    ensure(
        t.missions.get(&m).is_some_and(|r| {
            r.state.get("seen") == Some(&json!(true)) && r.status == Status::Active
        }),
        "the rest of the step applies",
    )
}

fn continuation_counts_restarts_on_the_logical_child(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(Intent::SessionStart {
            child: crate::effects::ChildSpec {
                max_restarts: 1,
                ..crate::effects::ChildSpec::new(name("fix"), Restart::Transient)
            },
            prompt: writing("w1"),
            continues: None,
            generation: 1,
        })],
        config,
    );
    let mut key = last_key(&t, &m);
    for round in 1..=2u32 {
        txs::start(&mut t, &m, key, NOW, config).map_err(|e| format!("{e:?}"))?;
        let s = session(&format!("fix-record-{round}"));
        txs::dispatched(&mut t, &m, key, &s, 0, config);
        txs::report(&mut t, &s, round, Report::Started, NOW, config)
            .map_err(|e| format!("{e:?}"))?;
        txs::route(&mut t, config);
        run(&mut t, &m, &NoScript, config);
        txs::report(
            &mut t,
            &s,
            round,
            Report::Ended(crate::effects::Outcome::Failed),
            NOW,
            config,
        )
        .map_err(|e| format!("{e:?}"))?;
        txs::route(&mut t, config);
        run(&mut t, &m, &NoScript, config);
        key = last_key(&t, &m);
    }
    let restarts = t
        .effects
        .values()
        .filter(|r| {
            r.origin == crate::effects::Origin::Kernel
                && matches!(r.intent, Intent::SessionStart { .. })
        })
        .count();
    ensure(
        restarts == 1,
        "one restart within max_restarts = 1, though the continuation has a new record id",
    )?;
    ensure(
        t.decisions
            .values()
            .any(|d| d.kind == DecisionKind::Supervision),
        "the second failure asks the person",
    )
}

fn lost_child_restarts_only_when_observed_gone(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    launch(&mut t, &m, "fix", writing("w1"), Restart::Transient, config)?;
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
        planned_starts(&t, &m) == 0,
        "no restart while the old process may still run",
    )?;
    ensure(
        !t.decisions.values().any(|d| {
            d.choices.iter().any(|c| c.id.contains("restart")) && d.state == DecisionState::Open
        }),
        "no Decision offers to restart a lost child",
    )?;
    let mut t = world(true, config);
    launch(&mut t, &m, "fix", writing("w1"), Restart::Transient, config)?;
    txs::reconcile(
        &mut t,
        &m,
        &name("fix"),
        Reconciled::Lost { gone: true },
        NOW,
        config,
    );
    run(&mut t, &m, &NoScript, config);
    ensure(
        planned_starts(&t, &m) == 1,
        "a restart once the process is observed gone",
    )
}

// lost is a status, not an exit.
fn lost_child_stays_lost_and_holds_the_end(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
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
        child_status(&t, &m, "fix") == Some(ChildStatus::Lost),
        "a lost child is lost, not exited",
    )?;
    end_by_person(&mut t, &m, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ending),
        "the end waits for the lost child",
    )
}

pub(super) fn end_by_person(t: &mut Tables, m: &MissionId, config: &Config) {
    t.accept(
        Arrival {
            mission: m.clone(),
            issuer: Issuer::person(),
            occurrence: Occurrence::Control {
                request: format!("end{}", t.next_seq),
                command: Control::Ending,
            },
            subject: m.address(),
            body: json!({}),
            at: AT,
            coalesce_state: false,
            hold: None,
        },
        config,
    );
    run(t, m, &NoScript, config);
}

pub(super) fn fire_handover(t: &mut Tables, m: &MissionId, config: &Config) {
    let due = t
        .timers
        .get(&(m.clone(), TIMER_HANDOVER.to_owned()))
        .map_or(0, |t| t.due);
    txs::fire_timers(t, crate::Now::at(due), config);
    run(t, m, &NoScript, config);
}

// no child is left under an ended parent.
fn end_timeout_hands_children_to_root(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    end_by_person(&mut t, &m, config);
    fire_handover(&mut t, &m, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "ended at the timeout",
    )?;
    ensure(
        t.live_children(&m).next().is_none(),
        "no live child under the ended mission",
    )?;
    let handed = t.parent_of(&s).map(|r| (r.mission.clone(), r.status));
    ensure(
        handed == Some((MissionId::root(), ChildStatus::Handed)),
        "the child is root's",
    )?;
    ensure(
        t.decisions.values().any(|d| {
            d.mission.is_root() && d.state == DecisionState::Open && d.about == s.to_string()
        }),
        "root asks the person about it, and that Decision is not withdrawn",
    )
}

fn no_restart_while_ending(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Transient, config)?;
    end_by_person(&mut t, &m, config);
    txs::report(
        &mut t,
        &s,
        1,
        Report::Ended(crate::effects::Outcome::Failed),
        NOW,
        config,
    )
    .map_err(|e| format!("{e:?}"))?;
    txs::route(&mut t, config);
    run(&mut t, &m, &NoScript, config);
    let restarted = t.effects.values().any(|r| {
        r.origin == crate::effects::Origin::Kernel
            && matches!(r.intent, Intent::SessionStart { .. })
            && r.state != EffectState::Failed
    });
    ensure(
        !restarted,
        "a child that fails while its parent ends is not restarted",
    )?;
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "and the parent ends",
    )
}

fn restarts_stay_within_the_limit(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(Intent::SessionStart {
            child: crate::effects::ChildSpec {
                max_restarts: 1,
                ..crate::effects::ChildSpec::new(name("fix"), Restart::Transient)
            },
            prompt: writing("w1"),
            continues: None,
            generation: 1,
        })],
        config,
    );
    for generation in 1..=3u32 {
        deliver_child(
            &mut t,
            &m,
            "fix",
            ChildChange::Exited { generation },
            json!({ "reason": "failed" }),
            config,
        );
    }
    let restarts = t
        .effects
        .values()
        .filter(|r| r.origin == crate::effects::Origin::Kernel)
        .count();
    ensure(restarts == 1, "one restart for max_restarts = 1")
}

fn no_automatic_restart_after_an_unknown_start(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    unknown(
        &mut t,
        &m,
        start_intent("fix", writing("w1"), Restart::Transient),
        config,
    )?;
    deliver_child(
        &mut t,
        &m,
        "fix",
        ChildChange::Exited { generation: 1 },
        json!({ "reason": "failed" }),
        config,
    );
    let proposed = t
        .effects
        .values()
        .any(|r| r.origin == crate::effects::Origin::Kernel);
    ensure(
        !proposed,
        "supervision proposes no restart for a child whose start is unknown",
    )
}

// an ephemeral mission ends when its last child exits, whatever its rules.
fn ephemeral_mission_ends_with_its_last_child(config: &Config) -> Check {
    let mut t = world(false, config);
    let m = mid(1);
    let (_, s) = launch(
        &mut t,
        &m,
        "main",
        writing("w1"),
        Restart::Temporary,
        config,
    )?;
    let restart_rule = Script(|input: &StepInput| {
        if input.entry.kind == "child.exited" {
            vec![rule(start_intent(
                "again",
                writing("w2"),
                Restart::Temporary,
            ))]
        } else {
            Vec::new()
        }
    });
    txs::report(
        &mut t,
        &s,
        1,
        Report::Ended(crate::effects::Outcome::Finished),
        NOW,
        config,
    )
    .map_err(|e| format!("{e:?}"))?;
    txs::route(&mut t, config);
    run(&mut t, &m, &restart_rule, config);
    ensure(
        t.missions.get(&m).map(|r| r.status) == Some(Status::Ended),
        "the mission ends with its last child",
    )?;
    let k = last_key(&t, &m);
    ensure(
        row_state(&t, &m, k) == Some((EffectState::Failed, Some(Reason::EphemeralDone))),
        "a rule's start in that step is refused",
    )
}

fn report_from_an_old_generation_is_refused(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Transient, config)?;
    if let Some(r) = t.children.get_mut(&(m.clone(), name("fix"))) {
        r.generation = 2;
    }
    let old = txs::report(&mut t, &s, 1, Report::NeedsYou(true), NOW, config);
    ensure(
        old == Err(txs::Refused::Fenced),
        "a fenced wrapper's report is refused",
    )
}

// withdrawn with the asker.
fn ending_withdraws_open_decisions(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    act(
        &mut t,
        &m,
        vec![rule(Intent::SessionStart {
            child: crate::effects::ChildSpec {
                max_restarts: 0,
                ..crate::effects::ChildSpec::new(name("fix"), Restart::Transient)
            },
            prompt: writing("w1"),
            continues: None,
            generation: 1,
        })],
        config,
    );
    deliver_child(
        &mut t,
        &m,
        "fix",
        ChildChange::Exited { generation: 1 },
        json!({ "reason": "failed" }),
        config,
    );
    let id = t
        .decisions
        .values()
        .find(|d| d.kind == DecisionKind::Supervision)
        .map(|d| d.id.clone())
        .ok_or("no supervision Decision")?;
    end_by_person(&mut t, &m, config);
    ensure(
        t.decisions.get(&id).map(|d| d.state) == Some(DecisionState::Withdrawn),
        "the mission's Decision is withdrawn when it ends",
    )?;
    let late = txs::answer_as_person(&mut t, &id, "restart_once", NOW, config);
    ensure(late.is_err(), "a late answer changes nothing")
}

// the conditional write.
fn answer_is_one_conditional_write(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let id = decision(&t, &key.address(&m));
    let early = txs::answer_as_person(&mut t, &id, "it_happened", NOW, config);
    ensure(
        early == Err(AnswerRefused::Stage),
        "the person cannot answer while the rules stage holds it",
    )?;
    txs::answer_at(&mut t, &id, Stage::Rules, "it_happened", NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    let twice = txs::answer_at(&mut t, &id, Stage::Rules, "leave_unknown", NOW, config);
    ensure(twice.is_err(), "a second answer changes nothing")?;
    ensure(
        t.decisions
            .get(&id)
            .and_then(|d| d.answer.as_ref())
            .map(|a| a.choice.as_str())
            == Some("it_happened"),
        "the first answer stands",
    )
}

fn a_stage_answers_only_with_a_decide_grant(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    let (_, s) = launch(&mut t, &m, "fix", writing("w1"), Restart::Temporary, config)?;
    let key = unknown(&mut t, &m, prompt_to(&s, "go on"), config)?;
    let id = decision(&t, &key.address(&m));
    // The grant is read at write time: the mission lost it after the question.
    if let Some(r) = t.missions.get_mut(&m) {
        r.held = GrantSet(vec![Grant::families("plain", &["session.*"])]);
    }
    let r = txs::answer_at(&mut t, &id, Stage::Rules, "it_happened", NOW, config);
    ensure(
        r == Err(AnswerRefused::NoDecideGrant),
        "no decide grant, no answer",
    )
}

fn child_left_follows_every_earlier_event(config: &Config) -> Check {
    let mut t = world(false, config);
    let a = mid(1);
    let b = mid(2);
    let (_, s) = launch(
        &mut t,
        &a,
        "main",
        writing("w1"),
        Restart::Temporary,
        config,
    )?;
    let q = txs::report(&mut t, &s, 1, Report::NeedsYou(true), NOW, config)
        .map_err(|e| format!("{e:?}"))?;
    txs::move_child(&mut t, &s, &a, &b, NOW, config).map_err(|e| format!("{e:?}"))?;
    run(&mut t, &a, &NoScript, config);
    while txs::route(&mut t, config) > 0 {}
    run(&mut t, &a, &NoScript, config);
    run(&mut t, &b, &NoScript, config);
    // The router had not passed the event at the move, so it reaches the target.
    let q_entry = t
        .mailbox
        .values()
        .find(|e| e.mission == b && e.log_seq == Some(q));
    ensure(
        q_entry.is_some_and(|e| e.state == EntryState::Done),
        "the event before the move reaches the target and is handled",
    )?;
    let left = t.mailbox.values().find(|e| {
        e.mission == a && matches!(e.occurrence, Occurrence::Moved { joined: false, .. })
    });
    ensure(
        left.is_some_and(|e| e.seq > q_entry.map_or(0, |q| q.seq)),
        "child.left reaches the old mission after every earlier event",
    )?;
    ensure(
        t.missions.get(&a).map(|r| r.status) == Some(Status::Ended),
        "the ephemeral old mission ends after child.left",
    )
}

fn move_fails_old_parents_planned_effects(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    act(&mut t, &a, vec![rule(prompt_to(&s, "go on"))], config);
    let k = last_key(&t, &a);
    txs::move_child(&mut t, &s, &a, &b, NOW, config).map_err(|e| format!("{e:?}"))?;
    ensure(
        row_state(&t, &a, k) == Some((EffectState::Failed, Some(Reason::Moved))),
        "the move fails the old parent's planned prompt",
    )
}

fn start_rechecks_the_parent(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    act(&mut t, &a, vec![rule(prompt_to(&s, "go on"))], config);
    let k = last_key(&t, &a);
    // Another path changed the parent and left the row planned.
    if let Some(mut row) = t.children.remove(&(a.clone(), name("fix"))) {
        row.mission = b.clone();
        t.children.insert((b.clone(), name("fix")), row);
    }
    let refused = txs::start(&mut t, &a, k, NOW, config).map_err(|e| format!("{e:?}"))?;
    ensure(
        refused == Some(Reason::Moved),
        "the start re-checks the subject's parent",
    )
}

fn move_settles_the_old_reservation(config: &Config) -> Check {
    let mut t = world(true, config);
    let (a, b) = (mid(1), mid(2));
    let (_, s) = launch(&mut t, &a, "fix", writing("w1"), Restart::Temporary, config)?;
    ensure(
        t.reservations.contains_key(&(a.clone(), s.clone())),
        "the kept mission reserved fuel",
    )?;
    txs::move_child(&mut t, &s, &a, &b, NOW, config).map_err(|e| format!("{e:?}"))?;
    let owners = t.reservations.keys().filter(|(_, c)| c == &s).count();
    ensure(
        owners == 1 && t.reservations.contains_key(&(b.clone(), s.clone())),
        "fuel is reserved for the session in one mission",
    )
}

fn read() -> GrantSet {
    GrantSet(vec![Grant::families("r", &["mission.read"])])
}

fn read_start() -> GrantSet {
    GrantSet(vec![Grant::families(
        "rs",
        &["mission.read", "session.start"],
    )])
}

fn self_change_compares_with_held_grants(config: &Config) -> Check {
    let parent = super::root_grants();
    ensure(
        !self_change_within(&read_start(), &read(), &parent, &read_start(), config),
        "a version the person wrote and did not move to widens nothing for the agent",
    )?;
    ensure(
        self_change_within(&read(), &read(), &parent, &read_start(), config),
        "a narrowing passes",
    )
}

fn waiting_self_change_is_checked_again_at_apply(config: &Config) -> Check {
    let parent = super::root_grants();
    let r = apply_waiting_change(&read_start(), false, &read(), &parent, config);
    ensure(
        r == Err(ApplyRefused::BaseChanged),
        "a narrowing since the question makes apply refuse",
    )?;
    ensure(
        apply_waiting_change(&read(), false, &read(), &parent, config).is_ok(),
        "within the pin, it applies",
    )
}

// Invariant KeyStable.
fn rerun_step_has_the_same_keys(config: &Config) -> Check {
    let mut t = world(true, config);
    let m = mid(1);
    poke(&mut t, &m, "again", config);
    let script = Script(|_: &StepInput| {
        vec![
            rule(start_intent("fix", writing("w1"), Restart::Temporary)),
            rule(Intent::TimerSet {
                key: "t".to_owned(),
                due: 5,
            }),
        ]
    });
    let a = crate::step::prepare(&t, &m, &script, NOW, config).ok_or("nothing to step")?;
    let b = crate::step::prepare(&t, &m, &script, NOW, config).ok_or("nothing to step")?;
    ensure(
        a.keys() == b.keys() && a.digests() == b.digests(),
        "a re-run step gives the same keys and digests",
    )
}
