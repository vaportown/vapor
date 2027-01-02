// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.recover] Follow urgent work on the manager's clock. Changes
//! in the worker schedule or the wording of a report cannot defer review.

use super::*;
use vapor_proto::missions::repairs::{
    Alert, FollowUp, Progress, RepairTotals, Route, Stage as RepairStage,
};
use vapor_proto::missions::{Disposition, Finding, FindingTotals, Findings, Priority};
use vapor_proto::watches::valid_name;

fn interval(item: &Finding) -> Option<Secs> {
    match item.priority {
        Priority::P0 => Some(HOUR),
        Priority::P1 => Some(DAY),
        _ => None,
    }
}

fn pending(item: &Finding) -> bool {
    matches!(item.state, Disposition::Reported | Disposition::Open) && item.to.is_none()
}

pub fn headline(counts: RepairTotals) -> Option<String> {
    let word = |n: u32| {
        if n == 1 {
            "needs review"
        } else {
            "need review"
        }
    };
    let mut first_open = None;
    for (priority, unassigned, review, open) in [
        (
            "P0",
            counts.unassigned.p0,
            counts.needs_review.p0,
            counts.open.p0,
        ),
        (
            "P1",
            counts.unassigned.p1,
            counts.needs_review.p1,
            counts.open.p1,
        ),
    ] {
        if unassigned > 0 {
            return Some(format!("{unassigned} {priority} unassigned"));
        }
        if review > 0 {
            return Some(format!("{review} {priority} {}", word(review)));
        }
        if open > 0 && first_open.is_none() {
            first_open = Some((priority, open));
        }
    }
    first_open.map(|(priority, count)| format!("{count} {priority} open"))
}

pub fn totals(items: &Findings, follow_up: &FollowUp) -> Option<RepairTotals> {
    let mut counts = RepairTotals::default();
    for (key, item) in items {
        let add = |count: &mut FindingTotals| match item.priority {
            Priority::P0 => count.p0 += 1,
            Priority::P1 => count.p1 += 1,
            _ => {}
        };
        match item.state {
            Disposition::Reported if item.to.is_none() => add(&mut counts.unassigned),
            Disposition::Reported | Disposition::Open => add(&mut counts.open),
            Disposition::Deferred => add(&mut counts.deferred),
            Disposition::Verified => add(&mut counts.verified),
            Disposition::Transferred => continue,
        }
        if matches!(item.state, Disposition::Reported | Disposition::Open)
            && follow_up
                .progress
                .get(key)
                .is_some_and(|p| p.stalled || p.alert.is_some())
        {
            add(&mut counts.needs_review);
        }
    }
    (counts != RepairTotals::default()).then_some(counts)
}

fn check_clock(progress: &mut Progress, now: Secs, period: Secs) {
    // Import undated work once. Never present install time as
    // the date the problem was first observed.
    progress.review_at.get_or_insert(now);
    progress.stalled = progress
        .stage_at
        .or(progress.since)
        .is_none_or(|at| now >= at.saturating_add(period));
}

impl Manager {
    pub(super) fn changed_disposition(&mut self, key: &str, now: Secs) {
        let item = &self.findings[key];
        if pending(item) {
            if let Some(period) = interval(item) {
                self.follow_up.progress.insert(
                    key.to_owned(),
                    Progress {
                        since: Some(now),
                        review_at: Some(now.saturating_add(period)),
                        ..Progress::default()
                    },
                );
            } else {
                self.follow_up.progress.remove(key);
            }
        } else if let Some(progress) = self.follow_up.progress.get_mut(key) {
            progress.review_at = None;
            progress.stalled = false;
            progress.alert_reviewed_at = None;
            progress.alert = None;
        }
    }

    // None means that the reporting mission accepted its own finding.
    // A stopped report or owner can predate repair clocks entirely.
    pub(super) fn accepted_repair(&mut self, key: &str, previous: Option<&Manager>, now: Secs) {
        if let Some(old) = previous.and_then(|m| m.follow_up.progress.get(key)) {
            self.follow_up.progress.insert(key.into(), old.clone());
        }
        if let Some(period) = interval(&self.findings[key]) {
            let progress = self.follow_up.progress.entry(key.into()).or_default();
            check_clock(progress, now, period);
            progress.review_at = progress
                .review_at
                .map(|at| at.min(now.saturating_add(period)));
            // Recheck route and PR alerts in the new owner's context.
            progress.alert = None;
            progress.alert_reviewed_at = None;
        }
    }

