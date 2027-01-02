// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reserve] History suggests a way to scale. Only an accepted
//! manager answer can offer work. Admission is a separate transaction.

use super::*;

#[path = "scaling_quota.rs"]
mod quota;
pub use quota::{Capacity, Debit, Windows, capacity};
use vapor_proto::missions::{Disposition, Findings, ObjectiveSummary, Plan, ScaleBy, Scaling};

/// Require a shared subscription meter. A third-party pool has a
/// different curve from the login's weekly forecast.
pub fn supports(model: Family) -> bool {
    vapor_proto::home::Cost::for_family(model) == vapor_proto::home::Cost::Included
        && !model.is_antigravity_third_party()
}

/// Leave the next ordinary run and a near deadline alone.
const MARGIN: Secs = 15 * MINUTE;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extra {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) offer: Option<Offer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last: Option<Grant>,
    /// Older receipts are accounting records, never permission to open a pane.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<Grant>,
}

impl Extra {
    pub(super) fn is_empty(&self) -> bool {
        self.offer.is_none() && self.last.is_none() && self.earlier.is_empty()
    }

    pub fn running(&self) -> usize {
        self.grants().filter(|g| g.finished.is_none()).count()
    }

    pub(super) fn has_receipts(&self) -> bool {
        self.last.is_some() || !self.earlier.is_empty()
    }

    pub fn priced_peers(&self) -> Option<&[String]> {
        self.last.as_ref().map(|g| g.peers.as_slice())
    }

    pub fn still_fits(&self, capacity: Capacity, current: &vapor_proto::home::Login) -> bool {
        self.last.as_ref().is_some_and(|g| {
            current.id == g.login
                && current.covered_by(&g.peers)
                && g.reset == capacity.expires
                && capacity.spacing <= g.spacing
                && capacity.covers(g.required, g.cost)
        })
    }

    pub fn debit(&self) -> Option<(Debit, Debit)> {
        self.last.as_ref().map(|g| (g.required, g.cost))
    }

    fn grants(&self) -> impl Iterator<Item = &Grant> {
        self.last.iter().chain(self.earlier.iter().rev())
    }

    pub fn launch_until(&self) -> Option<Secs> {
        self.last.as_ref().map(|g| g.until)
    }

