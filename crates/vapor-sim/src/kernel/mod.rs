// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Seeded simulation of the mission actor kernel (`vapor-kernel`).
//!
//! The run drives the kernel's real transactions over a store model (the kernel's
//! tables plus the rows a later store slice adds: the executor's request queue, the
//! issuer column, fuel, and a per-mission lock) on two virtual clocks. A seeded
//! scheduler interleaves every transaction with every other, an executor fails,
//! hangs, answers twice, answers for a key it does not hold, or cannot tell, and the
//! daemon crashes at transaction boundaries: a crash drops everything in memory and
//! recovery reads the stored rows only. After every transaction the invariants in
//! [`checks`] run over the whole store and the outside world.
//!
//! Each transaction appends one JSON line to the run's trace; the same seed gives the
//! same trace byte for byte. `specs/validate_trace.py` checks the trace against the
//! mission actor's models, action by action.

mod checks;
pub mod script;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::Serialize;
use serde_json::{Value, json};
use vapor_kernel::decisions::{Ask, Asker, Choice, Decision, DecisionKind, DecisionState, Stage};
use vapor_kernel::effects::{
    Class, Command, EffectState, Intent, Judgement, Outcome, Probe, PromptRef, Settle, after_fence,
    judge,
};
use vapor_kernel::ids::{ChildName, ChildRef, EffectKey, MissionId};
use vapor_kernel::mailbox::{
    Admission, Arrival, Control, DecisionEvent, EntryState, Issuer, Lane, Occurrence,
};
use vapor_kernel::step::{Committed, Prepared, RecordOnly, commit, prepare};
use vapor_kernel::tables::{ChildKind, ChildStatus, LogKind, Status, Tables};
use vapor_kernel::txs::{self, Reconciled, Report};
pub use vapor_kernel::{Config, Now, Rule};

pub use checks::{INVARIANTS, ReadSet, root_grants};
use script::{Script, mission_grants};

/// A transaction (or, for `Spawn`, the executor's call to the outside), whose two
/// boundaries a crash can strike.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tx {
    /// An arrival admitted into a mailbox (a message, a command, or a control entry).
    Admit,
    /// One router transaction.
    Route,
    /// A step's commit.
    Commit,
    /// A step prepared and committed under the mission's lock, after three losses.
    Locked,
    /// The executor writes a planned row `started`, with its request.
    Start,
    /// The executor creates a session record outside: not a store write.
    Spawn,
    /// A wrapper takes a queued request.
    Claim,
    /// A wrapper carries out a request it took and writes its result.
    Perform,
    /// The executor's answer, written with its entry.
    Reply,
    /// An observation after a deadline or at recovery, with the fence when needed.
    Observe,
    /// The executor's session record for a start.
    Dispatch,
    /// A wrapper's report, appended to the log.
    Report,
    /// Reconciliation of one child against the outside.
    Reconcile,
    /// A session moved between missions.
    Move,
    /// The person's answer.
    Answer,
    /// A question about a session, as the Decision slice will write it.
    Ask,
    /// Due timers become entries.
    Timers,
    /// Due Decision deadlines take their default.
    Deadlines,
    /// Fuel spent by a session.
    Spend,
    /// Rows written for a mission by an import (raises its revision).
    Import,
}

impl Tx {
    pub const ALL: [Tx; 20] = [
        Tx::Admit,
        Tx::Route,
        Tx::Commit,
        Tx::Locked,
        Tx::Start,
        Tx::Spawn,
        Tx::Claim,
        Tx::Perform,
        Tx::Reply,
        Tx::Observe,
        Tx::Dispatch,
        Tx::Report,
        Tx::Reconcile,
        Tx::Move,
        Tx::Answer,
        Tx::Ask,
        Tx::Timers,
        Tx::Deadlines,
        Tx::Spend,
        Tx::Import,
    ];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Tx::Admit => "admit",
            Tx::Route => "route",
            Tx::Commit => "commit",
            Tx::Locked => "locked",
            Tx::Start => "start",
            Tx::Spawn => "spawn",
            Tx::Claim => "claim",
            Tx::Perform => "perform",
            Tx::Reply => "reply",
            Tx::Observe => "observe",
            Tx::Dispatch => "dispatch",
            Tx::Report => "report",
            Tx::Reconcile => "reconcile",
            Tx::Move => "move",
            Tx::Answer => "answer",
            Tx::Ask => "ask",
            Tx::Timers => "timers",
            Tx::Deadlines => "deadlines",
            Tx::Spend => "spend",
            Tx::Import => "import",
        }
    }
}

/// Which side of a transaction a crash strikes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    Before,
    After,
}

/// Every crash point: both sides of every transaction.
#[must_use]
pub fn crash_points() -> BTreeSet<(Tx, When)> {
    Tx::ALL
        .iter()
        .flat_map(|t| [(*t, When::Before), (*t, When::After)])
        .collect()
}

/// Where the daemon crashes.
#[derive(Debug, Clone, PartialEq)]
pub enum Crashes {
    Never,
    /// Once at each crash point: at the point's `nth` boundary, counted from 0. A
    /// point the run passes fewer times does not crash.
    EachPoint {
        nth: u32,
    },
    /// At this boundary, counted from the start of the run.
    At(usize),
    /// At each boundary with this probability.
    Random(f64),
}

/// How often each fault strikes.
#[derive(Debug, Clone, PartialEq)]
pub struct KernelFaults {
    /// The executor's call fails in a way the command names.
    pub exec_fail: f64,
    /// The executor's call hangs past its deadline.
    pub exec_hang: f64,
    /// The executor answers twice.
    pub exec_twice: f64,
    /// The executor answers for a key it does not hold, then nothing.
    pub exec_wrong_key: f64,
    /// The executor cannot tell whether it happened.
    pub exec_unknown: f64,
    /// Another transaction raises the mission's revision between prepare and commit.
    pub contend: f64,
    /// A wrapper loses its connection.
    pub lose: f64,
}

impl KernelFaults {
    #[must_use]
    pub fn aggressive() -> Self {
        Self {
            exec_fail: 0.10,
            exec_hang: 0.08,
            exec_twice: 0.08,
            exec_wrong_key: 0.05,
            exec_unknown: 0.12,
            contend: 0.15,
            lose: 0.04,
        }
    }

    #[must_use]
    pub fn none() -> Self {
        Self {
            exec_fail: 0.0,
            exec_hang: 0.0,
            exec_twice: 0.0,
            exec_wrong_key: 0.0,
            exec_unknown: 0.0,
            contend: 0.0,
            lose: 0.0,
        }
    }

    /// Every step loses its commit to another transaction until it takes the lock.
    #[must_use]
    pub fn contention() -> Self {
        Self {
            contend: 1.0,
            ..Self::none()
        }
    }
}

/// The first invariant a run broke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    pub invariant: &'static str,
    pub detail: String,
    /// The transaction after which it was found: the trace's first `at + 1` lines are
    /// the shortest prefix of this seed's run that fails.
    pub at: usize,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} after transaction {}: {}",
            self.invariant, self.at, self.detail
        )
    }
}

/// What one seeded run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelReport {
    pub seed: u64,
    pub transactions: usize,
    pub boundaries: usize,
    /// One JSON object per transaction.
    pub trace: Vec<String>,
    pub violation: Option<Violation>,
    pub crashed_at: BTreeSet<(Tx, When)>,
    /// Every boundary the run passed, in order: `Crashes::At(i + 1)` crashes at the
    /// `i`th.
    pub points: Vec<(Tx, When)>,
    /// How often each path the invariants guard was reached.
    pub reached: BTreeMap<&'static str, usize>,
}

impl KernelReport {
    /// The trace as JSONL.
    #[must_use]
    pub fn jsonl(&self) -> String {
        let mut out = String::new();
        for line in &self.trace {
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    /// The seed and the shortest failing prefix, for a failure message.
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        let v = self.violation.as_ref()?;
        let from = v.at.saturating_sub(12);
        let tail: Vec<&str> = self
            .trace
            .iter()
            .take(v.at + 1)
            .skip(from)
            .map(String::as_str)
            .collect();
        Some(format!(
            "seed {:#x}: {v}\nthe shortest failing prefix is the first {} transactions; its last ones:\n{}",
            self.seed,
            v.at + 1,
            tail.join("\n")
        ))
    }
}

/// How an entry arrived, as the store keeps it beside the entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) enum Path {
    Person,
    Session(ChildRef),
    RootRule(String),
}

