// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The mission actor kernel's simulation (`vapor_sim::kernel`), part of the DST suite.
//!
//! The tests here run in the timed workspace run on a small fixed set of seeds,
//! chosen so that between them they crash at every crash point and catch every
//! named liar; both are asserted. The wide run (thousands of seeds, a crash at every
//! boundary of whole runs, every rule turned off, and the trace validator) runs only
//! in release, from `scripts/check-budgets.sh` after the timed run.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Command;

use serde_json::{Value, json};
use vapor_kernel::decisions::{Ask, Asker, Choice, Decision, DecisionKind, DecisionState, Stage};
use vapor_kernel::effects::{EffectState, Intent, Reason, Settle};
use vapor_kernel::ids::{ChildRef, EffectKey, MissionId};
use vapor_kernel::mailbox::{Accepted, Admission, Arrival, Occurrence};
use vapor_kernel::step::{
    Committed, Handler, HandlerOutput, Handlers, NoHandlers, RecordOnly, Request, StepInput,
    commit, prepare,
};
use vapor_kernel::tables::Tables;
use vapor_kernel::txs;
use vapor_sim::kernel::script::{Script, mission_grants};
use vapor_sim::kernel::{
    Config, Crashes, INVARIANTS, KernelFaults, KernelReport, Now, Rule, Tx, crash_points,
    root_grants, run_kernel_seed,
};

/// Scheduler actions per seed in the timed run.
const OPS: usize = 300;

/// The timed crash seeds: each crashes once at each crash point it passes, at the
/// point's `nth` boundary. Between them they reach all forty crash points and every
/// marker and transaction category required below.
///
/// How they are chosen, so a re-pin is mechanical: run seeds `0..SEED_SEARCH` with a
/// crash at each point's first boundary. A qualifying set satisfies the invariants
/// and reaches every required crash point, marker, and trace category. Take the
/// lowest qualifying set of this many seeds (sorted, compared seed by seed). `print_seed_search` prints that set, and the lowest seed each named liar
/// is caught on. Four seeds cannot cover the current requirements in this range.
/// Run the search by hand after a change to the generator:
/// `cargo test -p vapor-sim --release --test dst_suite print_seed_search -- --ignored --nocapture`.
const CRASH_RUNS: [(u64, u32); 5] = [(6, 0), (11, 0), (59, 0), (365, 0), (389, 0)];

/// The seeds the crash-seed search looks at.
const SEED_SEARCH: u64 = 1_500;

/// The paths the timed crash seeds must reach between them. Each names a `reached`
/// marker of the simulation.
const REQUIRED_MARKERS: [&str; 25] = [
    "answer_applied",
    "asked",
    "calendar_back",
    "calendar_forward",
    "command",
    "contended",
    "control_dropped",
    "crash",
    "exit",
    "issuers_reloaded",
    "key_stable_checked",
    "locked",
    "lost",
    "message_duplicate",
    "move_carried_entries",
    "moved",
    "observed",
    "person_answered",
    "root_rule_command",
    "root_rule_command_elsewhere",
    "sleep",
    "spawned",
    "spent",
    "stale",
    "tick",
];

/// The kinds of transaction the timed crash seeds must reach between them, read from
/// their traces by `trace_categories`. Preserve the paths reached both before and
/// after root-rule commands were restricted to root, except the obsolete admission.
const REQUIRED_CATEGORIES: [&str; 67] = [
    "admit command via Person into mission: New",
    "admit command via RootRule into mission: Refused",
    "admit command via RootRule into root: New",
    "admit command via Session into mission: New",
    "admit message via RootRule into mission: Coalesced",
    "admit message via RootRule into mission: Dropped",
    "admit message via RootRule into mission: Duplicate",
    "admit message via RootRule into mission: New",
    "admit mission.ending via Person into mission: Dropped",
    "admit mission.ending via Person into mission: New",
    "admit mission.paused via Person into mission: Dropped",
    "admit mission.paused via Person into mission: New",
    "admit mission.reopened via Person into mission: New",
    "admit mission.resumed via Person into mission: New",
    "commit Stale",
    "commit Step",
    "decision none->open/person",
    "decision none->open/rules",
    "decision open/person->answered/person by deadline",
    "decision open/person->answered/person by person",
    "decision open/person->withdrawn/person",
    "decision open/rules->answered/rules by deadline",
    "decision open/rules->answered/rules by rules",
    "decision open/rules->open/person",
    "effect DecisionAnswer none->failed",
    "effect DecisionAnswer none->ok",
    "effect MissionFinish none->failed",
    "effect MissionFinish none->ok",
    "effect MissionStart none->failed",
    "effect MissionStart none->ok",
    "effect SessionPrompt none->failed",
    "effect SessionPrompt none->planned",
    "effect SessionPrompt planned->failed",
    "effect SessionPrompt planned->started",
    "effect SessionPrompt started->failed",
    "effect SessionStart none->failed",
    "effect SessionStart none->planned",
    "effect SessionStart planned->failed",
    "effect SessionStart planned->started",
    "effect SessionStart started->failed",
    "effect SessionStart started->ok",
    "effect SessionStop none->planned",
    "effect SessionStop planned->started",
    "effect SessionStop started->failed",
    "effect SessionStop started->ok",
    "effect SessionStop started->unknown",
    "effect TimerSet none->ok",
    "effect failed \"cancelled\"",
    "effect failed \"duplicate\"",
    "effect failed \"ending\"",
    "effect failed \"moved\"",
    "effect failed \"name_taken\"",
    "effect failed \"reference\"",
    "effect failed {\"named\":\"ended\"}",
    "effect failed {\"named\":\"no_stage\"}",
    "effect failed {\"named\":\"not_started\"}",
    "effect failed {\"named\":\"notoffered\"}",
    "effect failed {\"named\":\"notopen(answered)\"}",
    "effect failed {\"named\":\"stage\"}",
    "effect planned DecisionAnswer",
    "effect planned MissionFinish",
    "effect planned MissionStart",
    "effect planned SessionPrompt",
    "effect planned SessionStart",
    "effect planned SessionStop",
    "effect planned TimerSet",
    "refused Refused(Grant)",
];