    pub(super) fn check_repairs(&mut self, now: Secs) {
        for (key, item) in &self.findings {
            if let Some(period) = interval(item)
                && pending(item)
            {
                let progress = self.follow_up.progress.entry(key.clone()).or_default();
                check_clock(progress, now, period);
            }
        }
    }

    pub fn repair_deadline(&self) -> Option<Secs> {
        self.follow_up
            .progress
            .values()
            .filter_map(|p| p.review_at)
            .min()
    }

    pub(super) fn reviewed_repairs(&mut self, started: Secs, now: Secs) {
        // Only charge a review for work already due in this snapshot.
        // A failed or rejected answer takes no effect.
        for (key, progress) in &mut self.follow_up.progress {
            if progress.review_at.is_some_and(|due| due <= started) {
                if progress.alert.is_some() {
                    progress.alert_reviewed_at = Some(now);
                }
                progress.review_at = self
                    .findings
                    .get(key)
                    .and_then(interval)
                    .map(|period| now.saturating_add(period));
            }
        }
    }

    pub(super) fn record_repair(
        &mut self,
        by: &Author,
        key: &str,
        stage: RepairStage,
        detail: &str,
        pr: Option<&str>,
        now: Secs,
    ) -> Result<Option<String>, String> {
        if !matches!(by, Author::Person | Author::Chat | Author::Manager) {
            return Err("Only the person, mission chat, or manager can update a repair.".into());
        }
        let item = self
            .findings
            .get_mut(key)
            .filter(|f| f.state == Disposition::Open && f.to.is_none())
            .ok_or("Update an open finding in the mission that owns it.")?;
        let detail = findings::words(detail, 512)?;
        let url = pr
            .map(|raw| {
                crate::forge::parse_change_request_url(raw, None)
                    .ok()
                    .filter(|p| {
                        raw.len() <= 320
                            && raw.eq_ignore_ascii_case(&p.url)
                            && redact_secrets(&p.url) == p.url
                    })
                    .map(|p| p.url)
                    .ok_or("Give a full HTTPS pull request URL without parameters.")
            })
            .transpose()?;
        let progress = self.follow_up.progress.entry(key.to_owned()).or_default();
        let changed_pr = url.is_some() && url != progress.pr;
        if progress.stage == Some(stage) && item.detail == detail && !changed_pr {
            return Ok(None);
        }
        if progress.stage != Some(stage) || changed_pr {
            progress.stage_at = Some(now);
            progress.stalled = false;
        }
        progress.stage = Some(stage);
        if changed_pr {
            progress.pr = url;
            progress.alert = None;
        }
        item.detail = detail;
        let link = progress
            .pr
            .as_ref()
            .map(|url| format!(" · {url}"))
            .unwrap_or_default();
        Ok(Some(format!(
            "Repair {key} · {}{link} · {}",
            stage.name(),
            item.detail
        )))
    }
}

const MAX_ROUTES: usize = 16;

fn accepts(prefix: &str, key: &str) -> bool {
    prefix == "*" || (valid_name(prefix) && key.starts_with(prefix))
}

pub fn route_for<'a>(book: &'a FollowUp, key: &str) -> Option<&'a Route> {
    let mut matching = book
        .routes
        .iter()
        .filter(|(prefix, _)| accepts(prefix, key));
    let (_, rule) = matching.next()?;
    matching.next().is_none().then_some(rule)
}

fn available(mission: &MissionRecord, manager: &Manager, now: Secs) -> bool {
    mission.active_for_handoff()
        && !manager.plan.notify_only
        && !manager.blocks_assignments(now)
        && manager.stop.asked.is_none()
        && manager.stop.outcome.is_none()
        && !mission.auto_stop.is_some_and(|policy| {
            policy.expired(now) || policy.max_checks.is_some_and(|n| manager.stop.checks >= n)
        })
}

