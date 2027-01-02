// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.turn] A rule consumes one batch of evidence at its mission revision.
//! Only the saved event wakes a manager. No evaluator opens a file or runs a command.
use super::*;
use crate::contracts::Sample;
use vapor_proto::watches::{Kind, Rule, Test, Watches, valid_name};

/// [missions.reads-only] Schema validation limits the digest field to a
/// lowercase SHA-256 on commands. The service checks that digest against
/// the file at setup and again before each run. Scan all other text.
pub fn check_inputs(watches: &Watches) -> Result<(), String> {
    watches.check()?;
    let mut text = watches.clone();
    for source in text.sources.values_mut() {
        source.sha256.clear();
    }
    let wire = serde_json::to_string(&text).map_err(|e| e.to_string())?;
    if redact_secrets(&wire) != wire {
        return Err("Remove possible secrets from the mission watches.".into());
    }
    Ok(())
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub armed_at: Option<Secs>,
    /// Folder approved with these sources, checked before a daemon reads one.
    pub approved_folder: Option<String>,
    /// Last log sequence before the person changed the observation scope.
    pub ignore_through: u64,
    initialized: bool,
    pub rules: BTreeMap<String, Watch>,
    pub objectives: BTreeMap<String, Objective>,
    signals: BTreeMap<String, Signal>,
    pub(super) quiet: bool,
    pub(super) earlier: Option<Secs>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Signal {
    keys: Vec<String>,
    sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Objective {
    pub state: String,
    pub evidence: String,
    pub next: String,
    pub unchanged: u32,
    pub changed_at: Secs,
}

impl Objective {
    fn valid(key: &str, state: &str, evidence: &str, next: &str) -> bool {
        valid_name(key)
            && matches!(
                state,
                "open" | "working" | "blocked" | "uncertain" | "done" | "dropped"
            )
            && !evidence.trim().is_empty()
            && evidence.len() <= 512
            && next.len() <= 512
            && (matches!(state, "done" | "dropped") || !next.trim().is_empty())
    }

    pub(super) fn open(&self) -> bool {
        !matches!(self.state.as_str(), "done" | "dropped")
    }

    pub(super) fn needs_review(&self) -> bool {
        vapor_proto::missions::objective_needs_review(&self.state, u64::from(self.unchanged))
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watch {
    pub rule: Rule,
    pub once: bool,
    pub armed_at: Secs,
    pub next: Secs,
    pub last: Option<Secs>,
    pub message: String,
    pub observed: BTreeMap<String, Observation>,
    pub failures: u32,
    ready: bool,
    since: Option<Secs>,
    changed: Option<Secs>,
    heartbeat: Secs,
    pending: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Observation {
    pub matched: Option<bool>,
    pub stamp: String,
    pub summary: String,
    cursor: Option<String>,
    changed: bool,
}

impl State {
    /// Older daemons include structured objectives in progress, without
    /// the summary. Ignore unfamiliar records instead of guessing a count.
    pub(super) fn earlier_objectives(
        raw: &serde_json::Value,
    ) -> Option<vapor_proto::missions::ObjectiveSummary> {
        if !(1..=16).contains(&raw.as_object()?.len()) {
            return None;
        }
        let objectives = BTreeMap::<String, Objective>::deserialize(raw).ok()?;
        if !objectives
            .iter()
            .all(|(key, o)| Objective::valid(key, &o.state, &o.evidence, &o.next))
        {
            return None;
        }
        Self {
            objectives,
            ..Self::default()
        }
        .summary()
    }

    /// [missions.list] Select one recorded step deterministically. Verify
    /// uncertain effects before repeating them. Otherwise prefer work that
    /// can move, then the oldest evidence. The map breaks ties by key.
    pub(super) fn summary(&self) -> Option<vapor_proto::missions::ObjectiveSummary> {
        use vapor_proto::missions::{ObjectiveStep, ObjectiveSummary};
        let open = || self.objectives.values().filter(|o| o.open());
        let done = self
            .objectives
            .values()
            .filter(|o| o.state == "done")
            .count();
        let remaining = open().count();
        if done + remaining == 0 {
            return None;
        }
        let step = self
            .objectives
            .iter()
            .filter(|(_, o)| o.open() && !o.next.trim().is_empty())
            .min_by_key(|(_, o)| {
                (
                    match o.state.as_str() {
                        "uncertain" => 0,
                        "blocked" => 2,
                        _ => 1,
                    },
                    o.changed_at,
                )
            })
            .map(|(key, o)| ObjectiveStep {
                key: head(&redact_secrets(&one_line(key)), 64),
                evidence: head(&redact_secrets(&one_line(&o.evidence)), HEADLINE),
                next: head(&redact_secrets(&one_line(&o.next)), HEADLINE),
                unchanged: o.unchanged,
                changed_at: o.changed_at,
            });
        Some(ObjectiveSummary {
            done,
            remaining,
            waiting: open().filter(|o| o.state == "blocked").count(),
            uncertain: open().filter(|o| o.state == "uncertain").count(),
            step,
        })
    }

    /// [missions.stop] Recheck the rule before each read and at commit.
    /// A timeout or expiry is evaluated locally, without a final poll.
    pub fn accepts_sample(&self, key: &str, now: Secs) -> bool {
        self.rules.get(key).is_some_and(|watch| {
            watch.next <= now && !watch.expired(now) && watch.timeout().is_none_or(|at| now < at)
        })
    }

    pub fn obsolete(&self, entry: &Entry) -> bool {
        entry.seq <= self.ignore_through && watch_message(entry)
    }

    pub fn cursor(&self, key: &str, name: &str) -> Option<&str> {
        self.rules.get(key)?.observed.get(name)?.cursor.as_deref()
    }

    pub fn rule(&self, key: &str) -> Option<&Rule> {
        Some(&self.rules.get(key)?.rule)
    }

    /// [missions.recover] These objectives need a follow-up even if no
    /// observation changes. A wait by itself does not require a paid turn.
    pub fn needs_review(&self) -> bool {
        self.objectives.values().any(Objective::needs_review)
    }

    // A timer added before the first turn can set quiet after chat already
    // requested a follow-up. Check saved state as well as newly added rules.
    pub(super) fn waits_quietly(&self) -> bool {
        self.quiet && !self.needs_review()
    }

    /// Keep the manager's instructions and the scheduler's bound together.
    pub fn review_days(&self, scheduled: bool) -> u64 {
        if self.needs_review() {
            1
        } else if !self.rules.is_empty() {
            366
        } else if scheduled {
            7
        } else {
            1
        }
    }

    pub(super) fn dormant(&self) -> bool {
        !self.initialized
            && self.rules.is_empty()
            && self.objectives.is_empty()
            && self.signals.is_empty()
            && self.earlier.is_none()
            && self.armed_at.is_none()
            && self.approved_folder.is_none()
    }

    pub(super) fn next(&self) -> Option<Secs> {
        self.rules
            .values()
            .map(Watch::due)
            .chain(self.earlier)
            .min()
    }

    fn register(&mut self, rule: &Rule, once: bool, now: Secs) {
        let mut watch = Watch {
            rule: rule.clone(),
            once,
            armed_at: now,
            heartbeat: now,
            next: if rule.names().next().is_none() {
                now.saturating_add(rule.after_secs)
            } else {
                now
            },
            ..Default::default()
        };
        watch.rule.reason = redact_secrets(&rule.reason);
        if let Some(previous) = self.rules.remove(&rule.key) {
            // Retain the cursor and any pending pulse for overlapping inputs.
            // A timing edit must not consume the last event a second time.
            if previous.rule.any == rule.any
                && previous.rule.all == rule.all
                && previous.rule.absent_secs == rule.absent_secs
                && previous.once == once
            {
                watch.last = previous.last;
                watch.ready = previous.ready;
                watch.pending = previous.pending;
                watch.since = previous.since;
                watch.changed = previous.changed;
                watch.heartbeat = previous.heartbeat;
            }
            watch.observed = previous.observed;
            watch
                .observed
                .retain(|name, _| rule.names().any(|n| n == name));
        }
        for name in rule.names() {
            if let Some(signal) = self.signals.get(name) {
                // Skip old signals only for a newly added source.
                watch
                    .observed
                    .entry(name.into())
                    .or_insert_with(|| Observation {
                        stamp: signal.sequence.to_string(),
                        ..Default::default()
                    });
            }
        }
        self.rules.insert(rule.key.clone(), watch);
    }

    fn initialize(&mut self, plan: Option<&Watches>, created: Secs) {
        let Some(plan) = plan.filter(|_| !self.initialized) else {
            return;
        };
        self.initialized = true;
        let at = self.armed_at.unwrap_or(created);
        for rule in &plan.wait {
            self.register(rule, true, at);
        }
        for rule in &plan.watch {
            self.register(rule, false, at);
        }
        self.quiet = !self.rules.is_empty();
    }

    fn track(
        &mut self,
        key: &str,
        state: &str,
        evidence: &str,
        next: &str,
        now: Secs,
    ) -> Result<bool, String> {
        let evidence = redact_secrets(&one_line(evidence));
        let next = redact_secrets(&one_line(next));
        if !Objective::valid(key, state, &evidence, &next) {
            return Err("Choose an objective key and state. Include evidence and a next step for unfinished work, up to 512 bytes each.".into());
        }
        let mut item = Objective {
            state: state.into(),
            evidence,
            next,
            unchanged: 0,
            changed_at: now,
        };
        if let Some(previous) = self.objectives.get(key) {
            if previous.evidence == item.evidence && previous.state == item.state {
                if previous.next == item.next {
                    return Ok(false);
                }
                item.unchanged = previous.unchanged;
                item.changed_at = previous.changed_at;
            }
        } else if self.objectives.len() >= 16 {
            let expired = self
                .objectives
                .iter()
                .filter(|(_, v)| !v.open())
                .min_by_key(|(_, v)| v.changed_at)
                .map(|(k, _)| k.clone())
                .ok_or("Finish or drop an objective before tracking more than 16.")?;
            self.objectives.remove(&expired);
        }
        self.objectives.insert(key.into(), item);
        Ok(true)
    }

    pub(super) fn reviewed(&mut self, before: &Self) {
        for (key, item) in self.objectives.iter_mut().filter(|(_, v)| v.open()) {
            if let Some(previous) = before.objectives.get(key)
                && previous.state == item.state
                && previous.evidence == item.evidence
            {
                // Count accepted turns, including one where the manager omitted
                // this objective, but never retries or multiple acts in one turn.
                item.unchanged = previous.unchanged.saturating_add(1);
                item.changed_at = previous.changed_at;
            }
        }
    }

    fn signal(&mut self, name: &str, key: &str, now: Secs) -> Result<(), String> {
        vapor_proto::missions::check_start_key(key)?;
        if redact_secrets(key) != key {
            return Err("Choose a signal key without secrets.".into());
        }
        let signal = self.signals.entry(name.into()).or_default();
        if signal.keys.iter().any(|k| k == key) {
            return Ok(());
        }
        if signal.keys.len() >= 128 {
            signal.keys.remove(0);
        }
        signal.keys.push(key.into());
        signal.sequence = signal.sequence.saturating_add(1);
        for watch in self
            .rules
            .values_mut()
            .filter(|w| w.rule.names().any(|n| n == name))
        {
            // Local signals need no I/O. Mixed rules keep their poll interval.
            if watch.rule.names().count() == 1 {
                watch.next = now;
            }
        }
        Ok(())
    }
}

impl Watch {
    fn timeout(&self) -> Option<Secs> {
        (self.rule.after_secs > 0).then(|| self.armed_at.saturating_add(self.rule.after_secs))
    }

    fn due(&self) -> Secs {
        self.timeout()
            .into_iter()
            .chain((self.rule.until > 0).then_some(self.rule.until))
            .fold(self.next, Secs::min)
    }

    fn external(&self, plan: Option<&Watches>) -> bool {
        self.rule.names().any(|n| {
            plan.and_then(|p| p.resolve(n))
                .is_some_and(|s| !matches!(s.kind, Kind::Capacity | Kind::Signal))
        })
    }

    fn expired(&self, now: Secs) -> bool {
        self.rule.until > 0 && self.rule.until <= now
    }
}

impl View<'_> {
    fn watch_stopped(&self) -> bool {
        self.mission.status != Status::Active
            || self.manager.blocks_assignments(self.now)
            || self
                .mission
                .auto_stop
                .and_then(|p| p.until)
                .is_some_and(|until| self.now >= until)
    }

    pub fn watch_due(&self) -> Option<String> {
        if self.watch_stopped() {
            return None;
        }
        let plan = self.manager.plan.watches.as_deref();
        self.manager
            .watches
            .rules
            .iter()
            .filter(|(key, w)| {
                self.manager.watches.accepts_sample(key, self.now) && w.external(plan)
            })
            .min_by_key(|(_, w)| w.next)
            .map(|(key, _)| key.clone())
    }

    pub fn sampled(
        self,
        revision: u64,
        key: &str,
        samples: &BTreeMap<String, Sample>,
    ) -> Option<Step> {
        if revision != self.mission.revision || self.watch_due().as_deref() != Some(key) {
            return None;
        }
        let mut work = Work::new(self);
        work.observe_rule(key, samples);
        work.finish()
    }
}

impl Manager {
    /// [missions.wait] A person's check requests one review, even before the
    /// first poll. Leave every timer and worker on its original schedule.
    pub fn request_check(&mut self, mission: &MissionRecord, now: Secs) {
        self.watches
            .initialize(self.plan.watches.as_deref(), mission.created);
        self.watches.quiet = false;
        self.check_at = Some(now);
        // The scheduler advances a look at the worker's exact start time.
        self.look_at = Some(if mission.run_at == Some(now) {
            now.saturating_sub(1)
        } else {
            now
        });
    }
}

impl Work<'_> {
    /// [missions.recover] Let an existing one-shot observation collect
    /// evidence before paying for the first turn. A match or timeout wakes
    /// the manager immediately. Polls and chat edits cannot move the bound.
    pub(super) fn review_objective(&mut self, key: &str) {
        let manager = &mut self.step.manager;
        let watches = &manager.watches;
        let Some(goal) = watches.objectives.get(key).filter(|o| o.needs_review()) else {
            return;
        };
        let plan = manager.plan.watches.as_deref();
        if manager.turns == 0
            && watches.quiet
            && watches.rules.values().any(|w| w.once && w.external(plan))
        {
            // Before the first obstacle, look_at can be a dormant creation
            // time. Once a review is pending, honor the earlier deadline.
            let by = goal.changed_at.min(self.view.now).saturating_add(DAY);
            manager.look_at = Some(
                manager
                    .look_at
                    .filter(|_| self.view.manager.watches.needs_review())
                    .map_or(by, |at| at.min(by)),
            );
        } else {
            manager.request_check(self.view.mission, self.view.now);
        }
    }

    pub(super) fn arrange(&mut self, by: &Author, act: &Act) -> Result<(), String> {
        let now = self.view.now;
        let manager = &mut self.step.manager;
        let plan = manager.plan.watches.as_deref();
        let state = &mut manager.watches;
        state.initialize(plan, self.view.mission.created);
        if !matches!(by, Author::Person | Author::Chat | Author::Manager)
            && !matches!((by, act), (Author::Worker, Act::Signal { .. }))
        {
            return Err("Only the person, mission chat, or manager can change watches.".into());
        }
        let line = match act {
            Act::Watch { rule } | Act::Wait { rule } => {
                rule.check(plan.map_or(&BTreeMap::new(), |p| &p.sources))?;
                if rule.until > 0 && rule.until <= now {
                    return Err("Choose a future watch expiry.".into());
                }
                if state.rules.len() >= 16 && !state.rules.contains_key(&rule.key) {
                    return Err("Cancel a watch or wait before adding more than 16.".into());
                }
                let once = matches!(act, Act::Wait { .. });
                let mut rule = (**rule).clone();
                rule.reason = redact_secrets(&rule.reason);
                if state
                    .rules
                    .get(&rule.key)
                    .is_some_and(|w| w.rule == rule && w.once == once)
                {
                    return Ok(());
                }
                // A timer may be the first rule after the old plan was
                // removed. Keep the initial log boundary across later edits.
                if plan.is_none() && state.rules.is_empty() && state.ignore_through == 0 {
                    state.ignore_through = self.view.mission.last_line;
                }
                state.register(&rule, once, now);
                if manager.turns == 0 && !matches!(by, Author::Manager) {
                    state.quiet = true;
                }
                let noun = if once { "wait" } else { "watch" };
                format!("Set {noun} {}. {}", rule.key, rule.reason)
                    .trim()
                    .into()
            }
            Act::Cancel { key } => {
                if !valid_name(key) {
                    return Err("Choose a valid watch key.".into());
                }
                if state.rules.remove(key).is_none() {
                    return Ok(());
                }
                if state.rules.is_empty() {
                    state.quiet = false;
                    manager.look_at = Some(now);
                }
                format!("Cancelled watch or wait {key}.")
            }
            Act::Track {
                key,
                state: status,
                evidence,
                next,
            } => {
                if !state.track(key, status, evidence, next, now)? {
                    return Ok(());
                }
                format!("Objective {key} is {status}.")
            }
            Act::Signal { name, key } => {
                if !matches!(by, Author::Person | Author::Chat | Author::Worker)
                    || !plan
                        .and_then(|p| p.sources.get(name))
                        .is_some_and(|s| s.kind == Kind::Signal)
                {
                    return Err(
                        "Only the person or this mission's sessions can send a configured signal."
                            .into(),
                    );
                }
                // Save the receipt in the same durable step. Writing a personal
                // note here would cancel unrelated turns on healthy heartbeats.
                return state.signal(name, key, now);
            }
            _ => unreachable!(),
        };
        // A later chat decision fences an answer already in flight. A signal
        // is data and wakes a manager only when its rule fires.
        let kind = if *by == Author::Chat {
            EntryKind::Decision
        } else {
            EntryKind::Note
        };
        self.line(by.clone(), kind, line, None);
        Ok(())
    }

    pub(super) fn watch_tick(&mut self) {
        if self.view.watch_stopped() || !self.active() {
            return;
        }
        let now = self.view.now;
        let manager = &mut self.step.manager;
        let plan = manager.plan.watches.as_deref();
        let state = &mut manager.watches;
        state.initialize(plan, self.view.mission.created);
        if manager.turn.is_none() && state.earlier.is_some_and(|t| t <= now) {
            state.earlier = None;
            if manager.plan.judge {
                manager.wake.judging = true;
                manager.look_at = Some(now);
            }
        }
        let due: Vec<_> = state
            .rules
            .iter()
            .filter(|(_, w)| {
                w.due() <= now
                    && (w.expired(now)
                        || w.timeout().is_some_and(|at| at <= now)
                        || !w.external(plan))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in due {
            self.observe_rule(&key, &BTreeMap::new());
        }
    }

    fn observe_rule(&mut self, key: &str, samples: &BTreeMap<String, Sample>) {
        let now = self.view.now;
        let manager = &mut self.step.manager;
        let state = &mut manager.watches;
        let Some(w) = state.rules.get_mut(key) else {
            return;
        };
        let expired = w.expired(now);
        let timed = w.timeout().is_some_and(|t| t <= now);
        let kind = if expired {
            "expired without a result"
        } else if timed {
            if w.rule.names().next().is_none() {
                "timer elapsed"
            } else {
                "timed out without a result"
            }
        } else {
            match w.observe(self.view, samples, &state.signals) {
                Some(reason) => reason,
                None => return,
            }
        };
        let trouble = w.failures > 0 && !timed;
        let mut message = format!("Watch {key} {kind}.");
        for name in w.rule.names() {
            let observed = w.observed.get(name);
            let label = match observed.and_then(|obs| obs.matched) {
                None => "unknown",
                Some(false) => "no match",
                Some(true) => "matched",
            };
            message.push_str(&format!(" {name} ({label})"));
            if let Some(obs) = observed.filter(|o| !o.summary.is_empty()) {
                message.push(' ');
                message.push_str(head(&obs.summary, 128).trim_end_matches('.'));
            }
            message.push('.');
        }
        if !w.rule.reason.is_empty() {
            message.push(' ');
            message.push_str(&w.rule.reason);
        }
        if expired || (w.once && !trouble) {
            state.rules.remove(key);
        } else if !trouble {
            w.last = Some(now);
            w.armed_at = now;
            if timed {
                // Begin each new observation window with a read. Delaying
                // it for a poll interval could run out the next timeout.
                w.next = if w.rule.names().next().is_none() {
                    now.saturating_add(w.rule.after_secs)
                } else {
                    now
                };
            }
        }
        state.quiet = false;
        manager.look_at = Some(now);
        manager.wake.reason = message.clone();
        self.step.done = false;
        manager.done = 0;
        self.line(Author::Vapor, EntryKind::Message, message, None);
    }
}

impl Manager {
    pub(super) fn supervision(&self) -> Option<&'static str> {
        let state = &self.watches;
        if self
            .findings
            .values()
            .any(|f| f.state == vapor_proto::missions::Disposition::Open)
        {
            Some("An open finding needs verification or a reason to defer it.")
        } else if self
            .findings
            .keys()
            .any(|key| self.receiving(key).is_some())
        {
            Some("Check the repair route before completing the report.")
        } else if state.rules.values().any(|w| w.once) {
            Some("Waiting for a one-time check.")
        } else if state.objectives.values().any(Objective::open) {
            Some("An objective needs evidence or another step.")
        } else if self.plan.watches.as_ref().is_some_and(|p| p.maintain) {
            Some("The mission continues monitoring.")
        } else {
            None
        }
    }
}

// A source can be unknown. A known false gate blocks even if another source is missing.
// A known true alternative is sufficient without waiting for its siblings.
fn every(left: Option<bool>, right: Option<bool>) -> Option<bool> {
    match (left, right) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}
fn either(left: Option<bool>, right: Option<bool>) -> Option<bool> {
    match (left, right) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

impl Watch {
    fn observe(
        &mut self,
        view: View<'_>,
        samples: &BTreeMap<String, Sample>,
        signals: &BTreeMap<String, Signal>,
    ) -> Option<&'static str> {
        let now = view.now;
        let plan = view.manager.plan.watches.as_deref()?;
        self.next = now.saturating_add(self.rule.every_secs.max(MINUTE));
        let mut alternative = Some(self.rule.any.is_empty());
        let mut gates = Some(true);
        let mut pulse = false;
        let mut heartbeat = false;
        let mut change = false;
        let mut failed_check = None;
        for name in self.rule.names() {
            let source = plan.resolve(name)?;
            let seen = self.observed.entry(name.into()).or_default();
            let sample = match source.kind {
                Kind::Signal => {
                    let count = signals.get(name).map_or(0, |s| s.sequence);
                    Sample {
                        stamp: count.to_string(),
                        matched: Some(count > 0 && seen.stamp != count.to_string()),
                        summary: "Local signal".into(),
                        cursor: None,
                    }
                }
                Kind::Capacity => {
                    let room = matches!(view.seen.room, Room::Free(_));
                    Sample {
                        stamp: room.to_string(),
                        matched: Some(room),
                        summary: if room {
                            "Capacity available"
                        } else {
                            "No spare capacity"
                        }
                        .into(),
                        cursor: None,
                    }
                }
                _ => samples.get(name).cloned().unwrap_or_else(|| Sample {
                    matched: None,
                    stamp: String::new(),
                    summary: "Missing observation".into(),
                    cursor: None,
                }),
            };
            // A gap in an event feed can move its cursor without reporting a match.
            if let Some(cursor) = sample.cursor.filter(|s| !s.is_empty() && s.len() <= 1024) {
                seen.cursor = Some(cursor);
            }
            let summary = head(&redact_secrets(&one_line(&sample.summary)), 256);
            // The HTTPS and script observers return fixed explanations on
            // failure. Show this read even if a pending change still needs its
            // original evidence. Never display a successful script's output here.
            if failed_check.is_none()
                && matches!(source.kind, Kind::Http | Kind::Command)
                && sample.matched.is_none()
                && sample.stamp.is_empty()
                && !summary.is_empty()
            {
                failed_check = Some(format!("Waiting for {name}. {summary}"));
            }
            if !seen.changed {
                seen.summary.clone_from(&summary);
            }
            let event = matches!(source.kind, Kind::Event | Kind::Calendar | Kind::Signal);
            let mut matched = sample.matched;
            let stamp = sample.stamp;
            if stamp.len() > 1024
                || (stamp.is_empty()
                    && (source.test == Test::Changed || event && matched == Some(true)))
            {
                matched = None;
            }
            if let Some(yes) = matched {
                let different = !stamp.is_empty() && seen.stamp != stamp;
                let changed = source.test == Test::Changed && different && !seen.stamp.is_empty();
                let next_event = event && yes && different;
                let fresh = changed || next_event || source.kind == Kind::Field && yes && different;
                pulse |= fresh;
                change |= different && (!event || yes);
                if source.test == Test::Changed || event {
                    // Latch a pulse through a partial batch, a debounce, or a capacity hold.
                    if fresh {
                        seen.summary = summary;
                    }
                    seen.changed |= fresh;
                    matched = Some(seen.changed);
                    heartbeat |= fresh;
                } else {
                    heartbeat |= yes;
                }
                if different && (!event || yes) {
                    seen.stamp = stamp;
                }
            }
            seen.matched = matched;
            if self.rule.any.iter().any(|n| n == name) {
                alternative = either(alternative, matched);
            } else {
                gates = every(gates, matched);
            }
        }
        let level = every(alternative, gates);
        let absence = self.rule.absent_secs > 0;
        if absence && heartbeat && level == Some(true) {
            self.heartbeat = now;
        }
        let reading = Reading {
            level,
            pulse,
            now,
            since: self.since.unwrap_or(now),
            changed: if change {
                now
            } else {
                self.changed.unwrap_or(now)
            },
        };
        let decision = self.evaluate(reading);
        if level.is_some() {
            self.failures = 0;
            if absence || decision == Decision::Fire {
                for obs in self.observed.values_mut() {
                    obs.changed = false;
                }
            }
            self.ready = decision != Decision::Wait;
            self.pending = matches!(decision, Decision::Hold(_));
        }
        if matches!(decision, Decision::Fire | Decision::Hold(_)) {
            self.since = Some(reading.since);
            self.changed = Some(reading.changed);
        }
        match decision {
            Decision::Gap | Decision::Diagnose => {
                // Unknown breaks continuous evidence. Keep the emitted edge
                // and any pulse whose other gates have not reported yet.
                self.since = None;
                self.changed = None;
                self.pending |= pulse && !absence;
                self.heartbeat = now;
                self.failures = self.failures.saturating_add(1);
                self.message =
                    failed_check.unwrap_or_else(|| "Waiting for a complete observation.".into());
                return (decision == Decision::Diagnose)
                    .then_some("needs diagnosis after three missing observations");
            }
            Decision::Wait => {
                self.since = None;
                self.changed = None;
                self.message = "Waiting for the condition.".into();
            }
            Decision::Steady => self.message = "Waiting for a new edge.".into(),
            Decision::Hold(until) => self.message = format!("Condition pending until {until}."),
            Decision::Fire => {
                self.message = "Condition met.".into();
                return Some(if absence {
                    "missed its heartbeat"
                } else {
                    "matched"
                });
            }
        }
        None
    }

    fn evaluate(&self, reading: Reading) -> Decision {
        #[cfg(feature = "blood")]
        if let Some(choice) = self.linked(reading) {
            return choice;
        }
        self.reference(reading)
    }

    #[cfg(feature = "blood")]
    fn linked(&self, reading: Reading) -> Option<Decision> {
        let level = match reading.level {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        let flags = level
            | u8::from(self.ready) << 2
            | u8::from(self.pending) << 3
            | u8::from(reading.pulse) << 4
            | u8::from(self.failures == 2) << 5;
        // One clock sample, then the start and duration of each window.
        // A missing previous emission has no cooldown, even at time zero.
        let times = [
            reading.now,
            self.heartbeat,
            self.rule.absent_secs,
            reading.since,
            self.rule.for_secs,
            reading.changed,
            self.rule.debounce_secs,
            self.last.unwrap_or(0),
            self.last.map_or(0, |_| self.rule.cooldown_secs),
        ];
        match (reading.level, crate::blood::watch(flags, &times)?) {
            (None, (1, 0)) if self.failures != 2 => Some(Decision::Gap),
            (None, (2, 0)) if self.failures == 2 => Some(Decision::Diagnose),
            (Some(_), (3, 0)) => Some(Decision::Wait),
            (Some(_), (4, 0)) => Some(Decision::Steady),
            (Some(_), (5, at)) if at > reading.now => Some(Decision::Hold(at)),
            (Some(_), (6, 0)) => Some(Decision::Fire),
            _ => None,
        }
    }

    fn reference(&self, reading: Reading) -> Decision {
        let Some(level) = reading.level else {
            return if self.failures == 2 {
                Decision::Diagnose
            } else {
                Decision::Gap
            };
        };
        let absent = self.rule.absent_secs;
        let ready = if absent > 0 {
            reading.now.saturating_sub(self.heartbeat) >= absent
        } else {
            level
        };
        if !ready {
            return Decision::Wait;
        }
        let fresh = reading.pulse && absent == 0;
        if self.ready && !self.pending && !fresh {
            return Decision::Steady;
        }
        let allowed = reading
            .since
            .saturating_add(self.rule.for_secs)
            .max(reading.changed.saturating_add(self.rule.debounce_secs))
            .max(
                self.last
                    .map_or(0, |at| at.saturating_add(self.rule.cooldown_secs)),
            );
        if reading.now < allowed {
            Decision::Hold(allowed)
        } else {
            Decision::Fire
        }
    }
}

/// All I/O, names, cursors, rule versions, and text stay with the host.
#[derive(Debug, Clone, Copy)]
struct Reading {
    level: Option<bool>,
    pulse: bool,
    now: Secs,
    since: Secs,
    changed: Secs,
}

#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Gap,
    Diagnose,
    Wait,
    Steady,
    Hold(Secs),
    Fire,
}

#[cfg(all(test, feature = "blood"))]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // [missions.wait] Compare the foreign result itself. A fallback must not
    // turn a refused call or a mismatched deadline into a passing test.
    fn compare(watch: &Watch, reading: Reading) {
        assert_eq!(
            watch.linked(reading),
            Some(watch.reference(reading)),
            "{watch:?} {reading:?}"
        );
    }

    #[test]
    fn watch_facts_and_deadline_boundaries() {
        for facts in 0u8..16 {
            for level in [None, Some(false), Some(true)] {
                let mut watch = Watch {
                    ready: facts & 1 != 0,
                    pending: facts & 2 != 0,
                    failures: if facts & 4 != 0 { 2 } else { 3 },
                    heartbeat: 10,
                    ..Watch::default()
                };
                for absence in [0, 10] {
                    watch.rule.absent_secs = absence;
                    for (hold, debounce, cool) in [(0, 0, 0), (20, 7, 5), (1, 10, 5), (1, 3, 8)] {
                        watch.rule.for_secs = hold;
                        watch.rule.debounce_secs = debounce;
                        watch.rule.cooldown_secs = cool;
                        for last in [None, Some(0), Some(12)] {
                            watch.last = last;
                            for now in [0, 9, 19, 20, 21, u64::MAX] {
                                compare(
                                    &watch,
                                    Reading {
                                        level,
                                        pulse: facts & 8 != 0,
                                        now,
                                        since: 0,
                                        changed: 10,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    proptest! {
        #[test]
        fn watch_clocks_and_durations(
            t in any::<[u64; 9]>(),
            flags in any::<u8>(),
            level in proptest::option::of(any::<bool>()),
        ) {
            let watch = Watch {
                rule: Rule {
                    absent_secs: if flags & 16 == 0 { 0 } else { t[2] },
                    for_secs: t[4],
                    debounce_secs: t[6],
                    cooldown_secs: t[8],
                    ..Rule::default()
                },
                ready: flags & 1 != 0,
                pending: flags & 2 != 0,
                failures: if flags & 4 == 0 { 2 } else { u32::MAX },
                heartbeat: t[1],
                last: (flags & 32 != 0).then_some(t[7]),
                ..Watch::default()
            };
            compare(&watch, Reading {
                level, pulse: flags & 8 != 0, now: t[0], since: t[3], changed: t[5]
            });
        }
    }
}
