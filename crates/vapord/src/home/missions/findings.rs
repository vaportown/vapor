// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.stop] The audit keeps its original observation. Show the
//! owner's latest disposition only when both ends of the link agree.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use vapor_core::missions::findings::{for_screen, link_state, summary};
use vapor_proto::home::FindingLine;
use wire::{Disposition, Findings};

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
#[derive(Default)]
pub(super) struct Reports(BTreeMap<String, (MissionState, Findings)>);

impl Reports {
    pub(super) fn remember(&mut self, id: &str, state: MissionState, items: Findings) {
        if !items.is_empty() {
            self.0.insert(id.to_owned(), (state, items));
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
            .flat_map(|(_, items)| items.values())
            .flat_map(|f| f.from.iter().chain(&f.to))
            .cloned()
            .collect();
        for old in older {
            if linked.contains(&old.mission.id)
                && let Ok(manager) = Manager::decode(&old.manager)
            {
                self.remember(&old.mission.id, MissionState::Archived, manager.findings);
            }
        }
    }

    pub(super) fn for_mission(&self, id: &str) -> (Findings, Links) {
        let Some((_, items)) = self.0.get(id) else {
            return Default::default();
        };
        let mut links = Links::new();
        let mut items = items.clone();
        for (key, item) in &mut items {
            // A stopped owner's receipt describes a past transfer. The
            // original report always points directly to the current owner.
            if item.state == Disposition::Transferred {
                for id in [&item.from, &item.to].into_iter().flatten() {
                    if let Some((state, _)) = self.0.get(id) {
                        links.insert(id.clone(), *state);
                    }
                }
                continue;
            }
            if let Some(to) = &item.to {
                if let Some((state, other)) = self.0.get(to)
                    && let Some(owned) = other.get(key)
                    && owned.from.as_deref() == Some(id)
                    && owned.to.is_none()
                    && owned.title == item.title
                    && owned.priority == item.priority
                    && !matches!(
                        owned.state,
                        Disposition::Reported | Disposition::Transferred
                    )
                {
                    item.state = owned.state;
                    item.detail.clone_from(&owned.detail);
                    links.insert(to.clone(), *state);
                } else {
                    item.state = Disposition::Open;
                    item.detail = "Check the receiving mission. Its result is unavailable.".into();
                }
            } else if let Some(from) = &item.from
                && let Some((state, original)) = self.0.get(from)
                && original.get(key).and_then(|f| f.to.as_deref()) == Some(id)
            {
                links.insert(from.clone(), *state);
            }
        }
        (items, links)
    }

    pub(super) fn summary(&self, id: &str) -> Vec<FindingLine> {
        let (items, links) = self.for_mission(id);
        if items.is_empty() {
            return Vec::new();
        }
        let plain = |text| FindingLine {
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
        for (kind, other) in pairs.into_iter().take(4) {
            lines.push(FindingLine {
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
        if matches!(self.0.get(id), Some((MissionState::Done, _))) {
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
