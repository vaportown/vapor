// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Pace flexible work within the person's rolling fuel limit.

use super::*;

/// Last decision and its inputs, stored with the manager. The weekly target is
/// the initial allowance. Only a higher limit permits a manager to add fuel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pace {
    pub target: u32,
    pub allowance: u32,
    pub used: Option<u32>,
    /// Seven days at today's consumption, including work reserved once.
    pub projected: Option<u32>,
    pub at_least: bool,
    pub waiting: bool,
    pub until: Option<Secs>,
    pub reason: String,
    pub reserved: u32,
    /// Estimated fuel per turn, learned from the mission's count between idle periods.
    pub estimate: u32,
    /// Result used for the last increase. A replay cannot spend it twice.
    pub result: u64,
    /// Increases expire together. Later decisions cannot move the expiry.
    pub expires: Option<Secs>,
    /// Start of the wait for this batch. Capacity changes cannot extend it.
    pub deferred: Option<Secs>,
    batch: Option<Batch>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Batch {
    used: u32,
    day: Secs,
    running: u32,
    turns: u32,
}

fn in_flight(w: &Worker) -> bool {
    matches!(w.stage, Stage::Opening { .. }) || (w.stage == Stage::Open && w.owes)
}

impl Pace {
    fn configure(&mut self, target: u32, limit: Option<u32>, now: Secs) {
        if self.target != target || self.expires.is_some_and(|at| at <= now) {
            self.allowance = target;
            self.target = target;
            self.expires = None;
        }
        self.allowance = self.allowance.max(target).min(limit.unwrap_or(target));
        if self.allowance <= target {
            self.expires = None;
        }
        if self.estimate == 0 {
            self.estimate = target.div_ceil(10);
        }
    }

    fn observe(&mut self, week: Option<Week>, running: u32) {
        self.at_least = week.is_some_and(|w| w.at_least || w.unsure);
        self.used = week.map(|w| w.fuel());
        let known = week.filter(|_| !self.at_least);
        if let Some(week) = known {
            let used = week.fuel();
            let day = week.days[0].1;
            if running > 0 {
                let batch = self.batch.get_or_insert(Batch {
                    used,
                    day,
                    ..Batch::default()
                });
                batch.turns = batch
                    .turns
                    .saturating_add(running.saturating_sub(batch.running));
                batch.running = running;
            } else if let Some(batch) = self.batch.take()
                && batch.day == day
                && used > batch.used
                && batch.turns > 0
            {
                // A day leaving the window can hide consumption. Only learn within a day.
                let sample = (used - batch.used).div_ceil(batch.turns);
                self.estimate = self.estimate.midpoint(sample).max(1);
            }
        } else {
            self.batch = None;
        }
        self.reserved = self.estimate.saturating_mul(running);
        self.projected = week.filter(|w| !w.unsure).map(|w| {
            let daily = whole(w.days[0].0.saturating_mul(7));
            daily.max(w.fuel()).saturating_add(self.reserved)
        });
    }

    fn wait(&mut self, until: Option<Secs>, why: &str) -> bool {
        self.waiting = true;
        self.until = until;
        self.reason = why.into();
        true
    }

    fn admit(&mut self, view: View<'_>, pending: bool, flex: Secs) -> bool {
        let now = view.now;
        self.waiting = false;
        self.until = None;
        if !pending || flex == 0 {
            self.deferred = None;
        }
        let Some(week) = view.seen.week.filter(|w| !w.unsure) else {
            return self.wait(None, "Waiting for a fuel count and prices.");
        };
        if let Some(until) = week.until(self.allowance) {
            return self.wait(
                Some(until),
                "Waiting for fuel to leave the seven-day window.",
            );
        }
        let scarce = !matches!(view.seen.room, Room::Free(_));
        // Reservations govern parallelism. Counting them here could revoke
        // an opening, release its reservation, then admit it again forever.
        let ahead = whole(week.days[0].0.saturating_mul(7)) > self.allowance;
        if pending && flex > 0 && (scarce || ahead) {
            let start = *self.deferred.get_or_insert(now);
            let latest = start.saturating_add(flex);
            if latest > now {
                let until = match view.seen.room {
                    Room::Empty { until: Some(at) } if at > now => at.min(latest),
                    _ => latest,
                };
                let why = if scarce {
                    "Waiting for a login with spare capacity."
                } else {
                    "At today's pace, fuel would exceed the allowance."
                };
                return self.wait(Some(until), why);
            }
        }
        self.reason = if self.at_least {
            "Some usage has no price. The allowance cannot increase."
        } else if pending && self.deferred.is_some() {
            "The flexible wait ended."
        } else {
            "Below the seven-day allowance."
        }
        .into();
        false
    }
}

impl Manager {
    /// Recheck a planned opening or delivery against a receipt that arrived
    /// after the scheduler looked. The stored hold lasts until its next look.
    pub fn fuel_held(&self, limit: Option<u32>, week: Option<Week>, now: Secs) -> bool {
        if self.limit.full.is_some() || self.pace.waiting {
            return true;
        }
        let Some(target) = self.plan.target else {
            return limit.is_some_and(|cap| match week {
                Some(w) => w.until(cap).is_some(),
                None => self.limit.count != Count::Waived,
            });
        };
        let Some(week) = week.filter(|w| !w.unsure) else {
            return true;
        };
        week.until(self.allowance(target, limit, now)).is_some()
    }