    pub fn last_at(&self) -> Option<Secs> {
        self.last.as_ref().map(|g| g.at)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assignment {
    pub by: ScaleBy,
    pub model: Family,
    pub effort: Option<Effort>,
    brief: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    // Keep the first assignment in the original position on disk.
    #[serde(flatten)]
    first: Assignment,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    more: Vec<Assignment>,
    pub at: Secs,
    until: Secs,
    revision: u64,
    brief_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    releasing: Option<String>,
    /// When making room for one worker, only that opening has a short
    /// deadline. Later assignments keep the manager's original deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch_until: Option<Secs>,
}

impl Offer {
    fn jobs(&self) -> impl Iterator<Item = &Assignment> {
        std::iter::once(&self.first).chain(&self.more)
    }
}

/// Compare complete briefs, ignoring only incidental whitespace and ASCII
/// case. Distinct assignments can concern the same issue or baseline.
fn same_task(a: &str, b: &str) -> bool {
    let mut words = b.split_whitespace();
    a.split_whitespace()
        .all(|s| words.next().is_some_and(|t| s.eq_ignore_ascii_case(t)))
        && words.next().is_none()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Grant {
    at: Secs,
    until: Secs,
    revision: u64,
    brief_revision: u64,
    by: ScaleBy,
    worker: u32,
    login: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    peers: Vec<String>,
    spacing: Secs,
    reset: Secs,
    // A pre-upgrade receipt has no debit. Keep the login reserved until
    // the worker finishes, and do not open an unpriced pending request.
    #[serde(default)]
    required: Debit,
    #[serde(default)]
    cost: Debit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished: Option<Secs>,
}

impl Grant {
    fn outstanding(&self, now: Secs) -> bool {
        // A balance as old as the finish cannot authorize another start
        // after LATE. The pace can still shrink to one slot before reset.
        let longest = self.reset.saturating_sub(self.at).div_ceil(24);
        self.finished.is_none_or(|t| {
            now < t.saturating_add(usage_outlook::LATE) || now < self.at.saturating_add(longest)
        })
    }

    fn worker<'a>(&self, workers: &'a [Worker]) -> Option<&'a Worker> {
        let name = format!("w{}", self.worker);
        workers.iter().find(|w| w.name == name && w.optional)
    }
}

fn active(m: &MissionRecord, plan: Option<&Plan>) -> bool {
    m.status == Status::Active
        && !m.done
        && m.max_workers != 0
        && !plan.is_some_and(|p| p.notify_only || p.github_run.is_some() || p.judge)
}

/// A recurring timer or a generous worker limit on its own says nothing
/// about the supply of work. Never use prompt text or a project name.
pub(super) fn possible(
    m: &MissionRecord,
    plan: Option<&Plan>,
    workers: usize,
    objectives: Option<&ObjectiveSummary>,
    findings: &Findings,
) -> Option<Scaling> {
    let tracks = objectives.is_some_and(|p| p.remaining.saturating_add(p.done) >= 2);
    let backlog = findings
        .values()
        .filter(|f| f.state == Disposition::Open)
        .nth(1)
        .is_some();
    let repeated = workers >= 2 && (tracks || (m.every_secs.is_none() && workers >= 4));
    (active(m, plan) && (backlog || repeated)).then_some(Scaling::Possible {
        parallel: m.max_workers > 1,
    })
}

impl Manager {
    pub(super) fn scalability(
        &self,
        m: &MissionRecord,
        objectives: Option<&ObjectiveSummary>,
    ) -> Option<Scaling> {
        if !active(m, Some(&self.plan)) {
            return None;
        }
        let offered = self
            .scaling
            .offer
            .as_ref()
            .filter(|o| o.revision == m.revision && o.brief_revision == m.brief_revision);
        let count = offered.map_or(0, |o| o.jobs().count() as u32);
        let mut grants = self.scaling.grants().filter(|g| {
            g.worker(&self.workers)
                .is_some_and(|w| stop::worker_busy(w, None))
        });
        if let Some(g) = grants.next() {
            return Some(Scaling::Working {
                by: g.by,
                worker: g.worker,
                running: 1 + grants.count() as u32,
                offered: count,
                until: offered.map(|o| o.until),
            });
        }
        if let Some(o) = offered {
            return Some(Scaling::Offered {
                by: o.first.by,
                until: o.until,
                count,
            });
        }
        possible(
            m,
            Some(&self.plan),
            self.workers.len(),
            objectives,
            &self.findings,
        )
    }

    /// Both sides of a pane opening check the limit and the next review.
    /// A new reading can exhaust fuel without changing the mission revision.
    fn reserved_for_regular_work(&self, m: &MissionRecord, week: Option<Week>, now: Secs) -> bool {
        let soon = now.saturating_add(MARGIN);
        !active(m, Some(&self.plan))
            || self.blocks_assignments(now)
            || self.turn.is_some()
            || self.archived
            || self.empty.is_some()
            || self.stop.asked.is_some()
            || self.stop.outcome.is_some()
            || self.trouble.failed > 0
            || self.group.is_some()
            || self.limit.asked.is_some()
            || self.pace.waiting
            || self.watches.waits_quietly()
            || self.fuel_held(m.limit, week, now)
            || !self.extra_fuel(m.limit, week, now)
            || m.check_at.is_none_or(|at| at <= soon)
            || [
                m.run_at,
                self.plan.report_at,
                m.auto_stop.and_then(|s| s.until),
            ]
            .into_iter()
            .flatten()
            .any(|at| at <= soon)
    }

    /// An opening has one receipt. An intervening edit or log entry takes
    /// another revision, even if it leaves the brief unchanged. A grant
    /// cannot migrate to a replacement task with a different opening key.
    pub fn extra_lease(
        &self,
        m: &MissionRecord,
        week: Option<Week>,
        now: Secs,
        key: &str,
    ) -> Option<&str> {
        let grant = self.scaling.last.as_ref()?;
        let worker = self.extra_worker()?;
        let revision = match worker.stage {
            Stage::Opening { asked: false, .. } if worker.session.is_none() => grant.revision,
            Stage::Opening { asked: true, .. } | Stage::Open
                if worker.session.as_deref() == Some(key) =>
            {
                grant.revision.checked_add(1)?
            }
            _ => return None,
        };
        (worker.key == key
            && worker.panes == 1
            && worker.owes
            && worker.tell.is_none()
            && !worker.ran
            && m.revision == revision
            && m.brief_revision == grant.brief_revision
            && (m.models.is_empty() || m.models.contains(&worker.model))
            && grant.at <= now
            && now < grant.until
            && (grant.by != ScaleBy::Parallel || m.max_workers > 1)
            && self.workers.iter().filter(|w| w.holds_place()).count() <= m.max_workers as usize
            && !self.reserved_for_regular_work(m, week, now))
        .then_some(grant.login.as_str())
    }

