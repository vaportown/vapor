//! Regression scenarios, one per defect the formal model or the review found, and the
//! mutation check: every scenario passes with every rule on, and turning any one rule
//! off makes at least one scenario fail.

mod claims;
mod grants_props;
mod mailbox;
mod scenarios;

use std::collections::BTreeSet;

use crate::Config;
use crate::decisions::DecisionKind;
use crate::effects::{ChildSpec, Intent, Origin, PromptRef, Restart};
use crate::grants::{Grant, GrantSet};
use crate::ids::{ChildName, ChildRef, EffectKey, MissionId};
use crate::step::{
    Committed, HandlerOutput, Handlers, Proposed, RecordOnly, StepInput, commit, prepare,
};
use crate::tables::Tables;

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
        t.create_mission(mid(n), MissionId::root(), kept, mission_grants(), 0, config)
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
pub(crate) struct Script<F: Fn(&StepInput) -> Vec<Proposed>>(pub F);

impl<F: Fn(&StepInput) -> Vec<Proposed>> Handlers for Script<F> {
    fn handle(&self, input: &StepInput) -> HandlerOutput {
        HandlerOutput {
            effects: (self.0)(input),
            handler: "rules".to_owned(),
            ..HandlerOutput::default()
        }
    }
}

pub(crate) fn step(
    t: &mut Tables,
    m: &MissionId,
    h: &dyn Handlers,
    config: &Config,
) -> Option<Committed> {
    let p = prepare(t, m, h, config)?;
    Some(commit(t, p, &mut RecordOnly, config))
}

pub(crate) fn run(t: &mut Tables, m: &MissionId, h: &dyn Handlers, config: &Config) {
    for _ in 0..64 {
        if step(t, m, h, config).is_none() {
            return;
        }
    }
}

pub(crate) fn rule(intent: Intent) -> Proposed {
    Proposed::new(intent, Origin::Rule("r".to_owned()))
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

pub(crate) fn scenarios_act(
    t: &mut Tables,
    m: &MissionId,
    effects: Vec<Proposed>,
    config: &Config,
) {
    scenarios::act(t, m, effects, config);
}

pub(crate) fn scenarios_launch(t: &mut Tables, m: &MissionId, child: &str, config: &Config) {
    scenarios::launch(t, m, child, writing("w1"), Restart::Temporary, config).unwrap();
}

#[test]
fn every_scenario_passes_with_every_rule_on() {
    let config = Config::default();
    for (label, scenario) in scenarios::ALL {
        if let Err(e) = scenario(&config) {
            panic!("{label}: {e}");
        }
    }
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
                            !scenarios::ALL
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
        let caught: Vec<&str> = scenarios::ALL
            .iter()
            .filter(|(_, scenario)| scenario(&config).is_err())
            .map(|(label, _)| *label)
            .collect();
        println!("{rule:?}: {}", caught.join(", "));
    }
}
