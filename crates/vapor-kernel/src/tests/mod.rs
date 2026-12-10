// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Regression scenarios, one per defect the formal model or the review found, and the
//! mutation check: every scenario passes with every rule on, and turning any one rule
//! off makes at least one scenario fail.

mod claims;
mod fixes;
mod grants_props;
mod interleave;
mod liars;
mod mailbox;
mod moves;
mod program_mailbox;
mod scenarios;
mod vocab;

use std::collections::BTreeSet;

use crate::decisions::DecisionKind;
use crate::effects::{ChildSpec, Intent, PromptRef, Restart};
use crate::grants::{Grant, GrantSet};
use crate::ids::{ChildName, ChildRef, DecisionId, EffectKey, MissionId};
use crate::mailbox::{Arrival, Issuer, Occurrence};
use crate::step::{
    Committed, Handler, HandlerOutput, Handlers, RecordOnly, Request, StepInput, commit, prepare,
};
use crate::tables::Tables;
use crate::{Config, Now};

/// The time tests run at: both clocks at 1,000 s.
pub(crate) const AT: u64 = 1_000;
pub(crate) const NOW: Now = Now {
    awake: AT,
    calendar: AT,
};

pub(crate) type Check = Result<(), String>;

pub(crate) fn ensure(ok: bool, what: &str) -> Check {
    if ok { Ok(()) } else { Err(what.to_owned()) }
}

pub(crate) fn mid(n: u32) -> MissionId {
    MissionId::parse(&format!("m_{n:026}")).unwrap()
}

pub(crate) fn name(n: &str) -> ChildName {
    ChildName::parse(n).unwrap()
}

pub(crate) fn session(n: &str) -> ChildRef {
    ChildRef::parse(&format!("session/{n}")).unwrap()
}

pub(crate) fn writing(n: &str) -> PromptRef {
    PromptRef::Writing(format!("writing/{n}"))
}

/// The grants a test mission holds: every session and mission command over itself,
/// and the `decide` grant for the kinds a rule may answer.
pub(crate) fn mission_grants() -> GrantSet {
    let mut g = Grant::families("work", &["session.*", "mission.*", "decision.*", "notify"]);
    g.decide = [DecisionKind::UncertainOutcome, DecisionKind::Question]
        .into_iter()
        .collect();
    GrantSet(vec![g])
}

pub(crate) fn root_grants() -> GrantSet {
    GrantSet::everything(
        [
            DecisionKind::UncertainOutcome,
            DecisionKind::Question,
            DecisionKind::Prompt,
        ]
        .into_iter()
        .collect::<BTreeSet<_>>(),
    )
}

/// Root and missions `m_…1` (and `m_…2`), active, with their `mission.started`
/// entries consumed.
pub(crate) fn world(kept: bool, config: &Config) -> Tables {
    let mut t = Tables::new(root_grants());
    for n in [1, 2] {
        t.create_mission(
            mid(n),
            MissionId::root(),
            kept,
            mission_grants(),
            AT,
            config,
        )
        .unwrap();
        run(&mut t, &mid(n), &NoScript, config);
    }
    t
}

pub(crate) struct NoScript;

impl Handlers for NoScript {
    fn handle(&self, _: &StepInput) -> HandlerOutput {
        HandlerOutput::default()
    }
}

/// Handlers from a closure: the effects a rule would produce for an entry.
pub(crate) struct Script<F: Fn(&StepInput) -> Vec<Request>>(pub F);

impl<F: Fn(&StepInput) -> Vec<Request>> Handlers for Script<F> {
    fn handle(&self, input: &StepInput) -> HandlerOutput {
        HandlerOutput {
            effects: (self.0)(input)
                .into_iter()
                .map(|r| (Handler::Rule("r".to_owned()), r))
                .collect(),
            handler: "rules".to_owned(),
            ..HandlerOutput::default()
        }
    }
}

/// Handlers from a closure that names the stage of each effect.
pub(crate) struct Staged<F: Fn(&StepInput) -> Vec<(Handler, Request)>>(pub F);

impl<F: Fn(&StepInput) -> Vec<(Handler, Request)>> Handlers for Staged<F> {
    fn handle(&self, input: &StepInput) -> HandlerOutput {
        HandlerOutput {
            effects: (self.0)(input),
            handler: "staged".to_owned(),
            ..HandlerOutput::default()
        }
    }
}

