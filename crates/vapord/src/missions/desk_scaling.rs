// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reserve] One scheduler pass makes at most one reservation.
//! Check the specific subscription a second time before asking Rex.

use super::*;
use vapor_core::missions::scaling::{Capacity, Windows, capacity};
use vapor_proto::AccountRecord;
use vapor_proto::home::{Cost, Usage};

#[derive(Default)]
pub(super) struct Offers {
    /// Least recently served, oldest proposal, then stable mission ID.
    waiting: Vec<(Option<Secs>, Secs, String)>,
    running: HashSet<String>,
    last: Option<Secs>,
}

impl Offers {
    pub(super) fn observe(&mut self, view: View<'_>, held: bool) {
        let served = view.manager.scaling.last_at();
        self.last = self.last.max(served);
        if let Some(login) = view.in_flight() {
            self.running.insert(login.to_owned());
        }
        if !held && let Some(offer) = view.extra() {
            self.waiting
                .push((served, offer.at, view.mission.id.clone()));
        }
    }

    fn prioritize(&mut self) {
        self.waiting.sort_unstable();
    }

    fn room(&self, login: &str, space: Capacity, now: Secs) -> bool {
        self.running.len() < space.simultaneous
            && !self.running.contains(login)
            && self
                .last
                .is_none_or(|at| now >= at.saturating_add(space.spacing))
    }
}

/// Use only the requested model, level, and a login in its normal worker
/// order. This path cannot request a weaker, paid, or local alternative.
fn included<'a>(
    usage: &Usage,
    accounts: &'a [(AccountRecord, Windows)],
    rows: &[ModelRow],
    start: &Started,
    now: Secs,
    mut accepts: impl FnMut(&str, Capacity) -> bool,
) -> Option<(&'a str, Capacity)> {
    let choice = rows
        .iter()
        .flat_map(|row| &row.models)
        .find(|model| model.family == start.family)?;
    if choice.room != vapor_proto::home::Room::Ready
        || choice.cost() != Cost::Included
        || start.effort.is_some_and(|e| !choice.efforts.contains(&e))
        || (start.ultra == Some(true) && !choice.efforts.contains(&Effort::Ultra))
    {
        return None;
    }
    choice
        .order_for(start.effort, start.ultra == Some(true))
        .iter()
        .find_map(|id| {
            let (row, windows) = accounts.iter().find(|(a, _)| a.id.0 == *id)?;
            let space = capacity(usage, row, start.family, *windows, now)?;
            accepts(id, space).then_some((row.id.0.as_str(), space))
        })
}

impl Desk {
    fn extra_logins(&self) -> Vec<(AccountRecord, Windows)> {
        self.hands
            .logins()
            .into_iter()
            .filter_map(|account| {
                let windows = self.state.usage_notes().mission_meter(&account)?;
                Some((account, windows))
            })
            .collect()
    }

    fn room_for_extra(&self) -> Option<Usage> {
        let usage = self.hands.spare_usage()?;
        if !matches!(usage.outlook, vapor_proto::home::Outlook::Spare { .. })
            || self.state.mission_memory().held()
            || self.state.with_tasks(|tasks| {
                tasks.records().any(|t| {
                    t.state == TaskState::Launching
                        || (!matches!(t.state, TaskState::Exited | TaskState::Failed)
                            && matches!(
                                crate::home::sessions::mission_activity_of(t),
                                vapor_proto::home::SessionState::WaitingForUsage { .. }
                            ))
                })
            })?
        {
            return None;
        }
        Some(usage)
    }

