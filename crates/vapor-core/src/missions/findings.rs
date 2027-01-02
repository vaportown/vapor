// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.stop] An observation is separate from the authority to repair it.
//! These records outlive the objective list, plan replacements, and the log window.

use super::*;
use vapor_proto::missions::{Disposition, Finding, FindingTotals, Findings, Priority};
use vapor_proto::watches::valid_name;

pub const MAX_FINDINGS: usize = 128;

pub fn earlier_count(expected: FindingTotals) -> String {
    format!(
        "Earlier report awaiting reconciliation · {} P0 and {} P1",
        expected.p0, expected.p1
    )
}

pub fn totals(items: &Findings) -> FindingTotals {
    let mut totals = FindingTotals::default();
    for item in items.values() {
        match item.priority {
            Priority::P0 => totals.p0 += 1,
            Priority::P1 => totals.p1 += 1,
            Priority::P2 | Priority::P3 => {}
        }
    }
    totals
}

pub fn label(state: Disposition) -> &'static str {
    match state {
        Disposition::Reported => "unassigned",
        Disposition::Open => "open",
        Disposition::Deferred => "deferred",
        Disposition::Verified => "verified",
        Disposition::Transferred => "transferred",
    }
}

pub fn link_state(state: Option<&MissionState>) -> &'static str {
    match state {
        Some(MissionState::Done) => "brief complete",
        Some(MissionState::Paused) => "paused",
        Some(MissionState::Archived) => "archived",
        Some(MissionState::Working) => "working",
        Some(MissionState::NeedsYou) => "needs you",
        Some(MissionState::WaitingForUsage { .. }) => "waiting for usage",
        Some(MissionState::Resting) => "active",
        None => "unavailable",
    }
}

pub fn summary(items: &Findings) -> String {
    describe(items, false).0
}

/// On a narrow screen, give pending priorities and the owner's name
/// the first three rows. Resolved work follows those rows.
pub fn for_screen(items: &Findings) -> (String, Option<String>) {
    describe(items, true)
}

fn describe(items: &Findings, compact: bool) -> (String, Option<String>) {
    use Disposition::*;
    let mut parts = Vec::new();
    let mut outcomes = Vec::new();
    for state in [Reported, Open, Deferred, Verified, Transferred] {
        let count = items
            .values()
            .filter(|item| item.state == state && !(state == Reported && item.to.is_some()))
            .count();
        if count > 0 {
            let words = format!("{count} {}", label(state));
            if compact && !matches!(state, Reported | Open) {
                outcomes.push(words);
            } else {
                parts.push(words);
            }
        }
    }
    // The dated report can predate any later change to the receiving
    // mission. Do not infer its progress from the assignment alone.
    let assigned = items
        .values()
        .filter(|f| f.state == Reported && f.to.is_some())
        .count();
    if assigned > 0 {
        parts.push(format!("{assigned} assigned"));
    }
    if parts.is_empty() {
        parts.append(&mut outcomes);
    }
    let mut result = parts.join(", ");
    let mut pending = Vec::new();
    for priority in [Priority::P0, Priority::P1] {
        let count = items
            .values()
            .filter(|f| {
                f.priority == priority && (f.state == Open || f.state == Reported && f.to.is_none())
            })
            .count();
        if count > 0 {
            pending.push(format!("{count} {priority:?}"));
        }
    }
    if !pending.is_empty() {
        result.push_str(&format!(" · {} pending", pending.join(", ")));
    }
    (result, (!outcomes.is_empty()).then(|| outcomes.join(", ")))
}

pub(super) fn words(input: &str, max: usize) -> Result<String, String> {
    let text = one_line(input);
    if text.trim().is_empty() || text.len() > max {
        return Err(format!("Give 1 to {max} bytes of text for this finding."));
    }
    if redact_secrets(&text) != text {
        return Err("Remove possible secrets from the finding.".into());
    }
    Ok(text)
}

impl Manager {
    /// Unrecorded findings can span several answers. A shorter log or an
    /// interrupted batch cannot silently reduce a priority's earlier count.
    pub(super) fn reconcile(&mut self, answer: &ManagerAnswer) -> Option<String> {
        let saved = totals(&self.findings);
        let earlier = self.expected_findings.unwrap_or_default();
        let told = answer.totals.unwrap_or_default();
        let expected = FindingTotals {
            p0: told.p0.max(earlier.p0),
            p1: told.p1.max(earlier.p1),
        };
        self.expected_findings =
            (saved.p0 < expected.p0 || saved.p1 < expected.p1).then_some(expected);
        if !answer.done {
            return None;
        }
        if self.expected_findings.is_some() {
            return Some(format!(
                "Reported {} P0 and {} P1. Recorded {} P0 and {} P1. Record the missing findings or explain the correction.",
                expected.p0, expected.p1, saved.p0, saved.p1
            ));
        }
        (answer.totals != Some(saved)).then(|| {
            format!(
                "Recorded {} P0 and {} P1. Reconcile both totals before completing the brief.",
                saved.p0, saved.p1
            )
        })
    }

    pub(super) fn correct_count(&mut self, by: &Author, reason: &str) -> Result<String, String> {
        if *by != Author::Manager {
            return Err("Only the manager can correct its report count.".into());
        }
        let reason = words(reason, 512)?;
        let old = self
            .expected_findings
            .take()
            .ok_or("No missing findings to recount.")?;
        Ok(format!(
            "Recounted a report of {} P0 and {} P1. {reason}",
            old.p0, old.p1
        ))
    }