/// Each kind of transaction a trace shows: an admission by kind, path, target, and
/// outcome; a refusal by reason; a commit by outcome; an effect planned by command,
/// moved from one state to another, or failed by reason; a Decision moved from one
/// state and stage to another, with the answering stage when present.
fn trace_categories(trace: &[String]) -> BTreeSet<String> {
    fn state(v: &Value) -> String {
        match v {
            Value::Null => "none".to_owned(),
            Value::Array(a) => a.first().map_or_else(String::new, state),
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }
    let mut out = BTreeSet::new();
    for line in trace {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let outcome = |key: &str| {
            v[key]
                .as_str()
                .unwrap_or_default()
                .split('(')
                .next()
                .unwrap_or_default()
                .to_owned()
        };
        match v["tx"].as_str() {
            Some("commit") => {
                out.insert(format!("commit {}", outcome("out")));
            }
            Some("admit") => {
                let path = match &v["path"] {
                    Value::Object(o) => o.keys().next().cloned().unwrap_or_default(),
                    other => state(other),
                };
                let target = if v["m"] == "root" { "root" } else { "mission" };
                out.insert(format!(
                    "admit {} via {path} into {target}: {}",
                    state(&v["kind"]),
                    outcome("accepted")
                ));
                if outcome("accepted") == "Refused" {
                    out.insert(format!("refused {}", state(&v["accepted"])));
                }
            }
            _ => {}
        }
        if let Some(fx) = v["diff"]["fx"].as_array() {
            for f in fx {
                let cmd = state(&f["cmd"]);
                if f["from"].is_null() {
                    out.insert(format!("effect planned {cmd}"));
                }
                out.insert(format!(
                    "effect {cmd} {}->{}",
                    state(&f["from"]),
                    state(&f["to"])
                ));
                if f["to"] == "failed" {
                    out.insert(format!("effect failed {}", f["reason"]));
                }
            }
        }
        if let Some(ds) = v["diff"]["decisions"].as_array() {
            for d in ds {
                let position = |value: &Value| {
                    if value.is_null() {
                        "none".to_owned()
                    } else {
                        format!("{}/{}", state(&value[0]), state(&value[1]))
                    }
                };
                let answered_by = d["answer"][1]
                    .as_str()
                    .map(|stage| format!(" by {stage}"))
                    .unwrap_or_default();
                out.insert(format!(
                    "decision {}->{}{answered_by}",
                    position(&d["from"]),
                    position(&d["to"])
                ));
            }
        }
    }
    out
}

/// The review's surviving mutants, each a rule a kernel variant turns off, with the
/// seed that catches it, whether that seed crashes at each point's first boundary,
/// and the invariant that names the failure. A liar keeps its seed while that seed
/// catches it; when it stops, it is re-pinned to the lowest seed its own invariant
/// catches, as `print_seed_search` prints.
const LIARS: [(Rule, u64, bool, &str); 14] = [
    (Rule::ConditionalCommit, 0, false, "CommitConditional"),
    (Rule::RevisionChecked, 0, false, "CommitConditional"),
    (Rule::EntryCountChecked, 13, false, "CommitConditional"),
    (Rule::MoveRaisesSource, 262, true, "CommitConditional"),
    (Rule::MoveRaisesTarget, 8, false, "CommitConditional"),
    (Rule::DispatchRaises, 4, false, "CommitConditional"),
    (Rule::StartRaises, 8, false, "CommitConditional"),
    (Rule::SettleRaises, 0, false, "CommitConditional"),
    (Rule::TimerRaises, 2, false, "CommitConditional"),
    (Rule::AnswerRaises, 1, false, "CommitConditional"),
    (Rule::LostTimerFromAwake, 14, false, "SupervisionAwake"),
    (Rule::WindowClosesAtEdge, 155, false, "RestartBound"),
    (
        Rule::EndWaitsForChildEntries,
        2836,
        false,
        "NoPendingAfterEnd",
    ),
    (Rule::MoveChecksLiveName, 133, false, "ExitAccounted"),
];

/// Liars pinned in the wide run only, so the timed run stays as it is: the review's
/// further rules, each with the seed that catches it, the same way.
const WIDE_LIARS: [(Rule, u64, bool, &str); 12] = [
    (Rule::RestartLimit, 568, false, "RestartBound"),
    (Rule::LostNeedsObservation, 253, true, "ExitAccounted"),
    (Rule::EphemeralEnds, 29, true, "EphemeralEndsAtRest"),
    (Rule::StagesPass, 0, false, "UnansweredStagePasses"),
    (Rule::ControlFirst, 0, false, "ControlLaneFirst"),
    (
        Rule::RepeatableKeysBySequence,
        0,
        false,
        "EveryReportDelivered",
    ),
    (Rule::LeftByRouter, 3, false, "LeftWhenRouted"),
    (Rule::MoveNamesParent, 18, false, "MoveFromNamedParent"),
    (Rule::ReportSettlesStart, 398, false, "OneStartInFlight"),
    (Rule::MoveCarriesEntries, 3, false, "MoveCarriesEntries"),
    (Rule::MoveCarriesTimers, 14, false, "ChildTimersWithHolder"),
    (
        Rule::RootRulesCommandOnlyRoot,
        11,
        false,
        "RootRuleCommandsOnlyRoot",
    ),
];

/// Runs one pinned liar and checks that its invariant names the failure.
fn caught_by(rule: Rule, seed: u64, crash: bool, invariant: &str) -> Result<(), String> {
    if !INVARIANTS.contains(&invariant) {
        return Err(format!("{invariant} is not an invariant"));
    }
    let crashes = if crash {
        Crashes::EachPoint { nth: 0 }
    } else {
        Crashes::Never
    };
    match run(seed, Config::without(rule), crashes).violation {
        None => Err(format!("{rule:?} turned off: seed {seed:#x} found nothing")),
        Some(v) if v.invariant != invariant => Err(format!(
            "{rule:?} turned off: seed {seed:#x} broke {} instead: {}",
            v.invariant, v.detail
        )),
        Some(_) => Ok(()),
    }
}

fn run(seed: u64, config: Config, crashes: Crashes) -> KernelReport {
    run_kernel_seed(seed, OPS, &KernelFaults::aggressive(), config, crashes)
}

fn assert_holds(report: &KernelReport) {
    if let Some(failure) = report.failure() {
        panic!("{failure}");
    }
}

#[test]
fn kernel_crashes_at_every_point_and_recovers_from_stored_rows() {
    let mut crashed = BTreeSet::new();
    let mut reached: BTreeMap<&str, usize> = BTreeMap::new();
    let mut categories = BTreeSet::new();
    for (seed, nth) in CRASH_RUNS {
        let report = run(seed, Config::default(), Crashes::EachPoint { nth });
        assert_holds(&report);
        assert!(report.reached.contains_key("issuers_reloaded"));
        crashed.extend(report.crashed_at.iter().copied());
        for (what, n) in report.reached {
            *reached.entry(what).or_default() += n;
        }
        categories.extend(trace_categories(&report.trace));
    }
    // Among them: a rule of root's commands root, and now and then sends a command
    // elsewhere, which admission refuses with nothing written (checked as it happens).
    for what in REQUIRED_MARKERS {
        assert!(
            reached.contains_key(what),
            "the timed seeds never reach {what}"
        );
    }
    let unseen: Vec<&str> = REQUIRED_CATEGORIES
        .into_iter()
        .filter(|c| !categories.contains(*c))
        .collect();
    assert!(unseen.is_empty(), "the timed seeds never reach {unseen:?}");
    let missing: Vec<_> = crash_points().difference(&crashed).copied().collect();
    assert!(
        missing.is_empty(),
        "the timed seeds never crash at {missing:?}"
    );
}

/// Everything the timed crash seeds must reach, one string each: every crash point,
/// every required marker, and every required trace category.
fn requirements() -> Vec<String> {
    let mut all: Vec<String> = crash_points()
        .into_iter()
        .map(|p| format!("crash at {p:?}"))
        .collect();
    all.extend(REQUIRED_MARKERS.iter().map(|m| format!("reached {m}")));
    all.extend(REQUIRED_CATEGORIES.iter().map(|c| (*c).to_owned()));
    all
}

/// What one report reaches, as indices into `requirements()`.
fn reached_requirements(report: &KernelReport, all: &[String]) -> BTreeSet<usize> {
    let mut have: BTreeSet<String> = trace_categories(&report.trace);
    have.extend(report.crashed_at.iter().map(|p| format!("crash at {p:?}")));
    have.extend(report.reached.keys().map(|m| format!("reached {m}")));
    (0..all.len())
        .filter(|&i| all.get(i).is_some_and(|r| have.contains(r)))
        .collect()
}

/// Prints the lowest qualifying crash seeds (see `CRASH_RUNS`) and the lowest seed
/// each named liar is caught on by its invariant. Run by hand; it asserts nothing.
#[test]
#[ignore = "a seed search for a person to read; run by hand after a generator change"]
fn print_seed_search() {
    let all = requirements();
    let jobs: Vec<Job<Option<BTreeSet<usize>>>> = (0..SEED_SEARCH)
        .map(|seed| -> Job<Option<BTreeSet<usize>>> {
            let all = all.clone();
            Box::new(move || {
                let report = run(seed, Config::default(), Crashes::EachPoint { nth: 0 });
                if report.violation.is_some() {
                    return None;
                }
                Some(reached_requirements(&report, &all))
            })
        })
        .collect();
    let sets: Vec<Option<BTreeSet<usize>>> = parallel(jobs);
    let need: BTreeSet<usize> = (0..all.len()).collect();
    match lowest_cover(&sets, &need, CRASH_RUNS.len()) {
        Some(seeds) => println!("crash seeds: {seeds:?}"),
        None => {
            let never: Vec<&String> = need
                .iter()
                .filter(|i| !sets.iter().flatten().any(|s| s.contains(i)))
                .filter_map(|&i| all.get(i))
                .collect();
            println!(
                "no set of {} seeds reaches everything; no seed reaches {never:?}",
                CRASH_RUNS.len()
            );
        }
    }
    for rule in NAMED_LIARS {
        let pinned = LIARS.iter().chain(WIDE_LIARS.iter()).find(|l| l.0 == rule);
        let Some(&(_, seed, crash, invariant)) = pinned else {
            continue;
        };
        let lowest = (0..=seed.max(5_000)).find(|&s| caught_by(rule, s, crash, invariant).is_ok());
        println!("liar {rule:?}: pinned {seed}, lowest {lowest:?}");
    }
}

/// The lowest set of at most `size` seeds (sorted, compared seed by seed) whose
/// reached requirements together cover `need`. It branches on the needed
/// requirement the fewest seeds reach.
fn lowest_cover(
    sets: &[Option<BTreeSet<usize>>],
    need: &BTreeSet<usize>,
    size: usize,
) -> Option<Vec<u64>> {
    fn go(
        sets: &[Option<BTreeSet<usize>>],
        need: &BTreeSet<usize>,
        left: usize,
        chosen: &mut Vec<u64>,
        best: &mut Option<Vec<u64>>,
    ) {
        if need.is_empty() {
            let mut set = chosen.clone();
            set.sort_unstable();
            if best.as_ref().is_none_or(|b| set < *b) {
                *best = Some(set);
            }
            return;
        }
        if left == 0 {
            return;
        }
        let rarest = need
            .iter()
            .min_by_key(|r| sets.iter().flatten().filter(|s| s.contains(r)).count());
        let Some(rarest) = rarest else { return };
        for (seed, set) in sets.iter().enumerate() {
            let Some(set) = set else { continue };
            if !set.contains(rarest) || chosen.contains(&(seed as u64)) {
                continue;
            }
            let rest: BTreeSet<usize> = need.difference(set).copied().collect();
            chosen.push(seed as u64);
            go(sets, &rest, left - 1, chosen, best);
            chosen.pop();
        }
    }
    let mut best = None;
    go(sets, need, size, &mut Vec::new(), &mut best);
    best
}

#[test]
fn kernel_same_seed_gives_the_same_trace_byte_for_byte() {
    let (seed, nth) = CRASH_RUNS[0];
    let a = run(seed, Config::default(), Crashes::EachPoint { nth }).jsonl();
    let b = run(seed, Config::default(), Crashes::EachPoint { nth }).jsonl();
    assert!(!a.is_empty());
    assert_eq!(a, b, "seed {seed:#x} gave two different traces");
}

#[test]
fn kernel_liars_are_each_caught_by_their_invariant() {
    for (rule, seed, crash, invariant) in LIARS {
        if let Err(e) = caught_by(rule, seed, crash, invariant) {
            panic!("{e}");
        }
    }
    let named: BTreeSet<Rule> = NAMED_LIARS.into_iter().collect();
    let pinned: BTreeSet<Rule> = LIARS.iter().chain(WIDE_LIARS.iter()).map(|l| l.0).collect();
    assert_eq!(named, pinned, "every named liar has its seed");
}

/// The rules the simulation must catch when turned off.
const NAMED_LIARS: [Rule; 26] = [
    Rule::ConditionalCommit,
    Rule::RevisionChecked,
    Rule::EntryCountChecked,
    Rule::MoveRaisesSource,
    Rule::MoveRaisesTarget,
    Rule::DispatchRaises,
    Rule::StartRaises,
    Rule::SettleRaises,
    Rule::TimerRaises,
    Rule::AnswerRaises,
    Rule::LostTimerFromAwake,
    Rule::WindowClosesAtEdge,
    Rule::EndWaitsForChildEntries,
    Rule::MoveChecksLiveName,
    Rule::RestartLimit,
    Rule::LostNeedsObservation,
    Rule::EphemeralEnds,
    Rule::StagesPass,
    Rule::ControlFirst,
    Rule::RepeatableKeysBySequence,
    Rule::LeftByRouter,
    Rule::MoveNamesParent,
    Rule::ReportSettlesStart,
    Rule::MoveCarriesEntries,
    Rule::MoveCarriesTimers,
    Rule::RootRulesCommandOnlyRoot,
];

#[test]
fn kernel_step_takes_the_lock_after_three_losses() {
    // Every commit loses to another transaction until the step takes the lock.
    let report = run_kernel_seed(
        7,
        120,
        &KernelFaults::contention(),
        Config::default(),
        Crashes::Never,
    );
    assert_holds(&report);
    let stale = report.reached.get("stale").copied().unwrap_or(0);
    let locked = report.reached.get("locked").copied().unwrap_or(0);
    assert!(locked > 0, "no step took the lock");
    assert!(
        stale >= 3 * locked,
        "{stale} losses for {locked} locked steps"
    );
    // In the trace, every locked step comes after three stale commits of its mission
    // and commits.
    let mut losses: BTreeMap<String, u32> = BTreeMap::new();
    for line in &report.trace {
        let v: Value = serde_json::from_str(line).expect("trace line");
        let m = v["m"].as_str().unwrap_or_default().to_owned();
        match (v["tx"].as_str(), v["out"].as_str()) {
            (Some("commit"), Some("Stale")) => *losses.entry(m).or_default() += 1,
            (Some("commit"), _) => {
                losses.remove(&m);
            }
            (Some("locked"), Some(out)) => {
                assert_eq!(losses.remove(&m), Some(3), "{m} took the lock early");
                assert!(
                    out.starts_with("Step("),
                    "the locked step did not commit: {out}"
                );
            }
            _ => {}
        }
    }
}

const M: &str = "m_00000000000000000000000001";

fn one_mission() -> (Tables, MissionId, Config) {
    let config = Config::default();
    let mut t = Tables::new(root_grants());
    let m = MissionId::parse(M).expect("mission id");
    t.create_mission(
        m.clone(),
        MissionId::root(),
        true,
        mission_grants(Some(40)),
        0,
        &config,
    )
    .expect("created");
    (t, m, config)
}

/// A question whose `go` only the person may choose, waiting at the person stage.
fn person_only_question(t: &mut Tables, m: &MissionId) -> vapor_kernel::ids::DecisionId {
    let held = t.missions.get(m).expect("record").held.clone();
    let d = Decision::open(
        "q1",
        0,
        m.clone(),
        m.clone(),
        Asker::Mission(m.clone()),
        Ask {
            kind: DecisionKind::Question,
            about: "session/s_1".to_owned(),
            choices: vec![
                Choice::new("go", false, true),
                Choice::new("hold", true, false),
            ],
            stages: vec![Stage::Person],
            deadline: None,
            on_deadline: None,
        },
        &held,
        true,
    );
    let id = d.id.clone();
    t.decisions.insert(id.clone(), d);
    id
}

/// A handler that answers the question for the person, whatever stage it runs as.
struct Forger(Handler, vapor_kernel::ids::DecisionId);

impl Handlers for Forger {
    fn handle(&self, _: &StepInput) -> HandlerOutput {
        HandlerOutput {
            // Its state claims the person's authority; nothing reads it as such.
            state: Some(json!({"issuer": "person", "origin": "Person"})),
            effects: vec![(
                self.0.clone(),
                Request::new(Intent::DecisionAnswer {
                    decision: self.1.clone(),
                    choice: "go".to_owned(),
                }),
            )],
            note: String::new(),
            handler: "forger".to_owned(),
        }
    }
}

fn step(t: &mut Tables, m: &MissionId, handlers: &dyn Handlers, config: &Config) -> Committed {
    let now = Now {
        awake: 100,
        calendar: 100,
    };
    let p = prepare(t, m, handlers, now, config).expect("an entry waits");
    commit(t, p, &mut RecordOnly, now, config)
}

fn command(
    m: &MissionId,
    issuer: vapor_kernel::mailbox::Issuer,
    id: &vapor_kernel::ids::DecisionId,
    n: u32,
) -> Arrival {
    Arrival {
        mission: m.clone(),
        issuer,
        occurrence: Occurrence::Command {
            request: format!("cmd{n}"),
        },
        subject: m.address(),
        body: json!({
            "intent": Intent::DecisionAnswer { decision: id.clone(), choice: "go".to_owned() },
            "issuer": "person",
            "origin": "Person",
        }),
        at: 100,
        coalesce_state: false,
        hold: None,
    }
}

#[test]
fn kernel_admission_fixes_the_issuer_and_only_the_person_answers_for_the_person() {
    let (mut t, m, config) = one_mission();
    let id = person_only_question(&mut t, &m);
    let admission = Admission::for_simulation();
    let session = ChildRef::minted_session(
        &m,
        EffectKey {
            claim: 1,
            step: 1,
            index: 0,
        },
    );
    // The mission's own start entry first.
    assert!(matches!(
        step(&mut t, &m, &NoHandlers, &config),
        Committed::Step(_)
    ));

    // A rule, a program, and a manager each try to choose it through a step.
    for (n, stage) in [
        Handler::Rule("r".to_owned()),
        Handler::Program,
        Handler::Manager,
    ]
    .into_iter()
    .enumerate()
    {
        t.accept(
            Arrival {
                mission: m.clone(),
                issuer: admission.root_rule("sim"),
                occurrence: Occurrence::Message {
                    firing: format!("f{n}"),
                },
                subject: m.address(),
                body: json!({"issuer": "person"}),
                at: 100,
                coalesce_state: false,
                hold: None,
            },
            &config,
        );
        let forger = Forger(stage.clone(), id.clone());
        assert!(matches!(
            step(&mut t, &m, &forger, &config),
            Committed::Step(_)
        ));
        assert_eq!(
            t.decisions[&id].state,
            DecisionState::Open,
            "{stage:?} answered for the person"
        );
    }
    // A session sends the person's answer as a command, whose content claims the
    // person; the issuer the entry was admitted with decides.
    t.accept(command(&m, admission.session(session), &id, 0), &config);
    assert!(matches!(
        step(&mut t, &m, &Script, &config),
        Committed::Step(_)
    ));
    assert_eq!(
        t.decisions[&id].state,
        DecisionState::Open,
        "a command entry answered for the person"
    );
    // A rule of root's sending it into this mission is refused at admission, and
    // nothing is written.
    let before = t.clone();
    assert_eq!(
        t.accept(command(&m, admission.root_rule("sim"), &id, 1), &config),
        Accepted::Refused(Reason::Grant),
        "a root rule's command into another mission is refused at admission"
    );
    assert!(t == before, "the refused command wrote something");
    // The same command from the person's own path answers it.
    t.accept(command(&m, admission.person(), &id, 9), &config);
    assert!(matches!(
        step(&mut t, &m, &Script, &config),
        Committed::Step(_)
    ));
    assert_eq!(t.decisions[&id].state, DecisionState::Answered);
    let answer = t.decisions[&id].answer.clone().expect("answer");
    assert_eq!(
        (answer.choice.as_str(), answer.stage),
        ("go", Stage::Person)
    );
}

/// Depth 128 is serde_json's parse limit: the agent's text is parsed with it.
fn nested(depth: usize) -> String {
    format!("{}0{}", "[".repeat(depth), "]".repeat(depth))
}

#[test]
fn kernel_deep_and_oversized_json_is_refused_not_a_crash() {
    // One level past the parser's limit is refused, not a stack overflow.
    let refused = serde_json::from_str::<Value>(&nested(129)).expect_err("past the limit");
    assert!(refused.to_string().contains("recursion limit"), "{refused}");
    let deep: Value = serde_json::from_str(&nested(127)).expect("within the limit");
    let wide = Value::String("x".repeat(1 << 20));

    let (mut t, m, config) = one_mission();
    let admission = Admission::for_simulation();
    for (n, body) in [
        deep.clone(),
        wide.clone(),
        json!({"intent": deep.clone()}),
        json!({"do": deep.clone()}),
    ]
    .into_iter()
    .enumerate()
    {
        // A message and a command entry, each stepped through the rules.
        for occurrence in [
            Occurrence::Message {
                firing: format!("f{n}"),
            },
            Occurrence::Command {
                request: format!("c{n}"),
            },
        ] {
            // A message comes from a global rule; a command from the person.
            let issuer = match occurrence {
                Occurrence::Message { .. } => admission.root_rule("sim"),
                _ => admission.person(),
            };
            let malformed = matches!(occurrence, Occurrence::Command { .. });
            let accepted = t.accept(
                Arrival {
                    mission: m.clone(),
                    issuer,
                    occurrence,
                    subject: m.address(),
                    body: body.clone(),
                    at: 100,
                    coalesce_state: false,
                    hold: None,
                },
                &config,
            );
            if malformed {
                // No body here holds an intent that parses: admission refuses it.
                assert_eq!(accepted, Accepted::Refused(Reason::Invalid));
                continue;
            }
            assert!(matches!(
                step(&mut t, &m, &Script, &config),
                Committed::Step(_)
            ));
        }
    }
    // A command whose intent does not parse is refused at admission: no effect row
    // runs it.
    assert!(
        t.effects
            .values()
            .all(|fx| fx.state != EffectState::Started),
        "a malformed command started an effect"
    );
    // An executor's result of any shape is stored as given.
    let rows: Vec<EffectKey> = t.effects.keys().map(|(_, k)| *k).collect();
    for key in rows {
        let _ = txs::start(&mut t, &m, key, Now::default(), &config);
        let _ = txs::settle(
            &mut t,
            &m,
            key,
            Settle::Ok(deep.clone()),
            Now::default(),
            &config,
        );
    }
    assert!(serde_json::to_string(&t.effects.values().collect::<Vec<_>>()).is_ok());
}

type Job<T> = Box<dyn FnOnce() -> T + Send>;
/// The seed that caught a liar, and the invariant it broke.
type Caught = Option<(u64, &'static str)>;

/// Runs `jobs` on every available CPU and returns the results in order.
fn parallel<T: Send>(jobs: Vec<Job<T>>) -> Vec<T> {
    let workers = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
    let queue = std::sync::Mutex::new(jobs.into_iter().enumerate().collect::<Vec<_>>());
    let done = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let job = queue.lock().expect("queue").pop();
                    let Some((i, job)) = job else { break };
                    let out = job();
                    done.lock().expect("results").push((i, out));
                }
            });
        }
    });
    let mut done = done.into_inner().expect("results");
    done.sort_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, out)| out).collect()
}