impl Path {
    fn issuer(&self, admission: &Admission) -> Issuer {
        match self {
            Path::Person => admission.person(),
            Path::Session(s) => admission.session(s.clone()),
            Path::RootRule(r) => admission.root_rule(r),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReqState {
    Done { ok: bool },
    Cancelled,
    Claimed,
    Queued,
}

/// A request row the executor writes with `started` and a wrapper takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Request {
    pub(crate) mission: MissionId,
    pub(crate) command: Command,
    pub(crate) state: ReqState,
    pub(crate) key: EffectKey,
    pub(crate) session: Option<ChildRef>,
}

/// What a crash leaves: the kernel's tables and the rows a store slice adds.
#[derive(Debug, Clone)]
pub(crate) struct Store {
    pub(crate) t: Tables,
    pub(crate) requests: BTreeMap<String, Request>,
    /// The issuer column: how each admitted entry arrived.
    pub(crate) paths: BTreeMap<u64, Path>,
    /// Fuel each kept mission was given, and what its sessions spent.
    pub(crate) fuel: BTreeMap<MissionId, (u64, u64)>,
    pub(crate) lock: Option<MissionId>,
}

/// A session process outside the daemon. It outlives a crash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Proc {
    pub(crate) generation: u32,
    pub(crate) lineage: u64,
    pub(crate) alive: bool,
    pub(crate) exit: Option<Outcome>,
    pub(crate) started_reported: bool,
    pub(crate) connected: bool,
    pub(crate) exit_reported: bool,
}

/// Everything outside the daemon: processes, and how often each effect's address
/// was carried out.
#[derive(Debug, Clone, Default)]
pub(crate) struct World {
    pub(crate) procs: BTreeMap<ChildRef, Proc>,
    pub(crate) performed: BTreeMap<String, u32>,
    next_lineage: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Behaviour {
    Hang,
    WrongKey,
    Normal,
    Twice,
    Unknown,
    Fail,
}

#[derive(Debug, Clone)]
struct Call {
    behaviour: Behaviour,
    /// Awake seconds after which the executor gives up and observes.
    deadline: u64,
}

struct PreparedStep {
    p: Prepared,
    read: ReadSet,
}

/// The daemon's memory. A crash drops all of it.
#[derive(Default)]
struct Daemon {
    prepared: BTreeMap<MissionId, PreparedStep>,
    calls: BTreeMap<(MissionId, EffectKey), Call>,
    losses: BTreeMap<MissionId, u32>,
}

/// What the harness remembers about a step lost in a crash, to check that the step
/// prepared again from the same rows has the same keys. The daemon never reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ghost {
    digests: Vec<String>,
    entry: u64,
    keys: Vec<EffectKey>,
    revision: u64,
}

/// The re-prepare bound: after this many stale commits, a step takes the mission's
/// lock and prepares and commits with nothing between.
pub const LOSSES_BEFORE_LOCK: u32 = 3;
/// Awake seconds the executor waits for an answer before it observes.
pub const CALL_DEADLINE_SECS: u64 = 900;
/// The simulated missions under root.
pub const TOP_MISSIONS: u32 = 3;
/// Fuel a kept mission starts with.
pub const FUEL: u64 = 40;

const NAMES: [&str; 3] = ["a", "b", "c"];
/// One in this many of a root rule's commands goes into a mission other than root on
/// purpose, so the run keeps exercising admission's refusal.
pub const ILLEGAL_ROOT_COMMAND: u32 = 8;

fn mid(n: u32) -> MissionId {
    MissionId::parse(&format!("m_{n:026}")).unwrap_or_else(|_| MissionId::root())
}

struct Sim {
    rng: ChaCha8Rng,
    faults: KernelFaults,
    config: Config,
    admission: Admission,
    now: Now,
    store: Store,
    world: World,
    daemon: Daemon,
    ghosts: BTreeMap<MissionId, Ghost>,
    checks: checks::Seen,
    trace: Vec<String>,
    transactions: usize,
    boundaries: usize,
    crashes: Crashes,
    crashed_at: BTreeSet<(Tx, When)>,
    points: Vec<(Tx, When)>,
    seen_points: BTreeMap<(Tx, When), u32>,
    snapshot: Option<checks::Snapshot>,
    crash_count: usize,
    recovering: bool,
    violation: Option<Violation>,
    reached: BTreeMap<&'static str, usize>,
    /// Decisions the person answered, by the person's own route.
    person_answers: BTreeSet<vapor_kernel::ids::DecisionId>,
    /// Each moved session's latest move: the old mission, the name it had there, the
    /// move's log sequence, and the first mailbox sequence after the move.
    pub(crate) moved: BTreeMap<ChildRef, (MissionId, ChildName, u64, u64)>,
}

/// A waiting entry as a move sees it: sequence, key, log sequence, and state.
type Waiting = (u64, String, Option<u64>, EntryState);

/// Whether the log holds an event of `child` the router has not passed.
fn unrouted_of(t: &Tables, child: &ChildRef) -> bool {
    t.log
        .iter()
        .skip(usize::try_from(t.cursor).unwrap_or(usize::MAX))
        .any(|e| e.session.as_ref() == Some(child))
}

/// Runs one seed for `ops` scheduler actions, then brings everything to rest and
/// checks what must hold at rest.
#[must_use]
pub fn run_kernel_seed(
    seed: u64,
    ops: usize,
    faults: &KernelFaults,
    config: Config,
    crashes: Crashes,
) -> KernelReport {
    let mut sim = Sim::new(seed, faults.clone(), config, crashes);
    for _ in 0..ops {
        if sim.violation.is_some() {
            break;
        }
        sim.act();
    }
    if sim.violation.is_none() {
        sim.rest();
    }
    if sim.violation.is_none() {
        sim.check_at_rest();
    }
    KernelReport {
        seed,
        transactions: sim.transactions,
        boundaries: sim.boundaries,
        trace: sim.trace,
        violation: sim.violation,
        crashed_at: sim.crashed_at,
        points: sim.points,
        reached: sim.reached,
    }
}

impl Sim {
    fn new(seed: u64, faults: KernelFaults, config: Config, crashes: Crashes) -> Self {
        let mut rng = ChaCha8Rng::seed_from_u64(seed);
        let mut t = Tables::new(checks::root_grants());
        let start = Now {
            awake: 10_000,
            calendar: 1_700_000_000,
        };
        let mut fuel = BTreeMap::new();
        for n in 1..=TOP_MISSIONS {
            let kept = rng.random_bool(0.7);
            let budget = kept.then_some(FUEL);
            let _ = t.create_mission(
                mid(n),
                MissionId::root(),
                kept,
                mission_grants(budget),
                start.calendar,
                &config,
            );
            if kept {
                fuel.insert(mid(n), (FUEL, 0));
            }
        }
        let mut sim = Self {
            rng,
            faults,
            config,
            admission: Admission::for_admitting_code(),
            now: start,
            store: Store {
                t,
                requests: BTreeMap::new(),
                paths: BTreeMap::new(),
                fuel,
                lock: None,
            },
            world: World::default(),
            daemon: Daemon::default(),
            ghosts: BTreeMap::new(),
            checks: checks::Seen::default(),
            trace: Vec::new(),
            transactions: 0,
            boundaries: 0,
            crashes,
            crashed_at: BTreeSet::new(),
            points: Vec::new(),
            seen_points: BTreeMap::new(),
            snapshot: None,
            crash_count: 0,
            recovering: false,
            violation: None,
            reached: BTreeMap::new(),
            person_answers: BTreeSet::new(),
            moved: BTreeMap::new(),
        };
        sim.checks.observe_timers(&sim.store.t, sim.now);
        let missions: Vec<Value> = sim
            .store
            .t
            .missions
            .values()
            .map(|r| json!({"m": r.id.as_str(), "rev": r.revision, "status": r.status, "kept": r.kept}))
            .collect();
        let off = sim.config.off().map(|r| format!("{r:?}"));
        sim.trace_line(
            json!({"trace": "mission-actor", "seed": seed, "rule_off": off,
            "missions": missions, "now": [sim.now.awake, sim.now.calendar]}),
        );
        sim
    }

    fn reach(&mut self, what: &'static str) {
        *self.reached.entry(what).or_default() += 1;
    }

    fn pick<T: Clone>(&mut self, items: &[T]) -> Option<T> {
        if items.is_empty() {
            None
        } else {
            let i = self.rng.random_range(0..items.len());
            items.get(i).cloned()
        }
    }

    fn missions(&self) -> Vec<MissionId> {
        self.store
            .t
            .missions
            .keys()
            .filter(|m| !m.is_root())
            .cloned()
            .collect()
    }

    // ---- crashes ----------------------------------------------------------------

    /// Counts a boundary and says whether the daemon crashes at it.
    fn strikes(&mut self, tx: Tx, when: When) -> bool {
        self.boundaries += 1;
        self.points.push((tx, when));
        if self.violation.is_some() || self.recovering || self.crash_count >= 64 {
            return false;
        }
        let hit = match &self.crashes {
            Crashes::Never => false,
            Crashes::EachPoint { nth } => {
                let nth = *nth;
                let seen = self.seen_points.entry((tx, when)).or_insert(0);
                *seen += 1;
                !self.crashed_at.contains(&(tx, when)) && *seen > nth
            }
            Crashes::At(b) => *b == self.boundaries,
            Crashes::Random(p) => {
                let p = *p;
                self.rng.random_bool(p)
            }
        };
        if hit {
            self.crash(tx, when);
        }
        hit
    }

    /// The daemon stops: its memory is gone. It starts again from the stored rows.
    fn crash(&mut self, tx: Tx, when: When) {
        self.crashed_at.insert((tx, when));
        self.crash_count += 1;
        self.reach("crash");
        for (m, step) in &self.daemon.prepared {
            self.ghosts.insert(
                m.clone(),
                Ghost {
                    entry: step.read.entry_seq(),
                    revision: step.read.revision(),
                    keys: step.p.keys(),
                    digests: step.p.digests().to_vec(),
                },
            );
        }
        self.daemon = Daemon::default();
        self.store.lock = None;
        self.trace_line(json!({
            "tx": "crash", "model": "MissionActorStep", "action": "Crash",
            "point": [tx.name(), when], "now": [self.now.awake, self.now.calendar],
        }));
        self.recover();
    }

    /// Recovery reads the stored rows only: it rebuilds each entry's issuer from its
    /// stored arrival path, observes every `started` row, and reconciles every live
    /// session child with the outside.
    fn recover(&mut self) {
        self.recovering = true;
        self.trace_line(json!({
            "tx": "restart", "model": "MissionActorStep", "action": "Restart",
            "started": self.started_rows().len(),
        }));
        let rebuilt: Vec<(u64, Issuer)> = self
            .store
            .paths
            .iter()
            .map(|(seq, path)| (*seq, path.issuer(&self.admission)))
            .collect();
        for (seq, issuer) in rebuilt {
            let stored = self.store.t.mailbox.get(&seq).map(|e| e.issuer.clone());
            if stored.is_some_and(|s| s != issuer) {
                self.fail(
                    "IssuerFromArrival",
                    format!("entry {seq}'s issuer differs from its stored path"),
                );
            }
            if let Some(e) = self.store.t.mailbox.get_mut(&seq) {
                e.issuer = issuer;
            }
        }
        self.reach("issuers_reloaded");
        for (m, key) in self.started_rows() {
            self.observe(&m, key);
        }
        let rows: Vec<(MissionId, vapor_kernel::ids::ChildName)> = self
            .store
            .t
            .children
            .values()
            .filter(|r| r.kind == ChildKind::Session && r.status.live())
            .map(|r| (r.mission.clone(), r.name.clone()))
            .collect();
        for (m, name) in rows {
            self.reconcile_one(&m, &name);
        }
        self.recovering = false;
        let left = self.started_rows();
        if !left.is_empty() {
            self.fail(
                "RecoveryComplete",
                format!("{} started rows left unobserved after recovery", left.len()),
            );
        }
    }