    pub(super) fn extra_worker(&self) -> Option<&Worker> {
        self.scaling.last.as_ref()?.worker(&self.workers)
    }

    /// Before the first launch, a restart must preserve the admission checks.
    pub fn extra_opening(&self) -> bool {
        self.workers
            .iter()
            .any(|w| self.optional_start(w) && !w.ended())
    }

    pub fn optional_start(&self, worker: &Worker) -> bool {
        !worker.ran && worker.optional
    }
}

impl Work<'_> {
    pub(super) fn offer(
        &mut self,
        by: ScaleBy,
        model: Family,
        effort: Option<Effort>,
        brief: &str,
    ) -> Result<(), String> {
        if !supports(model) {
            return Err("Extra work needs an included subscription model.".into());
        }
        let job = Assignment {
            by,
            model,
            effort,
            brief: brief.into(),
        };
        if let Some(offer) = &mut self.step.manager.scaling.offer {
            if offer.jobs().any(|p| same_task(brief, &p.brief)) {
                return Err("Each extra assignment needs a different task.".into());
            }
            offer.more.push(job);
            return Ok(());
        }
        self.step.manager.scaling.offer = Some(Offer {
            first: job,
            more: Vec::new(),
            releasing: None,
            batch_until: None,
            at: self.view.now,
            until: self.view.now.saturating_add(DAY),
            revision: 0,
            brief_revision: self.view.mission.brief_revision,
        });
        Ok(())
    }

    /// Bind the offer to the accepted answer. The transaction advances the
    /// mission revision once and once per new log entry. Never predict it
    /// across keyed receipts, which may have already been written.
    pub(super) fn seal_offer(&mut self) {
        let fresh =
            self.view.manager.scaling.offer.as_ref() != self.step.manager.scaling.offer.as_ref();
        let now = self.view.now;
        let manager = &mut self.step.manager;
        for g in manager
            .scaling
            .last
            .iter_mut()
            .chain(&mut manager.scaling.earlier)
        {
            if g.finished.is_none()
                && !g.worker(&manager.workers).is_some_and(|w| {
                    stop::worker_busy(w, None)
                        || matches!(w.stage, Stage::Ended { closing: true, .. })
                })
            {
                g.finished = Some(now);
            }
        }
        manager.scaling.earlier.retain(|g| g.outstanding(now));
        if self.step.status == Status::Archived
            && manager
                .scaling
                .last
                .as_ref()
                .is_some_and(|g| !g.outstanding(now))
        {
            manager.scaling.last = None;
        }
        let step = &mut self.step;
        let Some(o) = &mut step.manager.scaling.offer else {
            return;
        };
        let m = self.view.mission;
        if o.revision != 0 {
            // Only advance through a local receipt with no new input, or
            // our own one-line reservation. An outside log entry or edit
            // already changed the mission revision and cancels the batch.
            let reserved = step.manager.hired > self.view.manager.hired
                && step
                    .manager
                    .scaling
                    .last
                    .as_ref()
                    .is_some_and(|g| g.worker == step.manager.hired)
                && matches!(step.lines.as_slice(),[line] if line.author==Author::Vapor
                    && line.kind==EntryKind::Decision && line.key.is_none());
            if o.revision != m.revision
                || o.brief_revision != m.brief_revision
                || o.until <= self.view.now
                || step.manager.turn.is_some()
                || step.status != Status::Active
                || step.done
                || !step.asks.is_empty()
                || (!step.lines.is_empty() && !reserved)
            {
                step.manager.scaling.offer = None;
            } else if *step != unchanged(self.view) {
                step.manager.scaling.offer.as_mut().unwrap().revision =
                    m.revision.saturating_add(1 + step.lines.len() as u64);
            }
            return;
        }
        if !fresh
            || !active(m, Some(&step.manager.plan))
            || step.done
            || step.status != Status::Active
            || !step.asks.is_empty()
            || self
                .view
                .manager
                .turn
                .as_ref()
                .is_none_or(|t| t.read != m.last_line || t.repair || t.reserve)
            || step.read_to != m.last_line
            || step.lines.iter().any(|l| l.key.is_some())
            || o.jobs().any(|job| {
                same_task(&m.brief, &job.brief)
                    || step
                        .manager
                        .workers
                        .iter()
                        .any(|w| same_task(&w.brief, &job.brief))
            })
        {
            step.manager.scaling.offer = None;
            return;
        }
        o.until = o.until.min(step.check_at.unwrap_or_default());
        o.revision = m.revision.saturating_add(1 + step.lines.len() as u64);
    }
}

