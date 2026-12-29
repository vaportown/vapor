// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The program that keeps missions going. What the screen and `vapor mission` ask for is in
//! `crate::home::missions`.

use crate::DaemonState;
use std::path::Path;
use vapor_core::missions::{Manager, Stage};
use vapor_core::strength;
use vapor_proto::dispatch::Started;
use vapor_proto::home::Role;
use vapor_proto::missions::mission_of;
use vapor_proto::settings::Quality;
use vapor_proto::{AccountId, AccountRecord, SessionId, TaskRecord};
use vapor_providers::connections;
use vapor_providers::model_cache::{Lists, client};
use vapor_store::VaporStore;

#[cfg(test)]
pub(crate) mod bench;
mod desk;
mod git;
mod hands;
mod keep;
mod observe;
mod seen;
#[cfg(test)]
pub(crate) use desk::stored;
pub(crate) use git::{in_cache, kept, repository};
pub(crate) use keep::{Memory, act, any_active, hold, turns, wish};

/// A mission can predate the binding. Check its project even when the
/// next worker would run in a separate worktree.
fn unbound(state: &DaemonState, folder: &str) -> Result<(), String> {
    let Some(catalog) = state.connection_catalog()? else {
        return Ok(());
    };
    catalog.allow_logins()?;
    if connections::project_id(&catalog.projects, Path::new(folder))?.is_some() {
        return Err("This mission is waiting because its folder requires a connection. Run `vapor connections list` to review the binding.".into());
    }
    Ok(())
}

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

/// [missions.limit] The meter or project binding can change between queuing
/// an instruction and the worker claiming it.
pub(crate) fn uncounted(state: &DaemonState, db: &VaporStore, session: &str) -> bool {
    let task = state.task_id_for_session(session);
    let Some(task) = task.and_then(|id| state.get_task(&id)) else {
        return false;
    };
    let Some((mission, Role::Worker)) = mission_of(&task) else {
        return false;
    };
    let found = match db.managed_mission(mission) {
        Ok(Some(found)) => found,
        Ok(None) => return false,
        Err(_) => return true,
    };
    let Ok(manager) = Manager::decode(&found.manager) else {
        return true;
    };
    let current = manager.workers.iter().any(|worker| {
        !matches!(worker.stage, Stage::Ended { .. }) && worker.session.as_ref() == Some(&task.id)
    });
    current
        && (manager.fuel_held(
            found.mission.limit,
            state.used().of(mission).week,
            DaemonState::now_secs(),
        ) || unbound(state, &found.mission.folder).is_err())
}

impl DaemonState {
    /// [missions.stop] Observers and replies can arrive before the next manager pass.
    pub(crate) fn mission_finished(
        &self,
        listed: &vapor_store::missions::Listed,
    ) -> Result<bool, &'static str> {
        let manager = Manager::decode(&listed.manager)?;
        let waiting = self
            .notifications()
            .menus
            .native_sessions(self)
            .ok_or("Vapor couldn't read the session list.")?;
        Ok(vapor_core::missions::finished_with_sessions(
            &listed.mission,
            &manager,
            |id| {
                if waiting.iter().any(|session| session == id) {
                    return Some(vapor_proto::home::SessionState::NeedsYou);
                }
                self.get_task(id)
                    .as_ref()
                    .map(crate::home::sessions::mission_activity_of)
            },
        ))
    }

    pub fn spawn_mission_supervisor(&self) -> tokio::task::JoinHandle<()> {
        crate::spawn_background(crate::home::used::keep(self.clone()));
        crate::spawn_background(keep::keep(self.clone()))
    }
}