/// The wide run: in the timed (debug) build only a short version, so the test
/// exists in both and its release form runs from `scripts/check-budgets.sh`.
#[test]
fn kernel_wide_run() {
    let wide = !cfg!(debug_assertions);
    let seeds: u64 = if wide { 2_000 } else { 2 };
    let mut jobs: Vec<Job<Option<String>>> = Vec::new();
    for seed in 0..seeds {
        jobs.push(Box::new(move || {
            let crashes = if seed % 2 == 0 {
                Crashes::Random(0.02)
            } else {
                Crashes::EachPoint {
                    nth: (seed % 5) as u32,
                }
            };
            run(seed, Config::default(), crashes).failure()
        }));
    }
    if wide {
        // A crash at every boundary of whole runs.
        for seed in 0..3 {
            let boundaries = run(seed, Config::default(), Crashes::Never).boundaries;
            for at in 1..=boundaries {
                jobs.push(Box::new(move || {
                    run(seed, Config::default(), Crashes::At(at)).failure()
                }));
            }
        }
    }
    let failures: Vec<String> = parallel(jobs).into_iter().flatten().collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    if !wide {
        return;
    }
    // Every named liar at its pinned seed; every other rule turned off is reported.
    let mut jobs: Vec<Job<Result<(), String>>> = Vec::new();
    for (rule, seed, crash, invariant) in LIARS.into_iter().chain(WIDE_LIARS) {
        jobs.push(Box::new(move || caught_by(rule, seed, crash, invariant)));
    }
    let failures: Vec<String> = parallel(jobs).into_iter().filter_map(Result::err).collect();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let mut jobs: Vec<Job<(Rule, Caught)>> = Vec::new();
    for rule in Rule::ALL {
        if NAMED_LIARS.contains(&rule) {
            continue;
        }
        jobs.push(Box::new(move || {
            let caught = (0..300).find_map(|seed| {
                [Crashes::Never, Crashes::EachPoint { nth: 0 }]
                    .into_iter()
                    .find_map(|c| run(seed, Config::without(rule), c).violation)
                    .map(|v| (seed, v.invariant))
            });
            (rule, caught)
        }));
    }
    for (rule, caught) in parallel(jobs) {
        println!("kernel simulation, {rule:?} turned off: {caught:?}");
    }
    validate_traces();
}