    fn started_rows(&self) -> Vec<(MissionId, EffectKey)> {
        self.store
            .t
            .effects
            .values()
            .filter(|r| r.state == EffectState::Started)
            .map(|r| (r.mission.clone(), r.key))
            .collect()
    }

    // ---- the transaction wrapper -------------------------------------------------

    /// Runs one transaction with a crash point on each side, appends its trace line,
    /// and checks every invariant. Returns `None` when a crash struck before it.
    fn tx<T>(
        &mut self,
        tx: Tx,
        event: Value,
        f: impl FnOnce(&mut Self) -> (T, Value),
    ) -> Option<T> {
        if self.strikes(tx, When::Before) {
            return None;
        }
        // Only transactions change what a snapshot holds, so the last one's is current.
        let before = self
            .snapshot
            .take()
            .unwrap_or_else(|| checks::Snapshot::of(&self.store, &self.world));
        let (out, extra) = f(self);
        self.transactions += 1;
        let after = checks::Snapshot::of(&self.store, &self.world);
        let mut line = event;
        if let (Value::Object(map), Value::Object(more)) = (&mut line, extra) {
            map.insert("tx".to_owned(), json!(tx.name()));
            map.extend(more);
            map.insert("now".to_owned(), json!([self.now.awake, self.now.calendar]));
            map.insert("diff".to_owned(), before.diff(&after));
        }
        self.trace_line(line);
        if self.violation.is_none() {
            let found = checks::after_tx(self, tx, &before, &after);
            if let Err((invariant, detail)) = found {
                self.fail(invariant, detail);
            }
        }
        self.snapshot = Some(after);
        self.strikes(tx, When::After);
        Some(out)
    }

    fn trace_line(&mut self, mut line: Value) {
        if let Value::Object(map) = &mut line {
            map.insert("n".to_owned(), json!(self.trace.len()));
        }
        self.trace.push(line.to_string());
    }

    fn fail(&mut self, invariant: &'static str, detail: String) {
        if self.violation.is_none() {
            self.violation = Some(Violation {
                invariant,
                detail,
                at: self.trace.len().saturating_sub(1),
            });
        }
    }

    // ---- the scheduler ---------------------------------------------------------------

    fn act(&mut self) {
        type Action = fn(&mut Sim);
        const ACTIONS: [(u32, Action); 26] = [
            (10, Sim::admit_message),
            (2, Sim::admit_command),
            (2, Sim::admit_control),
            (10, Sim::route),
            (8, Sim::prepare_one),
            (12, Sim::commit_one),
            (7, Sim::start_one),
            (5, Sim::spawn_one),
            (6, Sim::claim_one),
            (6, Sim::perform_one),
            (6, Sim::reply_one),
            (2, Sim::watchdog),
            (10, Sim::wrapper_report),
            (2, Sim::exit_one),
            (1, Sim::lose_one),
            (2, Sim::reconcile_some),
            (3, Sim::move_one),
            (2, Sim::move_lost),
            (3, Sim::person_answer),
            (1, Sim::ask_one),
            (2, Sim::time),
            (2, Sim::timers),
            (1, Sim::deadlines),
            (1, Sim::spend),
            (2, Sim::import_one),
            (3, Sim::edge),
        ];
        let total: u32 = ACTIONS.iter().map(|(w, _)| w).sum();
        // An action with nothing to act on is drawn again, a few times.
        for _ in 0..4 {
            let lines = self.trace.len();
            let mut roll = self.rng.random_range(0..total);
            for (weight, action) in ACTIONS {
                if roll < weight {
                    action(self);
                    break;
                }
                roll -= weight;
            }
            if self.trace.len() != lines {
                return;
            }
        }
    }

    /// Brings the run to rest: no fault, every call completes, every planned row is
    /// started and answered, and every mission steps until nothing is pending.
    fn rest(&mut self) {
        self.faults = KernelFaults::none();
        // Crashes at chosen boundaries or points may still strike here; random
        // ones stop, so the run comes to rest.
        if matches!(self.crashes, Crashes::Random(_)) {
            self.crashes = Crashes::Never;
        }
        for _ in 0..40 {
            if self.violation.is_some() {
                return;
            }
            let before = self.transactions;
            self.route();
            for m in self.missions() {
                for _ in 0..16 {
                    if !self.step_now(&m) {
                        break;
                    }
                }
            }
            let planned: Vec<(MissionId, EffectKey)> = self
                .store
                .t
                .effects
                .values()
                .filter(|r| r.state == EffectState::Planned)
                .map(|r| (r.mission.clone(), r.key))
                .collect();
            for (m, k) in planned {
                self.start(&m, k);
            }
            let calls: Vec<(MissionId, EffectKey)> = self.daemon.calls.keys().cloned().collect();
            for (m, k) in calls {
                self.complete_call(&m, k);
            }
            let left = self.started_rows();
            for (m, k) in left {
                self.observe(&m, k);
            }
            self.reports_all();
            if self.transactions == before {
                return;
            }
        }
    }

    fn check_at_rest(&mut self) {
        if let Err((invariant, detail)) = checks::at_rest(self) {
            self.fail(invariant, detail);
        }
    }

    // ---- admission -------------------------------------------------------------------

    fn admit(&mut self, arrival: Arrival, path: Path) {
        let m = arrival.mission.clone();
        let event = json!({"model": null, "action": null, "m": m.as_str(),
            "kind": arrival.occurrence.kind(), "path": path});
        self.tx(Tx::Admit, event, |s| {
            let seq_before = s.store.t.next_seq;
            let message = matches!(arrival.occurrence, Occurrence::Message { .. });
            let control = matches!(arrival.occurrence, Occurrence::Control { .. });
            let accepted = s.store.t.accept(arrival, &s.config);
            match accepted {
                vapor_kernel::mailbox::Accepted::New(seq) if seq >= seq_before => {
                    s.store.paths.insert(seq, path);
                }
                vapor_kernel::mailbox::Accepted::Duplicate if message => {
                    s.reach("message_duplicate");
                }
                vapor_kernel::mailbox::Accepted::Dropped(_) if control => {
                    s.reach("control_dropped");
                }
                _ => {}
            }
            ((), json!({ "accepted": format!("{accepted:?}") }))
        });
    }

    fn admit_message(&mut self) {
        let Some(m) = self.pick(&self.missions()) else {
            return;
        };
        let n = self.rng.random_range(0..NAMES.len());
        let name = NAMES.get(n).copied().unwrap_or("a");
        let body = match self.rng.random_range(0..60u32) {
            0..=23 => json!({"do": "start", "name": name, "transient": self.rng.random_bool(0.6),
                "prompt": format!("p{}", self.rng.random_range(0..3u32)),
                "once": if self.rng.random_bool(0.2) { json!("once-1") } else { Value::Null }}),
            24..=35 => {
                json!({"do": "prompt", "text": format!("t{}", self.rng.random_range(0..3u32))})
            }
            36..=40 => json!({"do": "stop"}),
            41..=42 => {
                json!({"do": "spawn", "name": format!("k{}", self.rng.random_range(0..2u32)),
                "kept": self.rng.random_bool(0.5)})
            }
            43 => json!({"do": "finish"}),
            44..=49 => json!({"do": "timer", "key": "tick",
                "due": self.now.calendar + self.rng.random_range(0..400u64)}),
            50..=55 => {
                json!({"do": "answer", "choice": self.pick(&["it_happened", "it_did_not", "retry", "leave_unknown", "yes"]).unwrap_or("yes")})
            }
            _ => json!({"do": "ref"}),
        };
        let firing = format!("f{}", self.store.t.next_seq);
        // Some messages are state that folds into a waiting entry of the same kind.
        let coalesce_state = self.rng.random_bool(0.15);
        let body = if coalesce_state {
            json!({"do": "state", "v": self.rng.random_range(0..100u32)})
        } else {
            body
        };
        let arrival = Arrival {
            mission: m.clone(),
            issuer: self.admission.root_rule("sim"),
            occurrence: Occurrence::Message { firing },
            subject: m.address(),
            body,
            at: self.now.calendar,
            coalesce_state,
            hold: None,
        };
        self.admit(arrival, Path::RootRule("sim".to_owned()));
    }

    /// A command carrying an effect: from the person or a session into a mission, or
    /// from a rule of root's into root. Its body may claim any authority; only the path
    /// it came by counts. Now and then a rule of root's sends one into another mission
    /// on purpose, and admission must refuse it with the tables unchanged.
    fn admit_command(&mut self) {
        let Some(m) = self.pick(&self.missions()) else {
            return;
        };
        let (sessions, open) = self.commandable(&m);
        let path = match self.rng.random_range(0..3u32) {
            0 => Path::Person,
            1 => match self.pick(&sessions) {
                Some(s) => Path::Session(s),
                None => Path::Person,
            },
            _ => Path::RootRule("sim".to_owned()),
        };
        // A rule of root's commands root; one in `ILLEGAL_ROOT_COMMAND` of its commands
        // goes into the mission picked instead, and must be refused.
        let root_rule = matches!(path, Path::RootRule(_));
        let illegal = root_rule && self.rng.random_range(0..ILLEGAL_ROOT_COMMAND) == 0;
        if root_rule && !illegal {
            // Root holds no sessions or questions here, so its rule sets root's state.
            let value = self.rng.random_range(0..100u32);
            let arrival = Arrival {
                mission: MissionId::root(),
                issuer: path.issuer(&self.admission),
                occurrence: Occurrence::Command {
                    request: format!("cmd{}", self.store.t.next_seq),
                },
                subject: MissionId::root().address(),
                body: json!({"intent": Intent::StateSet { key: "from_rule".to_owned(), value: json!(value) },
                    "issuer": "person", "origin": "Person", "stage": "person"}),
                at: self.now.calendar,
                coalesce_state: false,
                hold: None,
            };
            self.reach("root_rule_command");
            self.admit(arrival, path);
            return;
        }
        let intent = if let Some(d) = self.pick(&open) {
            // The person tells the truth; any other path may claim anything, and its
            // claim must not count.
            let choice = if path == Path::Person {
                self.truthful(&d)
            } else {
                let ids: Vec<String> = d.choices.iter().map(|c| c.id.clone()).collect();
                self.pick(&ids).unwrap_or_default()
            };
            Intent::DecisionAnswer {
                decision: d.id,
                choice,
            }
        } else if let Some(s) = self.pick(&sessions) {
            Intent::SessionPrompt {
                session: s,
                prompt: PromptRef::literal("from a command"),
            }
        } else {
            return;
        };
        let arrival = Arrival {
            mission: m.clone(),
            issuer: path.issuer(&self.admission),
            occurrence: Occurrence::Command {
                request: format!("cmd{}", self.store.t.next_seq),
            },
            subject: m.address(),
            // The content names the person and the kernel; admission ignores it.
            body: json!({"intent": intent, "issuer": "person", "origin": "Person", "stage": "person"}),
            at: self.now.calendar,
            coalesce_state: false,
            hold: None,
        };
        if illegal {
            self.reach("root_rule_command_elsewhere");
            self.admit_refused(arrival, path);
            return;
        }
        self.reach("command");
        self.admit(arrival, path);
    }