/// Count a subscription once even if multiple local IDs refer to it.
pub struct Charge {
    pub ids: Vec<String>,
    pub opening: bool,
    pub at: Secs,
    pub finished: Option<Secs>,
    pub cost: Debit,
}

impl Manager {
    /// Pending work counts before the first session exists. Keep a
    /// finished debit until usage catches up, even across a restart.
    pub fn reservations(&self, now: Secs) -> impl Iterator<Item = Charge> {
        self.scaling
            .grants()
            .filter(move |g| g.outstanding(now))
            .map(|g| {
                let cost = if g.cost == Debit::default() {
                    Debit::FULL
                } else {
                    g.cost
                };
                let ids = std::iter::once(&g.login).chain(&g.peers).cloned().collect();
                Charge {
                    ids,
                    opening: g.finished.is_none()
                        && g.worker(&self.workers)
                            .is_some_and(|w| self.optional_start(w) && !w.ended()),
                    at: g.at,
                    finished: g.finished,
                    cost,
                }
            })
    }
}

impl<'a> View<'a> {
    fn headroom(self, by: ScaleBy, pending: Option<&str>) -> bool {
        let View {
            manager,
            mission: m,
            seen,
            now,
            ..
        } = self;
        if manager.reserved_for_regular_work(m, seen.week, now)
            || seen.turn.is_some()
            || (pending.is_none() && manager.extra_opening())
            || !seen.rex
            || !matches!(seen.room, Room::Free(_))
            || seen
                .sessions
                .values()
                .any(|s| matches!(s.doing, Doing::Asking | Doing::WaitingForUsage))
            || m.chat
                .as_ref()
                .and_then(|id| seen.sessions.get(id))
                .is_some_and(|s| matches!(s.doing, Doing::Opening | Doing::Working))
        {
            return false;
        }
        let others = || {
            manager
                .workers
                .iter()
                .filter(|w| pending != Some(w.name.as_str()))
        };
        if others().any(|w| {
            matches!(w.stage, Stage::Queued | Stage::Opening { .. })
                || w.tell.is_some()
                || w.no_usage
        }) {
            return false;
        }
        let held = others().filter(|w| w.holds_place()).count();
        let limit = m.max_workers as usize;
        if held > limit
            || (held == limit
                && (pending.is_some()
                    || manager
                        .scaling
                        .offer
                        .as_ref()
                        .is_none_or(|o| o.releasing.is_some())
                    || manager.plan.target.is_some()
                    || Work::new(self).finished_slot(true).is_none()))
            || matches!(seen.folder, Folder::Shared { taken: true })
        {
            return false;
        }
        let busy = others().any(|w| {
            stop::worker_busy(w, w.observed_session().and_then(|id| seen.sessions.get(id)))
        });
        match by {
            ScaleBy::Parallel => {
                m.max_workers > 1
                    && matches!(seen.folder, Folder::Own)
                    && !manager
                        .scaling
                        .grants()
                        .any(|g| g.by == ScaleBy::Earlier && g.finished.is_none())
            }
            ScaleBy::Earlier => !busy,
        }
    }