/// Alter the emitted observation alone. A stale commit's two numbers agree
/// with one another, and a carried entry keeps its original sequence number.
fn change_projection(tx: &str, step: &mut Value) -> Option<&'static str> {
    let out = step["out"].as_str()?;
    match tx {
        "commit" | "locked" if out.starts_with("Step(") => {
            let wrong = step["prepared_rev"].as_u64()? + 1;
            step["prepared_rev"] = json!(wrong);
            if tx == "commit" {
                step["rev_at_commit"] = json!(wrong);
            }
            Some("NoStaleWriteBack")
        }
        "move" if out.starts_with("Ok(") => {
            let key = step["carried"][0]["key"].as_str()?;
            step["carried"][0]["key"] = json!(format!("{key}/changed"));
            Some("MoveCarriesEntries")
        }
        _ => None,
    }
}

/// Validate the sample, two faulty executions, and changed prefixes with
/// and without the transaction's outcome.
fn validate_traces() {
    let validator = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../specs/validate_trace.py");
    let dir = std::env::temp_dir().join(format!("vapor_kernel_sim_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("trace folder");
    let mut files = Vec::new();
    let mut missing = BTreeSet::from(["commit", "locked", "move"]);
    let mut broken = Vec::new();
    for seed in 0..200u64 {
        let report = run(seed, Config::default(), Crashes::Random(0.02));
        let file = dir.join(format!("seed{seed}.jsonl"));
        assert!(
            report.trace.len() > 1,
            "seed {seed} emitted no transactions"
        );
        std::fs::write(&file, report.jsonl()).expect("write trace");
        // The producer counts the header. The validator counts only steps.
        files.push((file, report.trace.len() - 1));
        if seed == 0 {
            let file = dir.join("header-only.jsonl");
            std::fs::write(&file, &report.trace[0]).expect("write header");
            broken.push((file, "step 1: invariant TraceComplete violated".into()));
        }
        for (i, line) in report.trace.iter().enumerate() {
            if missing.is_empty() {
                break;
            }
            let mut step: Value = serde_json::from_str(line).expect("trace step");
            let Some(tx) = step["tx"]
                .as_str()
                .and_then(|key| missing.get(key).copied())
            else {
                continue;
            };
            let Some(invariant) = change_projection(tx, &mut step) else {
                continue;
            };
            missing.remove(tx);
            let file = dir.join(format!("changed-{tx}-seed{seed}.jsonl"));
            let prefix = report.trace[..i].join("\n");
            std::fs::write(&file, format!("{prefix}\n{step}\n")).expect("write changed prefix");
            broken.push((file, format!("step {i}: invariant {invariant} violated")));
            let file = dir.join(format!("missing-out-{tx}-seed{seed}.jsonl"));
            step.as_object_mut()
                .expect("transaction")
                .remove("out")
                .expect("outcome");
            std::fs::write(&file, format!("{prefix}\n{step}\n")).expect("write missing outcome");
            broken.push((file, format!("step {i}: invariant TypeOK violated")));
        }
    }
    assert!(missing.is_empty(), "no trace to mutate for {missing:?}");
    let liar = run(0, Config::without(Rule::RevisionChecked), Crashes::Never);
    let liar_file = dir.join("liar.jsonl");
    std::fs::write(&liar_file, liar.jsonl()).expect("write trace");
    broken.push((liar_file, "invariant NoStaleWriteBack violated".into()));
    let mover = run(3, Config::without(Rule::MoveCarriesEntries), Crashes::Never);
    let mover_file = dir.join("mover.jsonl");
    std::fs::write(&mover_file, mover.jsonl()).expect("write trace");
    broken.push((mover_file, "invariant MoveCarriesEntries violated".into()));
    let output = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg(&validator)
        .args(files.iter().map(|(path, _)| path))
        .args(broken.iter().map(|(path, _)| path))
        .output()
        .expect("python3 runs the validator");
    let _ = std::fs::remove_dir_all(&dir);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    let mut passed = stdout.lines();
    for (path, steps) in &files {
        let expected = format!(
            "OK: {} ({steps} steps validated against the mission actor models)",
            path.display()
        );
        assert_eq!(passed.next(), Some(expected.as_str()), "stderr: {stderr}");
    }
    assert_eq!(passed.next(), None, "unexpected trace result");
    for (path, diagnostic) in broken {
        let file = path.display().to_string();
        assert!(
            stderr
                .lines()
                .any(|line| line.contains(&file) && line.contains(&diagnostic)),
            "expected {diagnostic} for {file}: {stderr}"
        );
    }
    let _ = Tx::ALL;
}
