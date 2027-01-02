// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [missions.reserve] One scheduler pass makes at most one reservation.
//! Check the specific subscription a second time before asking Rex.

use super::*;
use vapor_core::missions::scaling::{Capacity, Charge, Debit, Windows, capacity};
use vapor_proto::AccountRecord;
use vapor_proto::home::Login as Meter;
use vapor_proto::home::{Cost, Usage};
use vapor_proto::missions::ScaleWait;

#[derive(Default)]
pub(super) struct Offers {
    /// Least recently served, oldest proposal, then stable mission ID.
    waiting: Vec<(Option<Secs>, Secs, String)>,
    reasons: BTreeMap<String, (u64, ScaleWait)>,
    running: usize,
    charges: Vec<Charge>,
}

impl Offers {
    pub(super) fn account(&mut self, manager: &Manager, now: Secs) {
        self.running += manager.scaling.running();
        self.charges.extend(manager.reservations(now));
    }

    pub(super) fn observe(&mut self, view: View<'_>, held: bool) {
        let served = view.manager.scaling.last_at();
        self.account(view.manager, view.now);
        let Some(at) = view.offered_at() else { return };
        let m = view.mission;
        let why = if held {
            ScaleWait::Regular
        } else if view.extra().is_some() {
            self.waiting.push((served, at, m.id.clone()));
            ScaleWait::OtherMission
        } else if view
            .manager
            .workers
            .iter()
            .filter(|w| w.holds_place())
            .count()
            >= m.max_workers as usize
        {
            ScaleWait::Slot
        } else {
            ScaleWait::Mission
        };
        self.reasons.insert(m.id.clone(), (m.revision, why));
    }

    fn explain(&mut self, why: ScaleWait) {
        for (_, _, id) in &self.waiting {
            if let Some((_, reason)) = self.reasons.get_mut(id) {
                *reason = why;
            }
        }
    }

    fn prioritize(&mut self) {
        self.waiting.sort_unstable();
    }

    /// A meter is not a receipt for all the workers that just started.
    /// Deduct every outstanding debit on this login, across missions, even
    /// when two clients are at different points in their subscription week.
    fn room<'a>(
        &self,
        logins: impl IntoIterator<Item = &'a str>,
        space: Capacity,
        now: Secs,
    ) -> Option<Capacity> {
        let mut used = Debit::default();
        let ids: Vec<_> = logins.into_iter().collect();
        for entry in self
            .charges
            .iter()
            .filter(|entry| entry.ids.iter().any(|id| ids.contains(&id.as_str())))
        {
            // A later launch must not pass a checkout whose final price
            // check cannot yet see that later debit.
            if entry.opening || now < entry.at.saturating_add(space.spacing) {
                return None;
            }
            if entry.finished.is_none_or(|at| at >= space.read) {
                // A burst raises the estimate for *all* unfinished work.
                // A quieter reading cannot discount the original debit.
                used = used.plus(Debit {
                    week: entry.cost.week.max(space.cost.week),
                    short: entry.cost.short.max(space.cost.short),
                });
            }
        }
        space.reserve(used)
    }
}