    pub(super) fn admit_extra(&self, mut offers: Offers, clock: Clock) {
        if offers.waiting.is_empty() || offers.running.len() >= 3 {
            return;
        }
        let Some(usage) = self.room_for_extra() else {
            return;
        };
        let Ok(db) = self.db() else { return };
        let accounts = self.extra_logins();
        let choices = models::choices(&self.state);
        offers.prioritize();
        for (_, _, id) in &offers.waiting {
            let Ok(Some(managed)) = db.managed_mission(id) else {
                continue;
            };
            let Some(known) = self.know(managed, clock) else {
                continue;
            };
            let view = known.view(clock);
            let Some(offer) = view.extra() else { continue };
            if !db.mission_questions(id).is_ok_and(|q| q.is_empty())
                || super::super::unbound(&self.state, &view.mission.folder).is_err()
            {
                continue;
            }
            let wish = self.wish(view.mission, &choices);
            let start = worker_start(&wish, choices.quality, offer.model, offer.effort);
            let rows = self.hands.worker_models(&view.mission.models);
            let candidate = included(
                &usage,
                &accounts,
                &rows,
                &start,
                clock.now,
                |login, space| offers.room(login, space, clock.now),
            );
            if let Some((login, space)) = candidate
                && let Some(step) = view.scale(login, space)
            {
                // A changed revision invalidates this opportunity. Recompute
                // the entire ordering and capacity on the next pass.
                if let Err(why) = self.store(&known, step, clock) {
                    eprintln!("vapord: mission {id}: {why}");
                }
                break;
            }
        }
    }

    pub(super) fn confirm_extra(
        &self,
        mission: &MissionRecord,
        worker: &Worker,
        start: &Started,
        rows: &[ModelRow],
        mut clock: Clock,
    ) -> Option<super::super::Spare> {
        if start.family != worker.model || !lock(&self.turns).is_empty() {
            return None;
        }
        let usage = self.room_for_extra()?;
        let accounts = self.extra_logins();
        let db = self.db().ok()?;
        let managed = db.managed_mission(&mission.id).ok()??;
        if managed.mission.revision != mission.revision
            || !db.mission_questions(&mission.id).ok()?.is_empty()
        {
            return None;
        }
        clock.now = self.hands.now();
        let known = self.know(managed, clock)?;
        let view = known.view(clock);
        let login = view.extra_login(&worker.name)?;
        let (id, space) = included(&usage, &accounts, rows, start, clock.now, |id, space| {
            login == id && view.manager.scaling.still_fits(space)
        })?;
        Some(super::super::Spare {
            login: AccountId(id.to_owned()),
            family: start.family,
            reset: space.expires,
            spacing: space.spacing,
            until: view.manager.scaling.launch_until()?,
            brief_revision: mission.brief_revision,
        })
    }
}

// [missions.reserve] No burst follows downtime. A slower reading immediately
// widens the required interval, even for an untried login on another mission.
#[test]
fn new_missions_get_a_turn_and_the_current_pace_applies_across_logins() {
    let mut offers = Offers {
        waiting: vec![
            (Some(20), 10, "last".into()),
            (None, 100, "second".into()),
            (Some(10), 30, "earlier".into()),
            (None, 90, "first".into()),
            (None, 100, "third".into()),
        ],
        last: Some(10_000),
        ..Default::default()
    };
    offers.prioritize();
    let ids: Vec<_> = offers.waiting.iter().map(|i| i.2.as_str()).collect();
    assert_eq!(ids, ["first", "second", "third", "earlier", "last"]);
    for (spacing, simultaneous) in [(600, 3), (1_800, 2), (7_200, 1)] {
        let pace = Capacity {
            expires: 60_000,
            spacing,
            simultaneous,
        };
        let due = 10_000 + spacing;
        offers.running.clear();
        assert!(!offers.room("new", pace, 9_999));
        assert!(!offers.room("new", pace, due - 1));
        for id in ["a", "b", "c"].into_iter().take(simultaneous) {
            assert!(offers.room(id, pace, due));
            offers.running.insert(id.to_owned());
            assert!(!offers.room(id, pace, due));
        }
        assert!(!offers.room("new", pace, due));
        offers.running.remove("a");
        assert!(offers.room("new", pace, due));
    }
}
