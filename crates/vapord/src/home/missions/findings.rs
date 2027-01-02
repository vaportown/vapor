// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.stop] The audit keeps its original observation. Show the
//! owner's latest disposition only when both ends of the link agree.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use vapor_core::missions::findings::{for_screen, link_state, summary};
use vapor_proto::home::FindingLine;
use wire::{
    Disposition, Findings,
    repairs::{Alert, FollowUp},
};

pub(super) fn links(manager: &str) -> Vec<String> {
    Manager::decode(manager)
        .unwrap_or_default()
        .findings
        .into_values()
        .flat_map(|f| f.to.into_iter().chain(f.from))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

type Links = BTreeMap<String, MissionState>;
pub(super) type Records = (Status, Findings, FollowUp);

#[derive(Default)]
pub(super) struct Reports(BTreeMap<String, (MissionState, Findings, FollowUp)>);

impl Reports {
    pub(super) fn remember(
        &mut self,
        id: &str,
        state: MissionState,
        (status, items, mut follow_up): Records,
    ) {
        // A completed pass can still be on an active schedule. Conversely
        // a paused manager may show NeedsYou. Only the schedule tells us
        // whether a saved review time is a promise we can display.
        if status != Status::Active {
            for (key, progress) in &mut follow_up.progress {
                progress.review_at = None;
                if items.get(key).is_some_and(|item| item.to.is_some()) {
                    progress.alert = None;
                }
            }
            for (key, item) in &items {
                if item.state == Disposition::Open
                    && item.to.is_none()
                    && item.priority <= wire::Priority::P1
                {
                    follow_up.progress.entry(key.clone()).or_default().alert = Some(Alert::Stopped);
                }
            }
        }
        if !items.is_empty() || !follow_up.is_empty() {
            self.0.insert(id.to_owned(), (state, items, follow_up));
        }
    }

    /// The screen omits old archives. Read one only when a visible row
    /// has a receipt for it. No schedule or log is needed to show its state.
    pub(super) fn include_archives(&mut self, older: &[&Listed]) {
        if self.0.is_empty() || older.is_empty() {
            return;
        }
        let linked: BTreeSet<_> = self
            .0
            .values()
            .flat_map(|(_, items, _)| items.values())
            .flat_map(|f| f.from.iter().chain(&f.to))
            .cloned()
            .collect();
        for old in older {
            if linked.contains(&old.mission.id)
                && let Ok(manager) = Manager::decode(&old.manager)
            {
                self.remember(
                    &old.mission.id,
                    MissionState::Archived,
                    (Status::Archived, manager.findings, manager.follow_up),
                );
            }
        }
    }

    pub(super) fn for_mission(&self, id: &str) -> (Findings, Links, FollowUp) {
        let Some((_, items, follow_up)) = self.0.get(id) else {
            return Default::default();
        };
        let mut links = Links::new();
        let mut items = items.clone();
        let mut follow_up = follow_up.clone();
        for (key, item) in &mut items {
            // A stopped owner's receipt describes a past transfer. The
            // original report always points directly to the current owner.
            if item.state == Disposition::Transferred {
                for id in [&item.from, &item.to].into_iter().flatten() {
                    if let Some((state, _, _)) = self.0.get(id) {
                        links.insert(id.clone(), *state);
                    }
                }
                continue;
            }
            if let Some(to) = &item.to {
                if let Some((state, other, book)) = self.0.get(to)
                    && let Some(owned) =
                        vapor_core::missions::repairs::confirmed(id, item, to, other.get(key))
                {
                    item.state = owned.state;
                    item.detail.clone_from(&owned.detail);
                    let source = follow_up.progress.get(key);
                    let mut progress = book.progress.get(key).cloned().unwrap_or_default();
                    if owned.state == Disposition::Open {
                        let early = source.and_then(|p| p.review_at);
                        if progress.alert != Some(Alert::Stopped) {
                            progress.alert = source.and_then(|p| p.alert).or(progress.alert);
                        }
                        progress.review_at = early.into_iter().chain(progress.review_at).min();
                    } else {
                        progress.review_at = None;
                        progress.stalled = false;
                        progress.alert = None;
                    }
                    follow_up.progress.insert(key.clone(), progress);
                    links.insert(to.clone(), *state);
                } else {
                    item.state = Disposition::Open;
                    follow_up.progress.entry(key.clone()).or_default().alert =
                        Some(Alert::MissingReceipt);
                    item.detail = "Check the receiving mission. Its result is unavailable.".into();
                }
            } else if let Some(from) = &item.from {
                // The report can be hidden by the archive filter. A
                // second key linking the same missions is no proof.
                if let Some((state, original, _)) = self.0.get(from)
                    && let Some(sent) = original.get(key)
                    && vapor_core::missions::repairs::confirmed(from, sent, id, Some(item))
                        .is_some()
                {
                    links.insert(from.clone(), *state);
                } else {
                    follow_up.progress.entry(key.clone()).or_default().alert =
                        Some(Alert::MissingReceipt);
                }
            }
        }
        (items, links, follow_up)
    }

    pub(super) fn summary(&self, id: &str) -> Vec<FindingLine> {
        let (items, links, follow_up) = self.for_mission(id);
        if items.is_empty() {
            return Vec::new();
        }
        let plain = |text| FindingLine {
            repair_status: None,
            text,
            mission: None,
        };
        let mut pairs = BTreeSet::new();
        for item in items.values() {
            if let Some(to) = &item.to {
                let label = if item.state == Disposition::Transferred {
                    "Sent to"
                } else {
                    "Owner"
                };
                pairs.insert((label, to));
            }
            if let Some(from) = &item.from {
                pairs.insert(("Report", from));
            }
        }
        let count = pairs.len();
        // With no owner to bring forward, keep the counts together in
        // the same order as the snapshot from the day the brief ended.
        let (current, outcomes) = if count == 0 {
            (summary(&items), None)
        } else {
            for_screen(&items)
        };
        let mut lines = vec![plain(format!("Current findings · {current}"))];
        if let Some(counts) = vapor_core::missions::repairs::totals(&items, &follow_up) {
            lines[0].repair_status = vapor_core::missions::repairs::headline(counts);
            let review = counts.needs_review;
            if review.p0 + review.p1 > 0 {
                lines.push(plain(format!(
                    "Check repairs · {} P0, {} P1",
                    review.p0, review.p1
                )));
            }
        }
        for (kind, other) in pairs.into_iter().take(4) {
            lines.push(FindingLine {
                repair_status: None,
                text: format!("{kind} {other} · {}", link_state(links.get(other))),
                mission: links.contains_key(other).then(|| other.clone()),
            });
        }
        if count > 4 {
            lines.push(plain(format!("{} more linked missions", count - 4)));
        }
        if let Some(outcomes) = outcomes {
            lines.push(plain(outcomes));
        }
        // [missions.stop] Name the most urgent follow-ups in the report.
        // Keep reproduction steps and the full list in the command below.
        if matches!(self.0.get(id), Some((MissionState::Done, _, _))) {
            let mut pending: Vec<_> = items
                .values()
                .filter(|item| item.state == Disposition::Reported && item.to.is_none())
                .collect();
            pending.sort_by_key(|item| item.priority);
            for item in pending.iter().take(2) {
                lines.push(plain(format!(
                    "Unassigned · {:?} {}",
                    item.priority, item.title
                )));
            }
            if !pending.is_empty() {
                lines.push(plain(
                    "Open chat to plan repairs for unassigned findings.".into(),
                ));
            }
        }
        lines.push(plain(format!("Details · vapor mission show {id}")));
        lines
    }
}

pub(crate) fn route(
    db: &VaporStore,
    from: &str,
    to: &str,
    prefix: &str,
    action: wire::repairs::RouteAction,
    now: Secs,
) -> Result<(wire::Reply, bool), String> {
    use wire::repairs::RouteAction;
    if ![from, to]
        .iter()
        .all(|id| id.starts_with("m-") && vapor_proto::watches::valid_name(id))
    {
        return Err("Give both mission IDs from vapor mission list.".into());
    }
    db.repair_route(from, to, prefix, action, now, |(report, a), (owner, b)| {
        let mut source = Manager::decode(a)?;
        let before = source.follow_up.routes.clone();
        let mut eligible = Vec::new();
        let mut held = Vec::new();
        if action == RouteAction::Remove {
            source.remove_route(prefix, to)?;
        } else {
            let target = Manager::decode(b)?;
            source.set_route(report, owner, &target, prefix, now)?;
            for (key, alert) in source.offers(report, owner, &target, now) {
                if prefix != "*" && !key.starts_with(prefix) {
                    continue;
                }
                if let Some(reason) = alert {
                    held.push((key, reason));
                } else {
                    eligible.push(key);
                }
            }
        }
        let save = (source.follow_up.routes != before).then(|| source.json());
        Ok((
            wire::Reply::Route {
                from: from.into(),
                to: to.into(),
                prefix: prefix.into(),
                action,
                eligible,
                held,
            },
            save,
        ))
    })
}