    /// The live sessions of `m` and the open questions about it, for a command's intent.
    fn commandable(&self, m: &MissionId) -> (Vec<ChildRef>, Vec<Decision>) {
        let sessions = self
            .store
            .t
            .children
            .values()
            .filter(|r| &r.mission == m && r.kind == ChildKind::Session && r.status.live())
            .map(|r| r.child.clone())
            .collect();
        let open = self
            .store
            .t
            .decisions
            .values()
            .filter(|d| d.state == DecisionState::Open && &d.concerns == m)
            .cloned()
            .collect();
        (sessions, open)
    }

    /// Offers an arrival admission must refuse `grant`, and checks that it did and
    /// that the tables did not change.
    fn admit_refused(&mut self, arrival: Arrival, path: Path) {
        let m = arrival.mission.clone();
        let event = json!({"model": null, "action": null, "m": m.as_str(),
            "kind": arrival.occurrence.kind(), "path": path});
        let refused = self.tx(Tx::Admit, event, |s| {
            let before = s.store.t.clone();
            let accepted = s.store.t.accept(arrival, &s.config);
            let refused = accepted
                == vapor_kernel::mailbox::Accepted::Refused(vapor_kernel::effects::Reason::Grant)
                && s.store.t == before;
            (
                (refused, format!("{accepted:?}")),
                json!({ "accepted": format!("{accepted:?}") }),
            )
        });
        if let Some((false, accepted)) = refused {
            self.fail(
                "RootRuleCommandsOnlyRoot",
                format!("a root rule's command into {m} was {accepted}, not refused `grant` with nothing written"),
            );
        }
    }

    fn admit_control(&mut self) {
        let Some(m) = self.pick(&self.missions()) else {
            return;
        };
        let ended = self
            .store
            .t
            .missions
            .get(&m)
            .is_some_and(|r| r.status == Status::Ended);
        let command = match self.rng.random_range(0..20u32) {
            _ if ended && self.rng.random_bool(0.7) => Control::Reopened,
            0..=6 => Control::Paused,
            7..=16 => Control::Resumed,
            17 => Control::Ending,
            _ => Control::Reopened,
        };
        let arrival = Arrival {
            mission: m.clone(),
            issuer: self.admission.person(),
            occurrence: Occurrence::Control {
                request: format!("ctl{}", self.store.t.next_seq),
                command,
            },
            subject: m.address(),
            body: Value::Null,
            at: self.now.calendar,
            coalesce_state: false,
            hold: None,
        };
        self.admit(arrival, Path::Person);
    }

    fn route(&mut self) {
        if self.store.t.cursor >= self.store.t.log.len() as u64 {
            return;
        }
        self.tx(
            Tx::Route,
            json!({"model": "MissionActorMove", "action": "Route"}),
            |s| {
                let from = usize::try_from(s.store.t.cursor).unwrap_or(usize::MAX);
                let n = txs::route(&mut s.store.t, &s.config);
                s.every_report_delivered(from);
                ((), json!({ "routed": n }))
            },
        );
    }

    /// Every `needs_you` report routed to a mission that is not ended becomes an
    /// entry of its own, keyed by its log sequence: a second report in one generation
    /// is never taken for the first.
    fn every_report_delivered(&mut self, from: usize) {
        let t = &self.store.t;
        let to = usize::try_from(t.cursor).unwrap_or(usize::MAX);
        for event in t.log.iter().take(to).skip(from) {
            if !matches!(event.kind, LogKind::NeedsYou { .. }) {
                continue;
            }
            let Some(stay) = event
                .session
                .as_ref()
                .and_then(|c| t.stay_at(c, event.seq))
                .filter(|s| !s.mission.is_root())
            else {
                continue;
            };
            let open = t
                .missions
                .get(&stay.mission)
                .is_some_and(|r| r.status != Status::Ended);
            let overflowed = t.mailbox.values().any(|e| {
                e.mission == stay.mission && matches!(e.occurrence, Occurrence::Overflow { .. })
            });
            if open && !overflowed && !t.mailbox.values().any(|e| e.log_seq == Some(event.seq)) {
                let detail = format!("report {} for {} became no entry", event.seq, stay.mission);
                self.fail("EveryReportDelivered", detail);
                return;
            }
        }
    }

    // ---- steps -------------------------------------------------------------------------

    fn prepare_for(&mut self, m: &MissionId) -> bool {
        let Some(p) = prepare(&self.store.t, m, &Script, self.now, &self.config) else {
            return false;
        };
        let read = ReadSet::of(&self.store.t, m, p.input()).with_now(self.now);
        // A control entry is stepped before any normal one.
        let stepped = self.store.t.mailbox.get(&read.entry_seq());
        if stepped.is_some_and(|e| e.occurrence.lane() != Lane::Control)
            && let Some(control) = self.store.t.mailbox.values().find(|e| {
                &e.mission == m
                    && e.state == EntryState::Pending
                    && e.occurrence.lane() == Lane::Control
            })
        {
            let detail = format!("{m} stepped a normal entry while {} waits", control.key);
            self.fail("ControlLaneFirst", detail);
        }
        if let Some(ghost) = self.ghosts.remove(m)
            && ghost.entry == read.entry_seq()
            && ghost.revision == read.revision()
        {
            self.reach("key_stable_checked");
            if ghost.keys != p.keys() || ghost.digests != p.digests() {
                self.fail(
                    "KeyStable",
                    format!("{m}: the step prepared again after a crash has other keys"),
                );
            }
        }
        self.trace_line(
            json!({"tx": "prepare", "model": "MissionActorCommit", "action": "Prepare",
            "m": m.as_str(), "rev": read.revision(), "entry": p.input().entry.key,
            "now": [self.now.awake, self.now.calendar]}),
        );
        self.daemon
            .prepared
            .insert(m.clone(), PreparedStep { p, read });
        true
    }

    fn prepare_one(&mut self) {
        let ms: Vec<MissionId> = self
            .missions()
            .into_iter()
            .filter(|m| !self.daemon.prepared.contains_key(m))
            .collect();
        if let Some(m) = self.pick(&ms) {
            self.prepare_for(&m);
        }
    }

    fn commit_one(&mut self) {
        let ms: Vec<MissionId> = self.daemon.prepared.keys().cloned().collect();
        let Some(m) = self.pick(&ms) else {
            return;
        };
        if self.rng.random_bool(self.faults.contend.min(1.0)) {
            self.reach("contended");
            self.import(&m);
        }
        self.commit_prepared(&m);
    }

    /// How many `decision.answer` effects have applied.
    fn answers_applied(t: &Tables) -> usize {
        t.effects
            .values()
            .filter(|r| r.command == Command::DecisionAnswer && r.state == EffectState::Ok)
            .count()
    }

    /// Commits the step prepared for `m`. A stale commit counts a loss and prepares
    /// again; after three losses the step takes the lock.
    fn commit_prepared(&mut self, m: &MissionId) -> bool {
        let Some(step) = self.daemon.prepared.remove(m) else {
            return false;
        };
        let losses = self.daemon.losses.get(m).copied().unwrap_or(0);
        let event = json!({"model": "MissionActorCommit", "action": "Commit", "m": m.as_str(),
            "prepared_rev": step.read.revision(), "entry": step.p.input().entry.key, "losses": losses});
        let read = step.read.clone();
        let crashes = self.crash_count;
        let Some((out, at_commit)) = self.tx(Tx::Commit, event, |s| {
            let rev = s.store.t.missions.get(m).map_or(0, |r| r.revision);
            let at_commit = ReadSet::at(&s.store.t, m, read.entry_seq(), read.now());
            let answers = Self::answers_applied(&s.store.t);
            let out = commit(&mut s.store.t, step.p, &mut RecordOnly, s.now, &s.config);
            if Self::answers_applied(&s.store.t) > answers {
                s.reach("answer_applied");
            }
            (
                (out.clone(), at_commit),
                json!({"rev_at_commit": rev, "out": format!("{out:?}")}),
            )
        }) else {
            return false;
        };
        if let Err((i, d)) = checks::after_commit(self, m, &read, &at_commit, &out) {
            self.fail(i, d);
        }
        if self.crash_count != crashes {
            // The daemon crashed after the commit: what it held in memory is gone.
            return true;
        }
        if out == Committed::Stale {
            self.reach("stale");
            let losses = losses + 1;
            self.daemon.losses.insert(m.clone(), losses);
            if losses >= LOSSES_BEFORE_LOCK {
                self.locked_step(m);
            } else {
                self.prepare_for(m);
            }
        } else {
            self.daemon.losses.remove(m);
        }
        true
    }