/// One step of `m`, prepared again whenever the commit finds the mission moved on.
pub(crate) fn step(
    t: &mut Tables,
    m: &MissionId,
    h: &dyn Handlers,
    config: &Config,
) -> Option<Committed> {
    for _ in 0..4 {
        let p = prepare(t, m, h, NOW, config)?;
        let out = commit(t, p, &mut RecordOnly, NOW, config);
        if out != Committed::Stale {
            return Some(out);
        }
    }
    Some(Committed::Stale)
}

/// An arrival on a kernel path, at [`AT`].
pub(crate) fn arrival(m: &MissionId, occurrence: Occurrence) -> Arrival {
    Arrival {
        mission: m.clone(),
        issuer: Issuer::kernel(),
        occurrence,
        subject: m.address(),
        body: serde_json::json!({}),
        at: AT,
        coalesce_state: false,
        hold: None,
    }
}

/// The newest record of a Decision's request.
pub(crate) fn decision(t: &Tables, request: &str) -> DecisionId {
    t.decision_for(request).unwrap().id.clone()
}

pub(crate) fn run(t: &mut Tables, m: &MissionId, h: &dyn Handlers, config: &Config) {
    for _ in 0..64 {
        if step(t, m, h, config).is_none() {
            return;
        }
    }
}

pub(crate) fn rule(intent: Intent) -> Request {
    Request::new(intent)
}

pub(crate) fn start_intent(child: &str, prompt: PromptRef, restart: Restart) -> Intent {
    Intent::SessionStart {
        child: ChildSpec::new(name(child), restart),
        prompt,
        continues: None,
        generation: 1,
    }
}

/// The key of the newest effect row of `m`.
pub(crate) fn last_key(t: &Tables, m: &MissionId) -> EffectKey {
    t.effects
        .keys()
        .filter(|(mm, _)| mm == m)
        .map(|(_, k)| *k)
        .max()
        .unwrap()
}

pub(crate) fn scenarios_act(t: &mut Tables, m: &MissionId, effects: Vec<Request>, config: &Config) {
    scenarios::act(t, m, effects, config);
}

pub(crate) fn scenarios_launch(t: &mut Tables, m: &MissionId, child: &str, config: &Config) {
    scenarios::launch(t, m, child, writing("w1"), Restart::Temporary, config).unwrap();
}

#[test]
fn every_scenario_passes_with_every_rule_on() {
    let config = Config::default();
    for (label, scenario) in all_scenarios() {
        if let Err(e) = scenario(&config) {
            panic!("{label}: {e}");
        }
    }
}

type Named = (&'static str, fn(&Config) -> Check);

fn all_scenarios() -> Vec<Named> {
    // The liars' scenarios go first: each is short, and the mutation check stops at
    // the first scenario that fails, so their rules do not run the whole list.
    liars::ALL
        .iter()
        .chain(vocab::ALL.iter())
        .chain(scenarios::ALL.iter())
        .chain(fixes::ALL.iter())
        .chain(moves::ALL.iter())
        .copied()
        .collect()
}

/// The mutation check: each rule turned off alone fails at least one scenario. The
/// rules are independent, so they run on a few threads.
#[test]
fn every_rule_turned_off_fails_some_scenario() {
    let rules = crate::Rule::ALL;
    let missed: Vec<crate::Rule> = std::thread::scope(|s| {
        let handles: Vec<_> = rules
            .chunks(rules.len().div_ceil(4))
            .map(|chunk| {
                s.spawn(move || {
                    chunk
                        .iter()
                        .copied()
                        .filter(|rule| {
                            let config = Config::without(*rule);
                            !all_scenarios()
                                .iter()
                                .any(|(_, scenario)| scenario(&config).is_err())
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    assert!(missed.is_empty(), "rules no scenario catches: {missed:?}");
}

/// Prints which scenarios catch each rule (the pull request's mutation list).
#[test]
#[ignore = "prints the mutation table"]
fn print_mutation_table() {
    for rule in crate::Rule::ALL {
        let config = Config::without(rule);
        let caught: Vec<&str> = all_scenarios()
            .into_iter()
            .filter(|(_, scenario)| scenario(&config).is_err())
            .map(|(label, _)| label)
            .collect();
        println!("{rule:?}: {}", caught.join(", "));
    }
}