impl Manager {
    pub fn set_route(
        &mut self,
        report: &MissionRecord,
        owner: &MissionRecord,
        target: &Manager,
        prefix: &str,
        now: Secs,
    ) -> Result<(), String> {
        if report.id == owner.id {
            return Err("Choose a different mission for repairs.".into());
        }
        if prefix != "*" && (!valid_name(prefix) || redact_secrets(prefix) != prefix) {
            return Err("Choose a finding key prefix without secrets, or use --all.".into());
        }
        if !available(report, self, now) || !available(owner, target, now) {
            return Err("Choose two active missions with managers and time left to work.".into());
        }
        let routes = &mut self.follow_up.routes;
        if routes.iter().any(|(other, route)| {
            (other != prefix || route.to != owner.id)
                && (accepts(prefix, other) || accepts(other, prefix))
        }) {
            return Err("Remove the overlapping route before accepting this one.".into());
        }
        if !routes.contains_key(prefix) && routes.len() >= MAX_ROUTES {
            return Err(format!(
                "A report can keep up to {MAX_ROUTES} repair routes."
            ));
        }
        routes.insert(
            prefix.into(),
            Route {
                to: owner.id.clone(),
                report_brief: report.brief_revision,
                repair_brief: owner.brief_revision,
            },
        );
        Ok(())
    }

    pub fn remove_route(&mut self, prefix: &str, to: &str) -> Result<(), String> {
        let routes = &mut self.follow_up.routes;
        if routes.get(prefix).is_some_and(|route| route.to != to) {
            return Err("Check the mission that accepts this prefix.".into());
        }
        routes.remove(prefix);
        Ok(())
    }

    pub fn receiving(&self, key: &str) -> Option<&Route> {
        let item = self.findings.get(key)?;
        if item.state != Disposition::Reported
            || item.to.is_some()
            || item.from.is_some()
            || interval(item).is_none()
        {
            return None;
        }
        route_for(&self.follow_up, key)
    }

    /// The scheduler repeats this decision under the writer lock. A key
    /// collision or a changed brief leaves independent findings eligible.
    pub fn offers(
        &self,
        report: &MissionRecord,
        owner: &MissionRecord,
        target: &Manager,
        now: Secs,
    ) -> Vec<(String, Option<Alert>)> {
        let mut keys: Vec<_> = self
            .findings
            .iter()
            .filter_map(|(key, item)| {
                let rule = self.receiving(key)?;
                (rule.to == owner.id).then_some((item.priority, key, rule))
            })
            .collect();
        keys.sort_by_key(|(priority, key, _)| (*priority, *key));
        let mut room = findings::MAX_FINDINGS.saturating_sub(target.findings.len());
        keys.into_iter()
            .map(|(_, key, route)| {
                let alert = if route.report_brief != report.brief_revision
                    || route.repair_brief != owner.brief_revision
                {
                    Some(Alert::ChangedBrief)
                } else if report.id == owner.id
                    || !available(report, self, now)
                    || !available(owner, target, now)
                {
                    Some(Alert::Stopped)
                } else if target.findings.contains_key(key) {
                    Some(Alert::Collision)
                } else if room == 0 {
                    Some(Alert::Full)
                } else {
                    room -= 1;
                    None
                };
                (key.clone(), alert)
            })
            .collect()
    }

    pub fn accept_routed(
        &mut self,
        report: &MissionRecord,
        target: &mut Manager,
        owner: &MissionRecord,
        now: Secs,
    ) -> Result<Vec<String>, String> {
        if self.turn.is_some() || target.turn.is_some() {
            return Ok(Vec::new());
        }
        let keys: Vec<_> = self
            .offers(report, owner, target, now)
            .into_iter()
            .filter_map(|(key, held)| held.is_none().then_some(key))
            .collect();
        if keys.is_empty() {
            return Ok(keys);
        }
        findings::take(self, report, target, owner, None, &keys, now)
    }
}

/// A valid receipt matches this finding, not just the two missions.
pub fn confirmed<'a>(
    report: &str,
    item: &Finding,
    owner: &str,
    received: Option<&'a Finding>,
) -> Option<&'a Finding> {
    received.filter(|f| {
        item.state == Disposition::Reported
            && item.from.is_none()
            && item.to.as_deref() == Some(owner)
            && f.from.as_deref() == Some(report)
            && f.to.is_none()
            && item.title == f.title
            && item.priority == f.priority
            && !matches!(f.state, Disposition::Reported | Disposition::Transferred)
    })
}

