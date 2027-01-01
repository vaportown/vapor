// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reserve] History suggests a way to scale. Only an accepted
//! manager answer can offer work. Admission is a separate transaction.

use super::*;

#[path = "scaling_quota.rs"]
mod quota;
pub use quota::{Capacity, Windows, capacity};
use vapor_proto::missions::{Disposition, Findings, ObjectiveSummary, Plan, ScaleBy, Scaling};

/// Require a shared subscription meter. A third-party pool has a
/// different curve from the login's weekly forecast.
pub fn supports(model: Family) -> bool {
    vapor_proto::home::Cost::for_family(model) == vapor_proto::home::Cost::Included
        && !model.is_antigravity_third_party()
}

/// Leave the next ordinary run and a near deadline alone.
const MARGIN: Secs = 15 * MINUTE;
/// Make the next choice on new measurements, even if an opening failed.
pub const COOLDOWN: Secs = 30 * MINUTE;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extra {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) offer: Option<Offer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last: Option<Grant>,
}

impl Extra {
    pub(super) fn is_empty(&self) -> bool {
        self.offer.is_none() && self.last.is_none()
    }

    pub fn still_fits(&self, capacity: Capacity) -> bool {
        self.last
            .as_ref()
            .is_some_and(|g| g.reset == capacity.expires && capacity.spacing <= g.spacing)
    }

    pub fn launch_until(&self) -> Option<Secs> {
        self.last.as_ref().map(|g| g.until)
    }

    pub fn last_at(&self) -> Option<Secs> {
        self.last.as_ref().map(|g| g.at)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub by: ScaleBy,
    pub model: Family,
    pub effort: Option<Effort>,
    pub at: Secs,
    until: Secs,
    revision: u64,
    brief_revision: u64,
    brief: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    releasing: Option<String>,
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
    spacing: Secs,
    reset: Secs,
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
        if let Some(g) = &self.scaling.last
            && self
                .extra_worker()
                .is_some_and(|w| stop::worker_busy(w, None))
        {
            return Some(Scaling::Working {
                by: g.by,
                worker: g.worker,
            });
        }
        if let Some(o) = &self.scaling.offer
            && o.revision == m.revision
            && o.brief_revision == m.brief_revision
        {
            return Some(Scaling::Offered {
                by: o.by,
                until: o.until,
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
            || ((m.limit.is_some() || self.plan.target.is_some())
                && week.is_none_or(|w| w.unsure || w.at_least))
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
        let name = format!("w{}", self.scaling.last.as_ref()?.worker);
        self.workers.iter().find(|w| w.name == name && w.optional)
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
        if self.step.manager.scaling.offer.is_some() {
            return Err("Offer one extra assignment per review.".into());
        }
        self.step.manager.scaling.offer = Some(Offer {
            by,
            model,
            effort,
            brief: brief.into(),
            releasing: None,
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
        let step = &mut self.step;
        let Some(o) = &mut step.manager.scaling.offer else {
            return;
        };
        let m = self.view.mission;
        if o.revision != 0 {
            if o.revision != m.revision
                || o.until <= self.view.now
                || step.manager.turn.is_some()
                || step.status != Status::Active
                || step.done
            {
                step.manager.scaling.offer = None;
            } else if let Some(name) = &o.releasing
                && step.lines.is_empty()
                && step.asks.is_empty()
                && let Some(previous) = self.view.manager.workers.iter().find(|w| &w.name == name)
                && let Some(next) = step.manager.workers.iter().find(|w| &w.name == name)
                && matches!(
                    next.stage,
                    Stage::Ended {
                        why: Why::MadeRoom,
                        ..
                    }
                )
                && previous.stage != next.stage
            {
                // The receipt for this one pane advances the revision.
                // A new entry or an edit still cancels the offer.
                o.revision = m.revision.saturating_add(1);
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
            || step
                .manager
                .workers
                .iter()
                .any(|w| w.brief.trim() == o.brief)
            || m.brief.trim() == o.brief
        {
            step.manager.scaling.offer = None;
            return;
        }
        o.until = o.until.min(step.check_at.unwrap_or_default());
        o.revision = m.revision.saturating_add(1 + step.lines.len() as u64);
    }
}

impl<'a> View<'a> {
    /// Pending and running work count against global capacity, including
    /// a start for which Rex has not yet confirmed a session.
    pub fn in_flight(self) -> Option<&'a str> {
        let w = self.manager.extra_worker()?;
        let session = w
            .observed_session()
            .and_then(|id| self.seen.sessions.get(id));
        stop::worker_busy(w, session).then_some(&self.manager.scaling.last.as_ref()?.login)
    }

    pub fn using_extra(self) -> bool {
        self.manager
            .scaling
            .last_at()
            .is_some_and(|at| self.now < at.saturating_add(COOLDOWN))
            || self.in_flight().is_some()
    }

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
            ScaleBy::Parallel => m.max_workers > 1 && matches!(seen.folder, Folder::Own),
            ScaleBy::Earlier => !busy,
        }
    }

    pub fn extra(self) -> Option<&'a Offer> {
        let o = self.manager.scaling.offer.as_ref()?;
        (o.revision == self.mission.revision
            && o.brief_revision == self.mission.brief_revision
            && o.at <= self.now
            && self.now < o.until
            && !self.using_extra()
            && self.headroom(o.by, None)
            && may_hire(&self.mission.models, self.seen.usual, o.model))
        .then_some(o)
    }

    /// At the cap only a completed, read result can release a slot.
    /// Recheck the full forecast after the pane closes. Never queue a
    /// worker while waiting for a place.
    pub fn scale(self, login: &str, capacity: Capacity) -> Option<Step> {
        let o = self.extra()?;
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
            offer.until = offer.until.min(self.now.saturating_add(OPENING));
            work.end(i, Why::MadeRoom);
            return work.finish();
        }
        let name = work.hire(o.model, o.effort, &o.brief, false);
        work.start_workers();
        let manager = &mut work.step.manager;
        let worker = manager.workers.last_mut()?;
        if !matches!(worker.stage, Stage::Opening { asked: false, .. })
            || !work.step.lines.is_empty()
        {
            return None;
        }
        worker.optional = true;
        manager.scaling.offer = None;
        manager.scaling.last = Some(Grant {
            at: self.now,
            until: o.until.min(self.now.saturating_add(OPENING)),
            revision: self.mission.revision.checked_add(2)?,
            brief_revision: o.brief_revision,
            by: o.by,
            worker: manager.hired,
            login: login.into(),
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