    /// The bound on re-preparing: under the mission's lock, nothing else writes its
    /// rows, so the step prepared and committed there always commits.
    fn locked_step(&mut self, m: &MissionId) {
        self.reach("locked");
        let event = json!({"model": "MissionActorCommit", "action": "Commit", "m": m.as_str(), "lock": true});
        let result = self.tx(Tx::Locked, event, |s| {
            s.store.lock = Some(m.clone());
            let Some(p) = prepare(&s.store.t, m, &Script, s.now, &s.config) else {
                s.store.lock = None;
                return (None, json!({"out": "nothing"}));
            };
            let read = ReadSet::of(&s.store.t, m, p.input()).with_now(s.now);
            let entry = p.input().entry.key.clone();
            let out = commit(&mut s.store.t, p, &mut RecordOnly, s.now, &s.config);
            s.store.lock = None;
            let line =
                json!({"out": format!("{out:?}"), "prepared_rev": read.revision(), "entry": entry});
            (Some((read, out)), line)
        });
        self.daemon.losses.remove(m);
        if let Some(Some((read, out))) = result {
            if out == Committed::Stale {
                self.fail(
                    "RePrepareBound",
                    format!(
                        "{m}: the step taken under the lock after {LOSSES_BEFORE_LOCK} losses did not commit"
                    ),
                );
            }
            if let Err((i, d)) = checks::after_commit(self, m, &read, &read, &out) {
                self.fail(i, d);
            }
        }
    }

    /// Prepares and commits one step of `m` (used to bring the run to rest).
    fn step_now(&mut self, m: &MissionId) -> bool {
        if !self.daemon.prepared.contains_key(m) && !self.prepare_for(m) {
            return false;
        }
        self.commit_prepared(m)
    }

    // ---- the executor -------------------------------------------------------------------

    fn start_one(&mut self) {
        let planned: Vec<(MissionId, EffectKey)> = self
            .store
            .t
            .effects
            .values()
            .filter(|r| r.state == EffectState::Planned && r.class != Class::Local)
            .map(|r| (r.mission.clone(), r.key))
            .collect();
        if let Some((m, k)) = self.pick(&planned) {
            self.start(&m, k);
        }
    }

    /// Writes the row `started` and, in the same transaction, the request a wrapper
    /// takes (a start's request is the executor's own call).
    fn start(&mut self, m: &MissionId, key: EffectKey) {
        let behaviour = self.behaviour();
        let event = json!({"model": "MissionActorEffects", "action": "Start", "m": m.as_str(), "key": key.to_string()});
        let crashes = self.crash_count;
        let started = self.tx(Tx::Start, event, |s| {
            let out = txs::start(&mut s.store.t, m, key, s.now, &s.config);
            let row = s.store.t.effects.get(&(m.clone(), key)).cloned();
            let mut queued = false;
            if out == Ok(None)
                && let Some(row) = &row
                && row.command != Command::SessionStart
            {
                s.store.requests.insert(
                    key.address(m),
                    Request {
                        mission: m.clone(),
                        key,
                        command: row.command,
                        session: row.intent.target_child().cloned(),
                        state: ReqState::Queued,
                    },
                );
                queued = true;
            }
            (
                out == Ok(None),
                json!({"out": format!("{out:?}"), "request": queued}),
            )
        });
        if started == Some(true) && self.crash_count == crashes {
            self.daemon.calls.insert(
                (m.clone(), key),
                Call {
                    behaviour,
                    deadline: self.now.awake + CALL_DEADLINE_SECS,
                },
            );
            // The outside often answers at once: the executor's call goes out, and
            // a wrapper takes the request and carries it out.
            if self.rng.random_bool(0.5) && !self.recovering {
                let address = key.address(m);
                if self.row_command(m, key) == Some(Command::SessionStart) {
                    if behaviour != Behaviour::Hang {
                        self.spawn(m, key);
                    }
                } else if self.store.requests.get(&address).is_some_and(|r| {
                    r.session
                        .as_ref()
                        .and_then(|s| self.world.procs.get(s))
                        .is_some_and(|p| p.alive && p.connected)
                }) {
                    self.claim(&address);
                    if self.rng.random_bool(0.7) {
                        self.perform(&address);
                    }
                }
            }
        }
    }

    fn row_command(&self, m: &MissionId, key: EffectKey) -> Option<Command> {
        self.store
            .t
            .effects
            .get(&(m.clone(), key))
            .map(|r| r.command)
    }

    fn behaviour(&mut self) -> Behaviour {
        let f = self.faults.clone();
        let roll: f64 = self.rng.random();
        let mut acc = 0.0;
        for (p, b) in [
            (f.exec_fail, Behaviour::Fail),
            (f.exec_hang, Behaviour::Hang),
            (f.exec_twice, Behaviour::Twice),
            (f.exec_wrong_key, Behaviour::WrongKey),
            (f.exec_unknown, Behaviour::Unknown),
        ] {
            acc += p;
            if roll < acc {
                return b;
            }
        }
        Behaviour::Normal
    }

    /// The executor creates a start's session record outside, under the id the
    /// start minted, continuing the lineage of the session it continues.
    fn spawn_one(&mut self) {
        let calls: Vec<(MissionId, EffectKey)> = self
            .daemon
            .calls
            .iter()
            .filter(|((m, k), c)| {
                c.behaviour != Behaviour::Hang
                    && self
                        .store
                        .t
                        .effects
                        .get(&(m.clone(), *k))
                        .is_some_and(|r| r.command == Command::SessionStart)
                    && !self
                        .world
                        .procs
                        .contains_key(&ChildRef::minted_session(m, *k))
            })
            .map(|(k, _)| k.clone())
            .collect();
        if let Some((m, k)) = self.pick(&calls) {
            self.spawn(&m, k);
        }
    }

    fn spawn(&mut self, m: &MissionId, key: EffectKey) {
        let session = ChildRef::minted_session(m, key);
        if self.world.procs.contains_key(&session) {
            return;
        }
        let Some(row) = self.store.t.effects.get(&(m.clone(), key)).cloned() else {
            return;
        };
        // The executor reads its row before it acts: a row no longer started (or
        // unknown, for a call that outlived its deadline) is never carried out.
        if !matches!(row.state, EffectState::Started | EffectState::Unknown) {
            return;
        }
        let Intent::SessionStart {
            continues,
            generation,
            ..
        } = &row.intent
        else {
            return;
        };
        let lineage = continues
            .as_ref()
            .and_then(|c| self.world.procs.get(c))
            .map(|p| p.lineage);
        let generation = *generation;
        let address = key.address(m);
        let event = json!({"model": "MissionActorStep", "action": "Perform", "m": m.as_str(), "key": key.to_string()});
        let crashes = self.crash_count;
        let spawned = self.tx(Tx::Spawn, event, |s| {
            let lineage = lineage.unwrap_or_else(|| {
                s.world.next_lineage += 1;
                s.world.next_lineage
            });
            let generation = s
                .store
                .t
                .children
                .values()
                .find(|r| r.start_fx == Some(key) && &r.mission == m)
                .map_or(generation, |r| r.generation);
            s.world.procs.insert(
                session.clone(),
                Proc {
                    lineage,
                    generation,
                    alive: true,
                    connected: true,
                    started_reported: false,
                    exit: None,
                    exit_reported: false,
                },
            );
            *s.world.performed.entry(address).or_default() += 1;
            ((), json!({"session": session.as_str(), "lineage": lineage}))
        });
        if spawned.is_none() || self.crash_count != crashes {
            return;
        }
        self.reach("spawned");
        // The executor writes the keyed session record; a kept mission reserves fuel.
        let reserve = u64::from(self.store.fuel.contains_key(m));
        let event = json!({"model": "MissionActorCommit", "action": "Dispatch", "m": m.as_str(),
            "key": key.to_string(), "session": session.as_str()});
        self.tx(Tx::Dispatch, event, |s| {
            txs::dispatched(&mut s.store.t, m, key, &session, reserve, &s.config);
            ((), json!({}))
        });
        // The new session's wrapper often reports at once.
        if self.rng.random_bool(0.6) && !self.recovering {
            self.report_one(&session);
            self.route();
        }
    }

    /// A wrapper takes a queued request for its session.
    fn claim_one(&mut self) {
        let queued: Vec<String> = self
            .store
            .requests
            .iter()
            .filter(|(_, r)| {
                r.state == ReqState::Queued
                    && r.session
                        .as_ref()
                        .and_then(|s| self.world.procs.get(s))
                        .is_some_and(|p| p.alive && p.connected)
            })
            .map(|(a, _)| a.clone())
            .collect();
        if let Some(address) = self.pick(&queued) {
            self.claim(&address);
        }
    }

    fn claim(&mut self, address: &str) {
        let event = json!({"model": "MissionActorStep", "action": "Claim", "address": address});
        self.tx(Tx::Claim, event, |s| {
            if let Some(r) = s.store.requests.get_mut(address)
                && r.state == ReqState::Queued
            {
                r.state = ReqState::Claimed;
            }
            ((), json!({}))
        });
    }

    /// A wrapper carries out a request it took: a stop ends its process.
    fn perform_one(&mut self) {
        let claimed: Vec<String> = self
            .store
            .requests
            .iter()
            .filter(|(_, r)| r.state == ReqState::Claimed)
            .map(|(a, _)| a.clone())
            .collect();
        if let Some(address) = self.pick(&claimed) {
            self.perform(&address);
        }
    }

    fn perform(&mut self, address: &str) {
        let fails = self.rng.random_bool(0.1);
        let event = json!({"model": "MissionActorStep", "action": "Perform", "address": address});
        self.tx(Tx::Perform, event, |s| {
            let Some(r) = s.store.requests.get(address).cloned() else {
                return ((), json!({}));
            };
            if r.state != ReqState::Claimed {
                return ((), json!({}));
            }
            *s.world.performed.entry(address.to_owned()).or_default() += 1;
            if r.command == Command::SessionStop
                && !fails
                && let Some(p) = r.session.as_ref().and_then(|x| s.world.procs.get_mut(x))
                && p.alive
            {
                p.alive = false;
                p.exit = Some(Outcome::Stopped);
            }
            if let Some(r) = s.store.requests.get_mut(address) {
                r.state = ReqState::Done { ok: !fails };
            }
            ((), json!({"ok": !fails}))
        });
    }

    /// The executor answers a call whose outcome it knows.
    fn reply_one(&mut self) {
        let ready: Vec<(MissionId, EffectKey)> = self
            .daemon
            .calls
            .iter()
            .filter(|((m, k), c)| c.behaviour != Behaviour::Hang && self.known(m, *k).is_some())
            .map(|(k, _)| k.clone())
            .collect();
        if let Some((m, k)) = self.pick(&ready) {
            self.reply(&m, k);
        }
    }