/// Use only the requested model, level, and a login in its normal worker
/// order. This path cannot request a weaker, paid, or local alternative.
fn included<'a>(
    usage: &'a Usage,
    accounts: &[(AccountRecord, Windows)],
    rows: &[ModelRow],
    start: &Started,
    now: Secs,
    mut accepts: impl FnMut(&Meter, Capacity) -> Option<Capacity>,
) -> Option<(&'a Meter, Capacity)> {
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
            let meter = usage
                .logins
                .iter()
                .find(|l| l.id == row.id.0 && l.client == start.family.client())?;
            accepts(meter, space).map(|space| (meter, space))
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

    fn room_for_extra(&self) -> Result<Usage, ScaleWait> {
        let usage = self.hands.spare_usage().ok_or(ScaleWait::Settings)?;
        if !matches!(usage.outlook, vapor_proto::home::Outlook::Spare { .. }) {
            return Err(ScaleWait::Forecast);
        }
        if self.state.mission_memory().held()
            || self
                .state
                .with_tasks(|tasks| {
                    tasks.records().any(|t| {
                        t.state == TaskState::Launching
                            || (!matches!(t.state, TaskState::Exited | TaskState::Failed)
                                && matches!(
                                    crate::home::sessions::mission_activity_of(t),
                                    vapor_proto::home::SessionState::WaitingForUsage { .. }
                                ))
                    })
                })
                .ok_or(ScaleWait::Regular)?
        {
            return Err(ScaleWait::Regular);
        }
        Ok(usage)
    }

    pub(super) fn admit_extra(&self, mut offers: Offers, clock: Clock, quiet: bool) {
        if !quiet {
            offers.explain(ScaleWait::Regular);
        } else if !offers.waiting.is_empty() {
            match self.room_for_extra() {
                Err(reason) => offers.explain(reason),
                Ok(_) if offers.running >= self.state.mission_memory().extra_slots() => {
                    offers.explain(ScaleWait::Machine)
                }
                Ok(usage) => self.try_offer(&mut offers, &usage, clock),
            }
        }
        self.state
            .mission_memory()
            .note_scaling(&self.state, offers.reasons);
    }

    fn try_offer(&self, offers: &mut Offers, usage: &Usage, clock: Clock) {
        let Ok(db) = self.db() else { return };
        let accounts = self.extra_logins();
        let choices = models::choices(&self.state);
        offers.prioritize();
        for (_, _, id) in &offers.waiting {
            let Some((revision, why)) = offers.reasons.get_mut(id) else {
                continue;
            };
            *why = ScaleWait::Mission;
            let Ok(Some(managed)) = db.managed_mission(id) else {
                continue;
            };
            let Some(known) = self.know(managed, clock) else {
                continue;
            };
            let view = known.view(clock);
            if *revision != view.mission.revision
                || !db.mission_questions(id).is_ok_and(|q| q.is_empty())
                || super::super::unbound(&self.state, &view.mission.folder).is_err()
            {
                continue;
            }
            let wish = self.wish(view.mission, &choices);
            let rows = self.hands.worker_models(&view.mission.models);
            // A busy model or an earlier-only offer must not hide an
            // independent assignment further down the same list.
            let mut reason = ScaleWait::Login;
            let step = view.assignments().find_map(|(index, offer)| {
                let start = worker_start(&wish, choices.quality, offer.model, offer.effort);
                let (login, space) =
                    included(usage, &accounts, &rows, &start, clock.now, |row, space| {
                        // The provider can choose a different local enrollment
                        // for the same subscription between two scheduler passes.
                        let ids = std::iter::once(row.id.as_str())
                            .chain(row.same_login_as.iter().map(String::as_str));
                        reason = ScaleWait::Reserved;
                        offers.room(ids, space, clock.now)
                    })?;
                reason = ScaleWait::Mission;
                view.scale_assignment(index, &login.id, &login.same_login_as, space)
            });
            if let Some(step) = step {
                // A changed revision invalidates this opportunity. Recompute
                // the entire ordering and capacity on the next pass.
                if let Err(why) = self.store(&known, step, clock) {
                    eprintln!("vapord: mission {id}: {why}");
                }
                break;
            }
            if let Some((_, why)) = offers.reasons.get_mut(id) {
                *why = reason;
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
        let usage = self.room_for_extra().ok()?;
        let accounts = self.extra_logins();
        let db = self.db().ok()?;
        let managed = self
            .state
            .mission_memory()
            .extra_with_room(&db, &mission.id)?;
        if managed.mission.revision != mission.revision
            || !db.mission_questions(&mission.id).ok()?.is_empty()
        {
            return None;
        }
        clock.now = self.hands.now();
        let known = self.know(managed, clock)?;
        let view = known.view(clock);
        let login = view.extra_login(&worker.name)?;
        let (id, space) = included(&usage, &accounts, rows, start, clock.now, |row, space| {
            (login == row.id && view.manager.scaling.still_fits(space, row)).then_some(space)
        })?;
        let (required, cost) = view.manager.scaling.debit()?;
        Some(super::super::Spare {
            required,
            cost,
            priced_peers: view.manager.scaling.priced_peers()?.to_vec(),
            login: AccountId(id.id.clone()),
            family: start.family,
            reset: space.expires,
            spacing: space.spacing,
            until: view.manager.scaling.launch_until()?,
            brief_revision: mission.brief_revision,
        })
    }
}

// [missions.reserve] Fairness is global. Independent logins have their own
// rates, and a cheaper offer cannot erase a previous reservation.
#[test]
fn new_missions_get_a_turn_and_debits_wait_for_a_fresh_reading() {
    let mut offers = Offers {
        waiting: vec![
            (Some(20), 10, "last".into()),
            (None, 100, "second".into()),
            (Some(10), 30, "earlier".into()),
            (None, 90, "first".into()),
            (None, 100, "third".into()),
        ],
        ..Default::default()
    };
    offers.prioritize();
    let ids: Vec<_> = offers.waiting.iter().map(|i| i.2.as_str()).collect();
    assert_eq!(ids, ["first", "second", "third", "earlier", "last"]);
    let cost = Debit {
        week: 200,
        short: 780,
    };
    let pace = Capacity {
        expires: 60_000,
        read: 10_000,
        spacing: 45,
        simultaneous: 4,
        cost,
        available: Debit {
            week: 800,
            short: 4000,
        },
        committed: Debit::default(),
    };
    for i in 0..4 {
        let now = 10_000 + i * pace.spacing;
        let reserved = offers.room(["a"], pace, now).unwrap();
        assert_eq!(reserved.committed.week, i as u16 * 200);
        offers.charges.push(Charge {
            ids: vec!["a".into(), "twin".into()],
            opening: true,
            at: now,
            finished: None,
            cost,
        });
        assert!(offers.room(["twin"], pace, now + pace.spacing).is_none());
        offers.charges.last_mut().unwrap().opening = false;
        if i == 1 {
            let higher = Capacity {
                cost: Debit { week: 300, ..cost },
                ..pace
            };
            // Two old prices plus one new would fit. Three current
            // estimates would not, even after the spacing interval.
            assert!(offers.room(["a"], higher, now + pace.spacing).is_none());
        }
        assert!(offers.room(["a"], pace, now + pace.spacing - 1).is_none());
        assert!(offers.room(["b"], pace, now).is_some());
    }
    assert!(offers.room(["a"], pace, 11_000).is_none());
    assert!(offers.room(["b", "a"], pace, 11_000).is_none());
    assert!(offers.room(["twin"], pace, 11_000).is_none());
    offers.charges[0].finished = Some(10_800);
    for read in [10_000, 10_800, 10_801] {
        let next = Capacity { read, ..pace };
        assert_eq!(offers.room(["a"], next, 11_000).is_some(), read > 10_800);
        let tight = Capacity {
            available: Debit {
                short: 3000,
                ..next.available
            },
            ..next
        };
        assert!(offers.room(["a"], tight, 11_000).is_none());
    }
}
