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
use vapor_kernel::mailbox::{Accepted, Admission, Arrival, IssuerKind, Occurrence};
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
/// point's `nth` boundary. Between them they reach all forty.
const CRASH_RUNS: [(u64, u32); 4] = [(365, 0), (145, 0), (171, 0), (697, 0)];

/// The review's surviving mutants, each a rule a kernel variant turns off, with the
/// seed that catches it, whether that seed crashes at each point's first boundary,
/// and the invariant that names the failure.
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
    for (seed, nth) in CRASH_RUNS {
        let report = run(seed, Config::default(), Crashes::EachPoint { nth });
        assert_holds(&report);
        assert!(report.reached.contains_key("issuers_reloaded"));
        crashed.extend(report.crashed_at.iter().copied());
        for (what, n) in report.reached {
            *reached.entry(what).or_default() += n;
        }
    }
    // A rule of root's commands root, and now and then sends a command elsewhere,
    // which admission refuses with nothing written (checked as it happens).
    for what in ["root_rule_command", "root_rule_command_elsewhere"] {
        assert!(
            reached.contains_key(what),
            "the timed seeds never reach {what}"
        );
    }
    let missing: Vec<_> = crash_points().difference(&crashed).copied().collect();
    assert!(
        missing.is_empty(),
        "the timed seeds never crash at {missing:?}"
    );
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
    let admission = Admission::for_admitting_code();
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

/// What the admission seal, a later slice, must close: any crate can make the
/// admitting code's capability and with it the person's issuer. The simulation does
/// not do so to forge an entry (its checks compare every answer's path with the
/// transaction that wrote it), but nothing in the type stops it. When admission is
/// sealed this test stops compiling: it becomes a compile-fail test that calls the
/// constructor from outside, and the seal leaves a test path (built by the harness,
/// usable many times in one process) that the simulation uses on every run.
#[test]
fn kernel_admission_is_not_sealed_yet() {
    let forged = Admission::for_admitting_code().person();
    assert!(matches!(forged.kind(), IssuerKind::Person));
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
    let admission = Admission::for_admitting_code();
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

/// Every trace of a sample of seeds passes `specs/validate_trace.py`'s mission
/// checks, and a liar's trace fails them.
fn validate_traces() {
    let validator = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../specs/validate_trace.py");
    let dir = std::env::temp_dir().join(format!("vapor_kernel_sim_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("trace folder");
    let mut files = Vec::new();
    for seed in 0..200u64 {
        let report = run(seed, Config::default(), Crashes::Random(0.02));
        let file = dir.join(format!("seed{seed}.jsonl"));
        std::fs::write(&file, report.jsonl()).expect("write trace");
        files.push(file);
    }
    let liar = run(0, Config::without(Rule::RevisionChecked), Crashes::Never);
    let liar_file = dir.join("liar.jsonl");
    std::fs::write(&liar_file, liar.jsonl()).expect("write trace");
    let mover = run(3, Config::without(Rule::MoveCarriesEntries), Crashes::Never);
    let mover_file = dir.join("mover.jsonl");
    std::fs::write(&mover_file, mover.jsonl()).expect("write trace");
    let output = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg(&validator)
        .args(&files)
        .arg(&liar_file)
        .arg(&mover_file)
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
    let passed = stdout
        .lines()
        .filter(|l| l.starts_with("OK: ") && l.ends_with("against the mission actor models)"))
        .count();
    assert_eq!(passed, files.len(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stderr.contains("liar.jsonl") && stderr.contains("NoStaleWriteBack"),
        "the liar's trace passed: {stderr}"
    );
    assert!(
        stderr.contains("mover.jsonl") && stderr.contains("MoveCarriesEntries"),
        "the trace of a move that carries nothing passed: {stderr}"
    );
    let _ = Tx::ALL;
}