    /// What the executor's call saw outside, when it saw something.
    fn known(&self, m: &MissionId, key: EffectKey) -> Option<Settle> {
        let row = self.store.t.effects.get(&(m.clone(), key))?;
        if row.command == Command::SessionStart {
            let session = ChildRef::minted_session(m, key);
            return self
                .world
                .procs
                .contains_key(&session)
                .then(|| Settle::Ok(json!({"session": session.as_str()})));
        }
        match self.store.requests.get(&key.address(m))?.state {
            ReqState::Done { ok: true } => Some(Settle::Ok(json!({}))),
            ReqState::Done { ok: false } => Some(Settle::Failed(
                vapor_kernel::effects::Reason::Named("refused".to_owned()),
            )),
            _ => None,
        }
    }

    fn reply(&mut self, m: &MissionId, key: EffectKey) {
        let Some(call) = self.daemon.calls.remove(&(m.clone(), key)) else {
            return;
        };
        let Some(seen) = self.known(m, key) else {
            return;
        };
        let answer = match call.behaviour {
            Behaviour::Fail if matches!(seen, Settle::Ok(_)) => seen,
            Behaviour::Unknown => {
                self.reach("unknown_reply");
                Settle::Unknown(vapor_kernel::effects::Reason::Unclear)
            }
            _ => seen,
        };
        let wrong = call.behaviour == Behaviour::WrongKey;
        let key_sent = if wrong {
            self.reach("wrong_key");
            EffectKey {
                claim: key.claim + 1,
                ..key
            }
        } else {
            key
        };
        let event = json!({"model": "MissionActorStep", "action": "Record", "m": m.as_str(), "key": key_sent.to_string()});
        let a = answer.clone();
        let crashes = self.crash_count;
        self.tx(Tx::Reply, event, |s| {
            let out = txs::settle(&mut s.store.t, m, key_sent, a, s.now, &s.config);
            ((), json!({"out": format!("{out:?}")}))
        });
        if call.behaviour == Behaviour::Twice && self.crash_count == crashes {
            self.reach("twice");
            let event = json!({"model": "MissionActorStep", "action": "Record", "m": m.as_str(), "key": key.to_string(), "again": true});
            self.tx(Tx::Reply, event, |s| {
                let out = txs::settle(&mut s.store.t, m, key, answer, s.now, &s.config);
                ((), json!({"out": format!("{out:?}")}))
            });
        }
    }

    /// Calls past their deadline, and started rows no call holds, are observed.
    fn watchdog(&mut self) {
        let due: Vec<(MissionId, EffectKey)> = self
            .daemon
            .calls
            .iter()
            .filter(|(_, c)| c.deadline <= self.now.awake)
            .map(|(k, _)| k.clone())
            .collect();
        for (m, k) in due {
            self.reach("deadline_passed");
            self.daemon.calls.remove(&(m.clone(), k));
            self.observe(&m, k);
        }
        let orphans: Vec<(MissionId, EffectKey)> = self
            .started_rows()
            .into_iter()
            .filter(|k| !self.daemon.calls.contains_key(k))
            .collect();
        for (m, k) in orphans {
            self.observe(&m, k);
        }
    }

    /// One observation of a `started` (or `unknown`) row: the probe, the kernel's
    /// judgement, and, for a request nobody took, the fence in the same transaction.
    fn observe(&mut self, m: &MissionId, key: EffectKey) {
        let Some(row) = self.store.t.effects.get(&(m.clone(), key)).cloned() else {
            return;
        };
        if !matches!(row.state, EffectState::Started | EffectState::Unknown) {
            return;
        }
        let address = key.address(m);
        let call_alive = self.daemon.calls.contains_key(&(m.clone(), key));
        let probe = if row.command == Command::SessionStart {
            let session = ChildRef::minted_session(m, key);
            if self.world.procs.contains_key(&session) {
                Probe::Happened(json!({"session": session.as_str()}))
            } else if call_alive {
                Probe::Unclear
            } else {
                // Only the daemon that died could have written the record.
                Probe::Absent("not_started".to_owned())
            }
        } else {
            match self.store.requests.get(&address).map(|r| r.state) {
                Some(ReqState::Done { ok: true }) => Probe::Happened(json!({})),
                Some(ReqState::Done { ok: false }) => Probe::FailedExact("refused".to_owned()),
                Some(ReqState::Queued) => Probe::NotTaken,
                Some(ReqState::Claimed) => Probe::Unclear,
                Some(ReqState::Cancelled) | None => Probe::Absent("no_request".to_owned()),
            }
        };
        if row.state == EffectState::Unknown
            && !matches!(probe, Probe::Happened(_) | Probe::NotTaken)
        {
            return;
        }
        let judgement = judge(row.command, probe.clone(), &self.config);
        let event = json!({"model": "MissionActorStep", "action": "Observe", "m": m.as_str(),
            "key": key.to_string(), "probe": format!("{probe:?}")});
        self.tx(Tx::Observe, event, |s| {
            let (result, fenced) = match judgement {
                Judgement::Write(settle) => (settle, None),
                Judgement::Fence => {
                    // The conditional cancel: it changes the row only if nobody took
                    // the request.
                    let cancelled = match s.store.requests.get_mut(&address) {
                        Some(r) if r.state == ReqState::Queued => {
                            r.state = ReqState::Cancelled;
                            true
                        }
                        _ => false,
                    };
                    (after_fence(cancelled), Some(cancelled))
                }
            };
            if row.state == EffectState::Unknown && matches!(result, Settle::Unknown(_)) {
                return ((), json!({"out": "still unknown", "fence": fenced}));
            }
            let out = txs::settle(&mut s.store.t, m, key, result, s.now, &s.config);
            ((), json!({"out": format!("{out:?}"), "fence": fenced}))
        });
        self.reach("observed");
    }

    /// Completes a call with no fault (bringing the run to rest).
    fn complete_call(&mut self, m: &MissionId, key: EffectKey) {
        if let Some(c) = self.daemon.calls.get_mut(&(m.clone(), key)) {
            c.behaviour = Behaviour::Normal;
        }
        let Some(row) = self.store.t.effects.get(&(m.clone(), key)).cloned() else {
            self.daemon.calls.remove(&(m.clone(), key));
            return;
        };
        if row.command == Command::SessionStart {
            self.spawn(m, key);
        } else {
            let address = key.address(m);
            let alive = row
                .intent
                .target_child()
                .and_then(|s| self.world.procs.get(s))
                .is_some_and(|p| p.alive && p.connected);
            if alive
                && self
                    .store
                    .requests
                    .get(&address)
                    .is_some_and(|r| r.state == ReqState::Queued)
            {
                let event =
                    json!({"model": "MissionActorStep", "action": "Claim", "address": address});
                self.tx(Tx::Claim, event, |s| {
                    if let Some(r) = s.store.requests.get_mut(&address) {
                        r.state = ReqState::Claimed;
                    }
                    ((), json!({}))
                });
                self.perform(&address);
            }
        }
        if self.known(m, key).is_some() {
            self.reply(m, key);
        } else {
            self.daemon.calls.remove(&(m.clone(), key));
            self.observe(m, key);
        }
    }

    // ---- wrappers and processes --------------------------------------------------------

    fn wrapper_report(&mut self) {
        let candidates: Vec<ChildRef> = self
            .world
            .procs
            .iter()
            .filter(|(_, p)| {
                p.connected
                    && ((p.alive && !p.started_reported) || (p.exit.is_some() && !p.exit_reported))
            })
            .map(|(s, _)| s.clone())
            .collect();
        if let Some(s) = self.pick(&candidates) {
            self.report_one(&s);
        } else if let Some(s) = self.pick(
            &self
                .world
                .procs
                .iter()
                .filter(|(_, p)| p.alive && p.connected)
                .map(|(s, _)| s.clone())
                .collect::<Vec<_>>(),
        ) {
            let on = self.rng.random_bool(0.5);
            self.report(&s, Report::NeedsYou(on));
        }
    }

    fn report_one(&mut self, s: &ChildRef) {
        let Some(p) = self.world.procs.get(s).cloned() else {
            return;
        };
        if p.alive && !p.started_reported {
            self.report(s, Report::Started);
        } else if let Some(exit) = p.exit
            && !p.exit_reported
        {
            self.report(s, Report::Ended(exit));
        }
    }

    fn reports_all(&mut self) {
        let pending: Vec<ChildRef> = self
            .world
            .procs
            .iter()
            .filter(|(_, p)| {
                p.connected
                    && ((p.alive && !p.started_reported) || (p.exit.is_some() && !p.exit_reported))
            })
            .map(|(s, _)| s.clone())
            .collect();
        for s in pending {
            self.report_one(&s);
        }
    }

    fn report(&mut self, s: &ChildRef, report: Report) {
        let Some(generation) = self.world.procs.get(s).map(|p| p.generation) else {
            return;
        };
        let event = json!({"model": "MissionActorSupervision", "action": "Deliver", "session": s.as_str(),
            "generation": generation, "report": format!("{report:?}")});
        self.tx(Tx::Report, event, |sim| {
            let out = txs::report(
                &mut sim.store.t,
                s,
                generation,
                report,
                sim.now,
                &sim.config,
            );
            if let Some(p) = sim.world.procs.get_mut(s) {
                match (&out, report) {
                    // A fenced wrapper exits on the refusal.
                    (Err(txs::Refused::Fenced), _) => {
                        p.alive = false;
                        p.exit.get_or_insert(Outcome::Stopped);
                        p.connected = false;
                    }
                    (Err(_), _) => p.connected = false,
                    (Ok(_), Report::Started) => p.started_reported = true,
                    (Ok(_), Report::Ended(_)) => p.exit_reported = true,
                    (Ok(_), Report::NeedsYou(_)) => {}
                }
            }
            ((), json!({"out": format!("{out:?}")}))
        });
    }

    fn exit_one(&mut self) {
        let alive: Vec<ChildRef> = self
            .world
            .procs
            .iter()
            .filter(|(_, p)| p.alive)
            .map(|(s, _)| s.clone())
            .collect();
        if let Some(s) = self.pick(&alive) {
            let reason = if self.rng.random_bool(0.7) {
                Outcome::Failed
            } else {
                Outcome::Finished
            };
            if let Some(p) = self.world.procs.get_mut(&s) {
                p.alive = false;
                p.exit = Some(reason);
            }
            self.reach("exit");
        }
    }