    pub(super) fn record_finding(
        &mut self,
        by: &Author,
        key: &str,
        priority: Option<Priority>,
        title: Option<&str>,
        state: Disposition,
        detail: &str,
    ) -> Result<Option<String>, String> {
        if !matches!(by, Author::Person | Author::Chat | Author::Manager) {
            return Err("Only the person, mission chat, or manager can record findings.".into());
        }
        if state == Disposition::Transferred {
            return Err("Use vapor mission take to transfer a finding.".into());
        }
        if state == Disposition::Open && self.plan.notify_only {
            return Err("Choose a mission with a manager to own this repair.".into());
        }
        if !valid_name(key) || redact_secrets(key) != key {
            return Err("Choose a short finding key without secrets.".into());
        }
        let detail = words(detail, 512)?;
        let title = title.map(|s| words(s, 160)).transpose()?;
        if let Some(previous) = self.findings.get_mut(key) {
            if let Some(to) = &previous.to {
                return Err(format!("Mission {to} owns this finding. Update it there."));
            }
            if priority.is_some_and(|p| p != previous.priority)
                || title.is_some_and(|t| t != previous.title)
            {
                return Err(
                    "That key names a different finding. Check the priority and title.".into(),
                );
            }
            if state == Disposition::Reported && previous.state != Disposition::Reported {
                return Err(
                    "Keep the finding open, verify it, or give a reason to defer it.".into(),
                );
            }
            if previous.state == state && previous.detail == detail {
                return Ok(None);
            }
            previous.state = state;
            previous.detail = detail;
        } else {
            if self.findings.len() >= MAX_FINDINGS {
                return Err(format!(
                    "This mission has {MAX_FINDINGS} findings. Keep additional findings in the report."
                ));
            }
            self.findings.insert(
                key.into(),
                Finding {
                    priority: priority.ok_or("Give the new finding a priority from P0 to P3.")?,
                    title: title.ok_or("Give the new finding a title.")?,
                    state,
                    detail,
                    from: None,
                    to: None,
                },
            );
        }
        let item = &self.findings[key];
        Ok(Some(format!(
            "{:?} {key} · {} · {} · {}",
            item.priority,
            item.title,
            label(state),
            item.detail
        )))
    }
}

/// The caller saves all rows or none. Replaying a receipt cannot reopen
/// work, even if it has since been verified.
pub fn take(
    source: &mut Manager,
    report: &MissionRecord,
    target: &mut Manager,
    owner: &MissionRecord,
    mut previous: Option<(&str, &mut Manager)>,
    keys: &[String],
    now: Secs,
) -> Result<Vec<String>, String> {
    let source_id = report.id.as_str();
    let target_id = owner.id.as_str();
    if source_id == target_id || !(1..=MAX_FINDINGS).contains(&keys.len()) {
        return Err("Choose findings from another mission.".into());
    }
    let expected = previous.as_ref().map(|(id, _)| *id);
    if matches!(expected, Some(id) if id == source_id || id == target_id) {
        return Err("Choose a different mission to take over the repairs.".into());
    }
    let mut taken = Vec::new();
    let mut unique = BTreeSet::new();
    for key in keys {
        if !valid_name(key) || !unique.insert(key) {
            return Err("Give each finding key once.".into());
        }
        let item = source
            .findings
            .get(key)
            .ok_or("Check the source mission and finding keys.")?;
        let matches_report = |f: &Finding| {
            f.from.as_deref() == Some(source_id)
                && f.to.is_none()
                && f.priority == item.priority
                && f.title == item.title
        };
        if item.to.as_deref() == Some(target_id)
            && target.findings.get(key).is_some_and(matches_report)
        {
            continue;
        }
        if item.state != Disposition::Reported
            || item.to.as_deref() != expected
            || item.from.is_some()
        {
            return Err(format!("Finding {key} is not available for assignment."));
        }
        if let Some((_, old)) = &previous
            && !old
                .findings
                .get(key)
                .is_some_and(|f| matches_report(f) && f.state == Disposition::Open)
        {
            return Err(format!("Check the open finding {key} and its owner."));
        }
        if target.findings.contains_key(key) {
            return Err(format!(
                "The receiving mission already has a finding named {key}."
            ));
        }
        taken.push(key.clone());
    }
    if !taken.is_empty() && target.plan.notify_only {
        return Err("Choose a mission with a manager to own this repair.".into());
    }
    if !taken.is_empty()
        && let Some((_, old)) = &previous
        && (old.turn.is_some() || old.workers.iter().any(|w| stop::worker_busy(w, None)))
    {
        return Err(
            "Check the previous owner's unfinished assignments before transferring repairs.".into(),
        );
    }
    if target.findings.len() + taken.len() > MAX_FINDINGS {
        return Err(format!("A mission can keep up to {MAX_FINDINGS} findings."));
    }
    for key in &taken {
        let item = source.findings.get_mut(key).expect("validated finding");
        let mut owned = Finding {
            state: Disposition::Open,
            from: Some(source_id.into()),
            to: None,
            ..item.clone()
        };
        if let Some((_, old)) = &mut previous {
            let old = old.findings.get_mut(key).expect("validated owner");
            owned.detail.clone_from(&old.detail);
            old.state = Disposition::Transferred;
            old.to = Some(target_id.into());
            old.detail = format!("Sent to {target_id}. Check {source_id} for the current owner.");
        }
        target.findings.insert(key.clone(), owned);
        item.to = Some(target_id.into());
        target.changed_disposition(key, now);
        if let Some((_, old)) = &mut previous {
            target.inherit_repair(key, old);
            old.changed_disposition(key, now);
        } else {
            target.inherit_repair(key, source);
        }
        source.changed_disposition(key, now);
    }
    if !taken.is_empty() {
        if report.status == Status::Active {
            source.done = 0;
            source.request_check(report, now);
        }
        target.done = 0;
        target.request_check(owner, now);
        if target.stop.outcome == Some(StopOutcome::Finished) {
            target.stop.outcome = None;
        }
    }
    Ok(taken)
}
