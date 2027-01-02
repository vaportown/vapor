// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.stop] Inspect local receipts and explicit PR links before
//! deciding which managers to wake. Never ask a forge or start a worker here.

use super::*;
use std::collections::BTreeSet;
use vapor_core::missions::repairs::{confirmed, owner_alert, pr_alert};
use vapor_proto::missions::{Disposition, Priority, repairs::Alert};
use vapor_store::missions::Handoff;

impl Desk {
    pub(super) fn follow_repairs(
        &self,
        db: &VaporStore,
        all: &[(MissionRecord, Option<Manager>)],
        held: impl Fn(&str) -> bool,
        clock: Clock,
    ) {
        if !all.iter().any(|(mission, m)| {
            mission.status == Status::Active && m.as_ref().is_some_and(|m| !m.findings.is_empty())
        }) {
            return;
        }
        // Keep the same decoded snapshot for ordering, eligibility, and
        // alerts. An undecodable owner counts as unavailable.
        let mut records: BTreeMap<_, _> = all
            .iter()
            .filter_map(|(mission, m)| Some((mission.id.as_str(), (mission, m.as_ref()?))))
            .collect();
        // The normal sweep omits quiet archives. A verified repair must
        // stay verified after archiving the receiving mission.
        let missing: BTreeSet<_> = records
            .values()
            .filter(|(m, _)| m.status == Status::Active)
            .flat_map(|(_, manager)| {
                manager
                    .findings
                    .values()
                    .flat_map(|f| f.from.iter().chain(&f.to))
            })
            .filter(|to| !records.contains_key(to.as_str()))
            .cloned()
            .collect();
        let mut archived = Vec::new();
        for id in missing {
            if let Ok(Some(m)) = db.managed_mission(&id)
                && m.mission.status != Status::Active
                && let Ok(manager) = Manager::decode(&m.manager)
            {
                archived.push((m.mission, manager));
            }
        }
        for (mission, manager) in &archived {
            records.insert(mission.id.as_str(), (mission, manager));
        }
        let mut prs = BTreeMap::new();
        for &(source, manager) in records.values() {
            if source.status != Status::Active
                || manager.findings.is_empty()
                || manager.turn.is_some()
                || held(&source.id)
                || manager.blocks_assignments(clock.now)
            {
                continue;
            }
            let mut alerts = BTreeMap::new();
            let mut destinations = BTreeSet::new();
            for (key, item) in &manager.findings {
                if item.priority > Priority::P1 {
                    continue;
                }
                let alert = match item.state {
                    Disposition::Reported if item.to.is_some() => {
                        let pair = item.to.as_deref().and_then(|id| records.get(id)).copied();
                        let blocked = item.to.as_deref().is_some_and(&held);
                        owner_alert(&source.id, item, pair, key, clock.now, blocked)
                    }
                    Disposition::Reported => {
                        if let Some(route) = manager.receiving(key) {
                            destinations.insert(&route.to);
                            // A missing target still needs an investigation.
                            Some(Alert::Unavailable)
                        } else {
                            None
                        }
                    }
                    Disposition::Open
                        if item.from.as_deref().is_some_and(|from| {
                            records
                                .get(from)
                                .and_then(|(_, m)| m.findings.get(key))
                                .and_then(|sent| confirmed(from, sent, &source.id, Some(item)))
                                .is_none()
                        }) =>
                    {
                        Some(Alert::MissingReceipt)
                    }
                    Disposition::Open => manager
                        .follow_up
                        .progress
                        .get(key)
                        .and_then(|p| p.pr.as_deref())
                        .and_then(|url| {
                            *prs.entry(url)
                                .or_insert_with(|| self.inspect_repair(db, url, clock))
                        }),
                    _ => continue,
                };
                alerts.insert(key.clone(), alert);
            }
            for to in destinations {
                let Some(&(owner, target)) = records.get(to.as_str()) else {
                    continue;
                };
                if held(to) {
                    continue;
                }
                let offers = manager.offers(source, owner, target, clock.now);
                let eligible = offers.iter().any(|(_, held)| held.is_none());
                alerts.extend(offers);
                if eligible && target.turn.is_none() {
                    // Check both revisions and select the keys again under
                    // the writer lock. A lost race waits for the next look.
                    if let Err(why) = db.accept_routed_findings(
                        source,
                        owner,
                        clock.now,
                        |(source, a), (owner, b)| {
                            let mut report = Manager::decode(a)?;
                            let mut target = Manager::decode(b)?;
                            let keys =
                                report.accept_routed(source, &mut target, owner, clock.now)?;
                            Ok((!keys.is_empty()).then(|| Handoff {
                                source: report.json(),
                                target: target.json(),
                                previous: None,
                                keys,
                            }))
                        },
                    ) {
                        eprintln!(
                            "vapord: mission {} cannot hand off findings: {why}",
                            source.id
                        );
                        for (key, alert) in &mut alerts {
                            if alert.is_none()
                                && manager.receiving(key).is_some_and(|r| &r.to == to)
                            {
                                *alert = Some(Alert::Unavailable);
                            }
                        }
                    }
                }
            }
            if alerts.iter().any(|(key, &next)| {
                manager.follow_up.progress.get(key).and_then(|p| p.alert) != next
            }) {
                self.changes(&source.id, clock, false, |view| {
                    view.repair_alerts(source.revision, &alerts)
                });
            }
        }
    }

    fn inspect_repair(&self, db: &VaporStore, url: &str, clock: Clock) -> Option<Alert> {
        let Ok(link) = vapor_core::forge::parse_change_request_url(url, None) else {
            return Some(Alert::Untracked);
        };
        let saved = db
            .linked_pull_request(&self.state.host_id().0, &link.host, &link.repo, link.number)
            .ok()
            .flatten();
        pr_alert(saved.as_ref(), clock.now)
    }
}

/// Keep the original log and findings intact. Read current dispositions
/// together right before the manager turn, including quiet archives.
pub(super) fn receipts(
    db: &VaporStore,
    source: &MissionRecord,
    manager: &Manager,
) -> BTreeMap<String, vapor_core::missions::repairs::Receipt> {
    use vapor_core::missions::repairs::Receipt;
    let owners: BTreeSet<_> = manager
        .findings
        .values()
        .filter(|item| item.state == Disposition::Reported)
        .filter_map(|item| item.to.clone())
        .collect();
    if owners.is_empty() {
        return BTreeMap::new();
    }
    let Ok(rows) = db.linked_missions(Some(&source.id), 0, |_| owners.into_iter().collect()) else {
        return BTreeMap::new();
    };
    if rows
        .first()
        .is_none_or(|row| row.mission.revision != source.revision || row.incomplete)
    {
        return BTreeMap::new();
    }
    let linked: BTreeMap<_, _> = rows
        .into_iter()
        .skip(1)
        .filter_map(|row| Some((row.mission.id, Manager::decode(&row.manager).ok()?)))
        .collect();
    manager
        .findings
        .iter()
        .filter_map(|(key, item)| {
            if item.state != Disposition::Reported {
                return None;
            }
            let id = item.to.as_ref()?;
            let target = linked.get(id)?;
            let owned = confirmed(&source.id, item, id, target.findings.get(key))?;
            let progress = target
                .follow_up
                .progress
                .get(key)
                .filter(|_| owned.state == Disposition::Open);
            Some((
                key.clone(),
                Receipt {
                    state: owned.state,
                    stage: progress.and_then(|p| p.stage),
                    alert: progress.and_then(|p| p.alert),
                },
            ))
        })
        .collect()
}