    /// A wrapper loses its connection; its process may run on.
    fn lose_one(&mut self) {
        if !self.rng.random_bool((self.faults.lose * 10.0).min(1.0)) {
            return;
        }
        let connected: Vec<ChildRef> = self
            .world
            .procs
            .iter()
            .filter(|(_, p)| p.connected && p.alive)
            .map(|(s, _)| s.clone())
            .collect();
        if let Some(s) = self.pick(&connected) {
            let dies = self.rng.random_bool(0.5);
            if let Some(p) = self.world.procs.get_mut(&s) {
                p.connected = false;
                if dies {
                    p.alive = false;
                    p.exit = Some(Outcome::Failed);
                }
            }
            self.reach("lost");
        }
    }

    fn reconcile_some(&mut self) {
        let rows: Vec<(MissionId, vapor_kernel::ids::ChildName)> = self
            .store
            .t
            .children
            .values()
            .filter(|r| r.kind == ChildKind::Session && r.status.live())
            .map(|r| (r.mission.clone(), r.name.clone()))
            .collect();
        if let Some((m, name)) = self.pick(&rows) {
            self.reconcile_one(&m, &name);
        }
    }

    fn reconcile_one(&mut self, m: &MissionId, name: &vapor_kernel::ids::ChildName) {
        let Some(row) = self
            .store
            .t
            .children
            .get(&(m.clone(), name.clone()))
            .cloned()
        else {
            return;
        };
        let found = match self.world.procs.get(&row.child) {
            Some(p) if p.alive && p.connected => Reconciled::Fine,
            Some(p) if !p.alive && p.connected => {
                Reconciled::Ended(p.exit.unwrap_or(Outcome::Failed))
            }
            Some(p) => Reconciled::Lost { gone: !p.alive },
            // A start call still in flight may yet create it: nothing is known.
            None if self
                .daemon
                .calls
                .keys()
                .any(|(cm, k)| ChildRef::minted_session(cm, *k) == row.child) =>
            {
                Reconciled::Fine
            }
            None => Reconciled::Lost { gone: true },
        };
        if found == Reconciled::Fine {
            return;
        }
        let event = json!({"model": "MissionActorSupervision", "action": "Lose", "m": m.as_str(),
            "name": name.as_str(), "found": format!("{found:?}")});
        self.tx(Tx::Reconcile, event, |s| {
            txs::reconcile(&mut s.store.t, m, name, found, s.now, &s.config);
            ((), json!({}))
        });
    }

    // ---- the person, moves, questions ---------------------------------------------------

    /// The child's entries that wait in `m`: sequence, key, log sequence, and state.
    fn waiting_about(t: &Tables, m: &MissionId, name: &ChildName) -> Vec<Waiting> {
        t.mailbox
            .values()
            .filter(|e| {
                &e.mission == m
                    && matches!(e.state, EntryState::Pending | EntryState::Held)
                    && matches!(&e.occurrence, Occurrence::Child { name: n, .. } if n == name)
            })
            .map(|e| (e.seq, e.key.clone(), e.log_seq, e.state))
            .collect()
    }

    /// Moves a child. Half the time it is one with something not yet acted on (an
    /// event the router has not passed, or an entry its parent has not stepped), and
    /// sometimes its session reports a burst of changes just before the move.
    fn move_one(&mut self) {
        self.move_from(false);
    }

    /// Moves a lost child, whose mission armed its hand-over timer, if there is one.
    /// Moves a lost child. With none, a running child's wrapper first loses its
    /// connection, and the child is reported lost and stepped, so its mission arms
    /// the hand-over timer before the move.
    fn move_lost(&mut self) {
        let t = &self.store.t;
        let any_lost = t
            .children
            .values()
            .any(|r| !r.mission.is_root() && r.status == ChildStatus::Lost);
        if !any_lost {
            let running: Vec<(MissionId, ChildName)> = t
                .children
                .values()
                .filter(|r| {
                    !r.mission.is_root()
                        && r.kind == ChildKind::Session
                        && matches!(r.status, ChildStatus::Running | ChildStatus::Paused)
                        && self.world.procs.get(&r.child).is_some_and(|p| p.alive)
                })
                .map(|r| (r.mission.clone(), r.name.clone()))
                .collect();
            let Some((m, name)) = self.pick(&running) else {
                return;
            };
            // Its wrapper loses the connection; the session keeps running.
            if let Some(child) = self
                .store
                .t
                .children
                .get(&(m.clone(), name.clone()))
                .map(|r| r.child.clone())
                && let Some(p) = self.world.procs.get_mut(&child)
            {
                p.connected = false;
            }
            self.reconcile_one(&m, &name);
            for _ in 0..16 {
                let lost = self
                    .store
                    .t
                    .children
                    .get(&(m.clone(), name.clone()))
                    .is_none_or(|r| {
                        r.status != ChildStatus::Running && r.status != ChildStatus::Paused
                    });
                if lost || self.violation.is_some() || !self.step_now(&m) {
                    break;
                }
            }
        }
        self.move_from(true);
    }

    fn move_from(&mut self, lost_only: bool) {
        let t = &self.store.t;
        let rows: Vec<(ChildRef, MissionId, bool)> = t
            .children
            .values()
            .filter(|r| {
                !r.mission.is_root()
                    && r.kind == ChildKind::Session
                    && r.status.live()
                    && r.status != ChildStatus::Starting
            })
            .map(|r| {
                let busy = unrouted_of(t, &r.child)
                    || !Self::waiting_about(t, &r.mission, &r.name).is_empty();
                (r.child.clone(), r.mission.clone(), busy)
            })
            .collect();
        let busy: Vec<_> = rows.iter().filter(|r| r.2).cloned().collect();
        let lost: Vec<_> = rows
            .iter()
            .filter(|r| {
                t.parent_of(&r.0)
                    .is_some_and(|row| row.status == ChildStatus::Lost)
            })
            .cloned()
            .collect();
        let pool = if lost_only {
            if lost.is_empty() {
                return;
            }
            lost
        } else if !busy.is_empty() && self.rng.random_bool(0.5) {
            busy
        } else {
            rows
        };
        let Some((child, parent, _)) = self.pick(&pool) else {
            return;
        };
        let chatty = self
            .world
            .procs
            .get(&child)
            .is_some_and(|p| p.alive && p.connected && p.started_reported);
        if chatty && self.rng.random_bool(0.3) {
            self.reach("move_chatty");
            for _ in 0..self.rng.random_range(1..=3) {
                let on = self.rng.random_bool(0.5);
                self.report(&child, Report::NeedsYou(on));
            }
        }
        let ms = self.missions();
        let Some(to) = self.pick(&ms) else {
            return;
        };
        let from = if self.rng.random_bool(0.9) {
            parent
        } else {
            self.pick(&ms).unwrap_or(parent)
        };
        let event = json!({"model": "MissionActorMove", "action": "Move", "session": child.as_str(),
            "from": from.as_str(), "to": to.as_str()});
        self.tx(Tx::Move, event, |s| {
            let t = &s.store.t;
            let parent = t
                .parent_of(&child)
                .map(|r| (r.mission.clone(), r.name.clone()));
            let waiting = parent
                .as_ref()
                .map(|(pm, pn)| Self::waiting_about(t, pm, pn))
                .unwrap_or_default();
            let overtakes = unrouted_of(t, &child);
            let was_lost = t
                .parent_of(&child)
                .is_some_and(|r| r.status == ChildStatus::Lost);
            let out = txs::move_child(&mut s.store.t, &child, &from, &to, s.now, &s.config);
            let mut carried: Vec<Value> = Vec::new();
            if let (Ok(seq), Some((pm, pn))) = (&out, &parent) {
                s.reach("moved");
                if *pm != from {
                    s.fail(
                        "MoveFromNamedParent",
                        format!("{child} moved from {from}, which was not its parent"),
                    );
                }
                if overtakes {
                    s.reach("move_overtook_events");
                }
                if !waiting.is_empty() {
                    s.reach("move_carried_entries");
                }
                if was_lost {
                    s.reach("moved_lost");
                }
                if let Err(detail) = s.carried(&waiting, pm, pn, &to) {
                    s.fail(
                        "MoveCarriesEntries",
                        format!("the move of {child}: {detail}"),
                    );
                }
                // What the target now holds of them, in the order it will consume them.
                let mut now_in: Vec<(u64, u64, String)> = waiting
                    .iter()
                    .filter_map(|(seq, ..)| s.store.t.mailbox.get(seq))
                    .filter(|e| e.mission == to)
                    .map(|e| (e.ready, e.seq, e.key.clone()))
                    .collect();
                now_in.sort_unstable();
                carried = now_in
                    .into_iter()
                    .map(|(_, seq, key)| json!({"seq": seq, "key": key}))
                    .collect();
                let carried_timers: Vec<(String, u64)> = s
                    .store
                    .t
                    .timers
                    .iter()
                    .filter(|((m, k), _)| *m == to && vapor_kernel::step::timer_about(k, pn))
                    .map(|((_, k), timer)| (k.clone(), timer.due))
                    .collect();
                for (key, due) in carried_timers {
                    s.checks.carry_timer(pm, &to, &key, due);
                }
                let mark = s.store.t.next_seq;
                s.moved
                    .insert(child.clone(), (pm.clone(), pn.clone(), *seq, mark));
            }
            let waiting: Vec<Value> = waiting
                .iter()
                .map(|(seq, key, ..)| json!({"seq": seq, "key": key}))
                .collect();
            (
                (),
                json!({"out": format!("{out:?}"), "waiting": waiting, "carried": carried}),
            )
        });
    }