    fn current_offer(self) -> Option<&'a Offer> {
        self.manager.scaling.offer.as_ref().filter(|o| {
            o.revision == self.mission.revision
                && o.brief_revision == self.mission.brief_revision
                && o.at <= self.now
                && self.now < o.until
        })
    }

    pub fn offered_at(self) -> Option<Secs> {
        self.current_offer().map(|o| o.at)
    }

    pub fn assignments(self) -> impl Iterator<Item = (usize, &'a Assignment)> {
        self.current_offer()
            .into_iter()
            .flat_map(|o| o.jobs().enumerate())
            .filter(move |(_, job)| {
                self.headroom(job.by, None)
                    && may_hire(&self.mission.models, self.seen.usual, job.model)
            })
    }

    pub fn extra(self) -> Option<&'a Assignment> {
        self.assignments().next().map(|(_, job)| job)
    }

    /// At the cap only a completed, read result can release a slot.
    /// Recheck the full forecast after the pane closes. Never queue a
    /// worker while waiting for a place.
    pub fn scale(self, login: &str, capacity: Capacity) -> Option<Step> {
        let index = self.assignments().next()?.0;
        self.scale_assignment(index, login, &[], capacity)
    }

    pub fn scale_assignment(
        self,
        index: usize,
        login: &str,
        peers: &[String],
        capacity: Capacity,
    ) -> Option<Step> {
        let (_, o) = self.assignments().find(|(i, _)| *i == index)?;
        let until = self.manager.scaling.offer.as_ref()?.until;
        if login.is_empty()
            || capacity.expires <= self.now.saturating_add(MARGIN)
            || self.manager.hired == u32::MAX
        {
            return None;
        }
        let mut work = Work::new(self);
        if self
            .manager
            .workers
            .iter()
            .filter(|w| w.holds_place())
            .count()
            == self.mission.max_workers as usize
        {
            let i = work.finished_slot(true)?;
            let name = work.step.manager.workers[i].name.clone();
            let offer = work.step.manager.scaling.offer.as_mut()?;
            offer.releasing = Some(name);
            offer.batch_until = Some(offer.until);
            offer.until = offer.until.min(self.now.saturating_add(OPENING));
            work.end(i, Why::MadeRoom);
            return work.finish();
        }
        let name = work.hire(o.model, o.effort, &o.brief, false);
        work.start_workers();
        // Settle the opening's own fuel reservation before pinning the
        // revision. The next scheduler pass must see a stable decision.
        if work.pace(self.mission.limit) {
            return None;
        }
        let manager = &mut work.step.manager;
        let worker = manager.workers.last_mut()?;
        if !matches!(worker.stage, Stage::Opening { asked: false, .. })
            || !work.step.lines.is_empty()
        {
            return None;
        }
        worker.optional = true;
        let extra = &mut manager.scaling;
        let batch = extra.offer.as_mut()?;
        if index > 0 {
            batch.more.remove(index - 1);
        } else if !batch.more.is_empty() {
            batch.first = batch.more.remove(0);
        } else {
            extra.offer = None;
        }
        if let Some(batch) = &mut extra.offer {
            batch.releasing = None;
            if let Some(expires) = batch.batch_until.take() {
                batch.until = expires;
            }
        }
        if let Some(previous) = extra.last.take() {
            extra.earlier.push(previous);
        }
        extra.last = Some(Grant {
            at: self.now,
            until: until.min(self.now.saturating_add(OPENING)),
            required: capacity.required(),
            cost: capacity.cost,
            finished: None,
            revision: self.mission.revision.checked_add(2)?,
            brief_revision: self.mission.brief_revision,
            by: o.by,
            worker: manager.hired,
            login: login.into(),
            peers: peers.to_vec(),
            spacing: capacity.spacing,
            reset: capacity.expires,
        });
        work.line(
            Author::Vapor,
            EntryKind::Decision,
            format!(
                "Reserved spare weekly usage for {name} with {}.",
                o.model.name()
            ),
            None,
        );
        work.finish()
    }

    /// Recheck the record after checkout. A missed opening expires without
    /// becoming an ordinary worker or trying a different login.
    pub fn extra_login(self, name: &str) -> Option<&'a str> {
        let grant = self.manager.scaling.last.as_ref()?;
        let worker = self.manager.extra_worker()?;
        (worker.name == name
            && worker.panes == 1
            && worker.tell.is_none()
            && !worker.ran
            && grant.at <= self.now
            && self.now < grant.until
            && grant.revision == self.mission.revision
            && grant.brief_revision == self.mission.brief_revision
            && self.headroom(grant.by, Some(name)))
        .then_some(grant.login.as_str())
    }
}