    fn allowance(&self, target: u32, limit: Option<u32>, now: Secs) -> u32 {
        let allowance =
            if self.pace.target == target && self.pace.expires.is_some_and(|at| at > now) {
                self.pace.allowance
            } else {
                target
            };
        allowance.min(limit.unwrap_or(target))
    }

    /// [missions.reserve] Extra work may never borrow the last ordinary
    /// turn's exception. Reserve the learned cost for every in-flight turn.
    /// A hard limit without a target still needs one whole fuel per start.
    pub(super) fn extra_fuel(&self, limit: Option<u32>, week: Option<Week>, now: Secs) -> bool {
        let (cap, estimate) = if let Some(target) = self.plan.target {
            let cost = if self.pace.target == target && self.pace.estimate > 0 {
                self.pace.estimate
            } else {
                target.div_ceil(10).max(1)
            };
            (self.allowance(target, limit, now), cost)
        } else if let Some(cap) = limit {
            (cap, 1)
        } else {
            return true;
        };
        let Some(week) = week.filter(|w| !w.unsure && !w.at_least) else {
            return false;
        };
        // An opening already holds its place on the two later checks.
        let running = self.workers.iter().filter(|w| in_flight(w)).count() as u32;
        let needed = running.saturating_add(u32::from(!self.extra_opening()));
        needed <= cap.saturating_sub(week.fuel()) / estimate
    }
}

impl Work<'_> {
    // [missions.limit]
    pub(super) fn pace(&mut self, limit: Option<u32>) -> bool {
        let active = self.active();
        let manager = &mut self.step.manager;
        let Some(target) = manager.plan.target else {
            manager.pace = Pace::default();
            return false;
        };
        let pending =
            manager.workers.iter().any(|w| {
                w.stage == Stage::Queued || w.tell.as_ref().is_some_and(|t| t.at.is_none())
            }) || self.step.run_at.is_some_and(|at| at <= self.view.now);
        let running = manager.workers.iter().filter(|w| in_flight(w)).count();
        let pace = &mut manager.pace;
        pace.configure(target, limit, self.view.now);
        pace.observe(self.view.seen.week, running as u32);
        if !active {
            pace.waiting = false;
            pace.until = None;
            pace.reason = "The mission is inactive.".into();
            return false;
        }
        pace.admit(self.view, pending, manager.plan.flex_secs)
    }

    /// Recount inside the admission loop. The previous candidate may already
    /// have reserved the last slot. An estimate alone never stalls a lone worker.
    pub(super) fn pace_slot(&self, i: usize) -> bool {
        let manager = &self.step.manager;
        if manager.plan.target.is_none() || in_flight(&manager.workers[i]) {
            return true;
        }
        let running = manager.workers.iter().filter(|w| in_flight(w)).count() as u32;
        let p = &manager.pace;
        if running == 0 {
            // The last worker finished during this step. Commit its result
            // first so the next look can price that batch before admission.
            return p.batch.is_none();
        }
        let needed = p.estimate.saturating_mul(running.saturating_add(1));
        needed <= p.allowance.saturating_sub(p.used.unwrap_or_default())
    }

    /// A manager that reads a new result and assigns follow-up work may use
    /// one more tenth of the starting target. No price means no increase.
    pub(super) fn pace_decision(&mut self, turn: &Turn, answer: &ManagerAnswer) {
        let Some(target) = self.step.manager.plan.target else {
            return;
        };
        let Some(limit) = self.view.mission.limit.filter(|cap| *cap > target) else {
            return;
        };
        let Some(week) = self.view.seen.week.filter(|w| !w.unsure && !w.at_least) else {
            return;
        };
        let more = answer
            .actions
            .iter()
            .any(|a| matches!(a, Act::Start { .. } | Act::Tell { .. }));
        if !more || answer.done || week.until(limit).is_some() {
            return;
        }
        let Some(result) = self
            .view
            .new_entries()
            .filter(|e| {
                e.author == Author::Worker
                    && e.kind == EntryKind::Result
                    && e.session.is_some()
                    && e.seq <= turn.read
                    && turn.shown.contains(&e.seq)
            })
            .map(|e| e.seq)
            .max()
        else {
            return;
        };
        let pace = &mut self.step.manager.pace;
        pace.configure(target, Some(limit), self.view.now);
        let old = pace.allowance;
        let step = target / 10;
        let threshold = if old == target { old - step } else { old };
        if result <= pace.result || week.until(threshold).is_none() {
            return;
        }
        let next = old.saturating_add(step).min(limit);
        if next <= old {
            return;
        }
        pace.allowance = next;
        pace.result = result;
        pace.expires
            .get_or_insert(self.view.now.saturating_add(7 * DAY));
        let text = format!(
            "After result {result}, the manager assigned more work. The allowance rose from {old} to {next} fuel within the limit of {limit}."
        );
        self.line(Author::Vapor, EntryKind::Note, text, None);
    }
}
