// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The program that keeps missions going. What the screen and `vapor mission` ask for is in
//! `crate::home::missions`.

use crate::DaemonState;
use vapor_core::missions::{Count, Manager, Stage, Worker};
use vapor_core::strength;
use vapor_proto::dispatch::Started;
use vapor_proto::home::Role;
use vapor_proto::missions::mission_of;
use vapor_proto::settings::Quality;
use vapor_proto::{AccountId, AccountRecord, SessionId, TaskRecord};
use vapor_providers::model_cache::{Lists, client};
use vapor_store::VaporStore;

#[cfg(test)]
pub(crate) mod bench;
mod desk;
mod git;
mod hands;
mod keep;
mod seen;
#[cfg(test)]
pub(crate) use desk::stored;
pub(crate) use git::{in_cache, kept, repository};
pub(crate) use keep::{Memory, act, any_active, hold, turns, wish};

/// The logins that a mission's worker can't move to, because the mission doesn't allow the model
/// that it would go on with there. It can always stay in the client where it is.
pub(crate) async fn closed_to(state: &DaemonState, session: &SessionId) -> Vec<AccountId> {
    let task = state.task_id_for_session(&session.0);
    let task = task.and_then(|id| state.get_task(&id));
    let is_worker = |task: &TaskRecord| matches!(mission_of(task), Some((_, Role::Worker)));
    let Some(task) = task.filter(is_worker) else {
        return Vec::new();
    };
    let (state, logins) = (state.clone(), state.accounts().await);
    let closed = move || {
        let mission = mission_of(&task)?.0;
        let allowed = state.vapor_store().ok()?.mission_record(mission).ok()??;
        let allowed = Some(allowed.models).filter(|models| !models.is_empty())?;
        let wish = Started::of(&task)?;
        let lists = Lists::read(&state.effective_home_dir());
        let stays = |login: &AccountRecord| {
            let its = client(login.provider);
            let offered = |family| lists.offer(&login.id, family).map(|offer| offer.efforts);
            let runs = if its == wish.family.client() {
                Some(wish.family)
            } else {
                let there = strength::counterpart(&wish, its, Quality::Best, offered);
                there.map(|there| there.runs.family)
            };
            login.provider == task.provider || runs.is_some_and(|its| allowed.contains(&its))
        };
        let others = logins.into_iter().filter(|login| !stays(login));
        Some(others.map(|login| login.id).collect())
    };
    let closed = crate::blocking::run(closed).await;
    closed.ok().flatten().unwrap_or_default()
}

/// Whether nobody can say now if this worker's mission is at its limit, and the person hasn't let
/// it go on all the same.
pub(crate) fn uncounted(state: &DaemonState, db: &VaporStore, session: &str) -> bool {
    let task = state.task_id_for_session(session);
    let Some(task) = task.and_then(|id| state.get_task(&id)) else {
        return false;
    };
    let Some((mission, Role::Worker)) = mission_of(&task) else {
        return false;
    };
    let waits = || {
        let found = db.managed_mission(mission).ok()??;
        let manager = Manager::read(&found.manager, 0).0;
        let its = |worker: &Worker| {
            let ended = matches!(worker.stage, Stage::Ended { .. });
            !ended && worker.session.as_ref() == Some(&task.id)
        };
        let waived = manager.limit.count == Count::Waived;
        Some(found.mission.limit.is_some() && !waived && manager.workers.iter().any(its))
    };
    state.used().of(mission).week.is_none() && waits() == Some(true)
}

impl DaemonState {
    pub fn spawn_mission_supervisor(&self) -> tokio::task::JoinHandle<()> {
        crate::spawn_background(crate::home::used::keep(self.clone()));
        crate::spawn_background(keep::keep(self.clone()))
    }
}