/// The reporting manager learns what happened without taking in the
/// receiver's evidence, folder, or PR URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub state: Disposition,
    pub stage: Option<RepairStage>,
    pub alert: Option<Alert>,
}

/// Once accepted, an unavailable owner needs investigation. Never offer
/// that key to a second mission or reopen a verified result.
pub fn owner_alert(
    report: &str,
    item: &Finding,
    owner: Option<(&MissionRecord, &Manager)>,
    key: &str,
    now: Secs,
    held: bool,
) -> Option<Alert> {
    let Some((mission, manager)) = owner else {
        return Some(Alert::Unavailable);
    };
    let Some(owned) = confirmed(report, item, &mission.id, manager.findings.get(key)) else {
        return Some(Alert::MissingReceipt);
    };
    if owned.state != Disposition::Open {
        return None;
    }
    if held {
        return Some(Alert::Unavailable);
    }
    if !available(mission, manager, now) {
        return Some(Alert::Stopped);
    }
    let last = manager
        .follow_up
        .progress
        .get(key)
        .and_then(|p| p.stage_at.or(p.since));
    let period = interval(item)?;
    last.is_none_or(|t| now >= t.saturating_add(period))
        .then_some(Alert::StalledOwner)
}

/// Use only observations already present in Vapor's local pull request
/// tracker. A merge needs verification by the owner.
pub fn pr_alert(record: Option<&vapor_proto::TrackedPrRecord>, now: Secs) -> Option<Alert> {
    use vapor_proto::TrackedPrAction as Action;
    let Some(pr) = record else {
        return Some(Alert::Untracked);
    };
    match pr.state.as_str() {
        "merged" => Some(Alert::Merged),
        "closed" => Some(Alert::Closed),
        "open" if pr.conflicting || pr.last_action == Action::Conflict => Some(Alert::Conflict),
        "open" if pr.checks_failed || pr.last_action == Action::ChecksFailed => {
            Some(Alert::ChecksFailed)
        }
        "open" if pr.last_action == Action::ActionRequired => Some(Alert::ActionRequired),
        "open"
            if pr.last_action == Action::Stale || now >= pr.updated_at_secs.saturating_add(DAY) =>
        {
            Some(Alert::Stale)
        }
        "open" if pr.last_action == Action::ReviewRequested => Some(Alert::ReviewRequested),
        "open" if !pr.is_draft && pr.last_action == Action::ReadyToMerge => Some(Alert::Ready),
        "open" => None,
        _ => Some(Alert::Untracked),
    }
}

impl View<'_> {
    /// Only the current revision may consume an observation. Check for
    /// changes before making a step so a steady alert doesn't churn the log.
    pub fn repair_alerts(
        self,
        revision: u64,
        alerts: &BTreeMap<String, Option<Alert>>,
    ) -> Option<Step> {
        if self.mission.revision != revision
            || self.mission.status != Status::Active
            || self.manager.turn.is_some()
            || self.manager.blocks_assignments(self.now)
        {
            return None;
        }
        let mut work = Work::new(self);
        for (key, &alert) in alerts {
            let Some(item) = self.manager.findings.get(key) else {
                continue;
            };
            if interval(item).is_none()
                || !matches!(item.state, Disposition::Reported | Disposition::Open)
            {
                continue;
            }
            if self
                .manager
                .follow_up
                .progress
                .get(key)
                .and_then(|p| p.alert)
                == alert
            {
                continue;
            }
            let progress = work
                .step
                .manager
                .follow_up
                .progress
                .entry(key.clone())
                .or_default();
            progress.alert = alert;
            if alert.is_some() {
                // A flapping check can change every poll. Give the manager
                // one early look per quarter hour, never moving a due review.
                let next = progress.alert_reviewed_at.map_or(self.now, |last| {
                    self.now.max(last.saturating_add(15 * MINUTE))
                });
                progress.review_at = Some(progress.review_at.map_or(next, |at| at.min(next)));
            } else if !pending(item) {
                progress.review_at = None;
            }
        }
        if work.step.manager.follow_up == self.manager.follow_up {
            return None;
        }
        work.finish()
    }
}