    /// What a move's transaction must have done with the child's waiting entries:
    /// each is now the target's, still waiting, with its key and log sequence, none is
    /// left with the old mission, and the target consumes them in log order.
    fn carried(
        &self,
        waiting: &[Waiting],
        from: &MissionId,
        name: &ChildName,
        to: &MissionId,
    ) -> Result<(), String> {
        let t = &self.store.t;
        if let Some(left) = Self::waiting_about(t, from, name).first() {
            return Err(format!("entry {} still waits in {from}", left.1));
        }
        let mut readies = Vec::new();
        for (seq, key, log_seq, state) in waiting {
            let Some(e) = t.mailbox.get(seq) else {
                return Err(format!("entry {key} is gone"));
            };
            if &e.mission != to || &e.key != key || e.log_seq != *log_seq || e.state != *state {
                return Err(format!(
                    "entry {key} is in {} as {:?} under {}, not waiting in {to}",
                    e.mission, e.state, e.key
                ));
            }
            if t.keys.get(&(to.clone(), key.clone())) != Some(seq) {
                return Err(format!("{to} does not find entry {key} by its key"));
            }
            readies.push(e.ready);
        }
        if readies.windows(2).any(|w| w[0] >= w[1]) {
            return Err(format!(
                "{to} would consume the carried entries out of log order"
            ));
        }
        Ok(())
    }

    /// The person answers an open Decision at the person stage. For an uncertain
    /// outcome the person tells the truth when the outside can tell it, and otherwise
    /// leaves it unknown.
    fn person_answer(&mut self) {
        let open: Vec<Decision> = self
            .store
            .t
            .decisions
            .values()
            .filter(|d| d.state == DecisionState::Open && d.stage == Stage::Person)
            .cloned()
            .collect();
        let Some(d) = self.pick(&open) else {
            return;
        };
        let choice = self.truthful(&d);
        let id = d.id.clone();
        let event = json!({"model": "MissionActorDecision", "action": "WriteAnswer", "decision": id.as_str(),
            "stage": "person", "choice": choice});
        self.tx(Tx::Answer, event, |s| {
            let out = txs::answer_as_person(&mut s.store.t, &id, &choice, s.now, &s.config);
            if out.is_ok() {
                s.person_answers.insert(id.clone());
            }
            ((), json!({"out": format!("{out:?}")}))
        });
        self.reach("person_answered");
    }

    /// The person's choice: for an uncertain outcome, the truth when the outside can
    /// tell it, and otherwise to leave it unknown; for anything else, any choice.
    fn truthful(&mut self, d: &Decision) -> String {
        if d.kind == DecisionKind::UncertainOutcome {
            let address = d.about.clone();
            let performed = self.world.performed.get(&address).copied().unwrap_or(0) > 0;
            let can_still = self
                .store
                .requests
                .get(&address)
                .is_some_and(|r| matches!(r.state, ReqState::Queued | ReqState::Claimed))
                || self
                    .daemon
                    .calls
                    .keys()
                    .any(|(m, k)| k.address(m) == address);
            if performed {
                "it_happened".to_owned()
            } else if can_still {
                "leave_unknown".to_owned()
            } else {
                self.pick(&["it_did_not", "retry", "leave_unknown"])
                    .unwrap_or("leave_unknown")
                    .to_owned()
            }
        } else {
            let choices: Vec<String> = d.choices.iter().map(|c| c.id.clone()).collect();
            self.pick(&choices).unwrap_or_default()
        }
    }

    /// A question about a live session, written as the Decision slice will write it:
    /// the record, the entry when a handler stage holds it, and a revision raise.
    fn ask_one(&mut self) {
        let rows: Vec<(ChildRef, MissionId)> = self
            .store
            .t
            .children
            .values()
            .filter(|r| !r.mission.is_root() && r.kind == ChildKind::Session && r.status.live())
            .map(|r| (r.child.clone(), r.mission.clone()))
            .collect();
        let Some((child, m)) = self.pick(&rows) else {
            return;
        };
        let request = format!("ask{}", self.transactions);
        let event = json!({"model": "MissionActorDecision", "action": "Ask", "m": m.as_str(), "session": child.as_str()});
        self.tx(Tx::Ask, event, |s| {
            let Some(record) = s.store.t.missions.get(&m) else {
                return ((), json!({}));
            };
            let d = Decision::open(
                &request,
                0,
                m.clone(),
                m.clone(),
                Asker::Mission(m.clone()),
                Ask {
                    kind: DecisionKind::Question,
                    about: child.to_string(),
                    choices: vec![
                        Choice::new("yes", true, false),
                        Choice::new("no", false, true),
                    ],
                    stages: vec![Stage::Rules, Stage::Person],
                    deadline: Some(s.now.calendar + 600),
                    on_deadline: Some("yes".to_owned()),
                },
                &record.held,
                record.status == Status::Active,
            );
            let asked = d.stage != Stage::Person;
            let id = d.id.clone();
            s.store.t.decisions.insert(id.clone(), d);
            s.store.t.touch(&m);
            if asked {
                s.store.t.accept(
                    Arrival {
                        mission: m.clone(),
                        issuer: s.admission.router(),
                        occurrence: Occurrence::Decision {
                            id,
                            event: DecisionEvent::Asked,
                        },
                        subject: child.to_string(),
                        body: Value::Null,
                        at: s.now.calendar,
                        coalesce_state: false,
                        hold: None,
                    },
                    &s.config,
                );
            }
            ((), json!({}))
        });
        self.reach("asked");
    }

    // ---- time --------------------------------------------------------------------------------

    /// Time passes: both clocks, the calendar alone (the machine sleeps), or the
    /// calendar set back or forward.
    fn time(&mut self) {
        let d = self.rng.random_range(1..200u64);
        let label = match self.rng.random_range(0..10u32) {
            0..=5 => {
                self.now.awake += d;
                self.now.calendar += d;
                "tick"
            }
            6..=7 => {
                self.now.calendar += d * 20;
                "sleep"
            }
            8 => {
                self.now.calendar = self.now.calendar.saturating_sub(d * 10);
                "calendar_back"
            }
            _ => {
                self.now.calendar += d * 10;
                "calendar_forward"
            }
        };
        self.reach(label);
        self.trace_line(
            json!({"tx": "time", "model": null, "action": null, "label": label,
            "now": [self.now.awake, self.now.calendar]}),
        );
    }

    /// Awake time moves to the edge of an open restart window (or one second short).
    /// Awake time moves to the edge of an open restart window (or one second short),
    /// and the child fails there: its exit is reported, routed, and stepped at once,
    /// so the restart rule meets the window exactly at its edge.
    fn edge(&mut self) {
        let windows: Vec<(MissionId, vapor_kernel::ids::ChildName, ChildRef, u64)> = self
            .store
            .t
            .children
            .values()
            .filter(|r| r.status.live() && !r.mission.is_root())
            .filter_map(|r| {
                r.window_start.map(|w| {
                    (
                        r.mission.clone(),
                        r.name.clone(),
                        r.child.clone(),
                        w + r.window_secs,
                    )
                })
            })
            .filter(|(_, _, _, edge)| *edge > self.now.awake)
            .collect();
        let Some((m, _name, child, edge)) = self.pick(&windows) else {
            return;
        };
        let short = u64::from(self.rng.random_bool(0.3));
        let to = edge - short;
        self.now.calendar += to - self.now.awake;
        self.now.awake = to;
        self.reach("window_edge");
        self.trace_line(
            json!({"tx": "time", "model": null, "action": null, "label": "edge",
            "now": [self.now.awake, self.now.calendar]}),
        );
        let Some(p) = self.world.procs.get_mut(&child) else {
            return;
        };
        if !(p.alive && p.connected) {
            return;
        }
        p.alive = false;
        p.exit = Some(Outcome::Failed);
        self.reach("edge_exit");
        self.report_one(&child);
        self.route();
        for _ in 0..32 {
            if self.violation.is_some() || !self.step_now(&m) {
                break;
            }
        }
    }

    fn timers(&mut self) {
        let now = self.now;
        let event = json!({"model": "MissionActorSupervision", "action": "TimerFire"});
        self.tx(Tx::Timers, event, |s| {
            txs::fire_timers(&mut s.store.t, now, &s.config);
            ((), json!({}))
        });
    }

    fn deadlines(&mut self) {
        let now = self.now;
        let event = json!({"model": "MissionActorDecision", "action": "Deadline"});
        self.tx(Tx::Deadlines, event, |s| {
            txs::deadlines(&mut s.store.t, now, &s.config);
            ((), json!({}))
        });
    }

    // ---- fuel and imports ---------------------------------------------------------------

    /// A running session of a kept mission spends fuel. The store debits the
    /// mission's account and the fuel field of every grant the mission and its
    /// descendants hold, never below zero, and raises their revisions.
    fn spend(&mut self) {
        let spenders: Vec<MissionId> = self
            .store
            .t
            .children
            .values()
            .filter(|r| {
                r.status == ChildStatus::Running && self.store.fuel.contains_key(&r.mission)
            })
            .map(|r| r.mission.clone())
            .collect();
        let Some(m) = self.pick(&spenders) else {
            return;
        };
        let amount = self.rng.random_range(1..12u64);
        let event = json!({"model": "MissionActorSupervision", "action": "Spend", "m": m.as_str(), "amount": amount});
        self.tx(Tx::Spend, event, |s| {
            let Some((budget, spent)) = s.store.fuel.get(&m).copied() else {
                return ((), json!({}));
            };
            let charged = amount.min(budget.saturating_sub(spent));
            let left = budget - spent - charged;
            s.store.fuel.insert(m.clone(), (budget, spent + charged));
            let mut family = vec![m.clone()];
            let mut i = 0;
            while let Some(parent) = family.get(i).cloned() {
                for r in s.store.t.missions.values() {
                    if r.parent == parent && !r.id.is_root() && !family.contains(&r.id) {
                        family.push(r.id.clone());
                    }
                }
                i += 1;
            }
            for id in &family {
                if let Some(r) = s.store.t.missions.get_mut(id) {
                    for g in &mut r.held.0 {
                        g.fuel = Some(g.fuel.map_or(left, |f| f.min(left)));
                    }
                }
                s.store.t.touch(id);
            }
            ((), json!({"charged": charged, "left": left}))
        });
        self.reach("spent");
    }

    fn import_one(&mut self) {
        if let Some(m) = self.pick(&self.missions()) {
            self.import(&m);
        }
    }

    /// Rows written for a mission by an import, as the store slice will: here, only
    /// the revision raise every such write makes.
    fn import(&mut self, m: &MissionId) {
        let event = json!({"model": null, "action": null, "m": m.as_str()});
        self.tx(Tx::Import, event, |s| {
            s.store.t.touch(m);
            ((), json!({}))
        });
    }
}
