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

/// [missions.reserve] Keep the restriction with the session, including across
/// a wrapper restart. An optional pass never rotates through the pool.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Spare {
    pub login: AccountId,
    pub family: vapor_proto::home::Family,
    pub reset: u64,
    pub spacing: u64,
    pub required: vapor_core::missions::scaling::Debit,
    pub cost: vapor_core::missions::scaling::Debit,
    /// Load these from the original quote after the provider probe. Do
    /// not put other enrollment IDs in a task or read them from one.
    #[serde(skip)]
    pub priced_peers: Vec<String>,
    pub until: u64,
    pub brief_revision: u64,
}

impl Spare {
    const FACET: &str = vapor_proto::missions::SPARE;

    pub(crate) fn pin(&self, task: &mut TaskRecord) {
        task.facets
            .insert(Self::FACET.into(), serde_json::json!(self));
    }

    pub(crate) fn fits(
        &self,
        account: &AccountRecord,
        usage: &vapor_proto::home::Usage,
        windows: vapor_core::missions::scaling::Windows,
        now: u64,
    ) -> bool {
        now < self.until
            && self.login == account.id
            && usage
                .logins
                .iter()
                .find(|l| l.id == self.login.0)
                .is_some_and(|l| l.covered_by(&self.priced_peers))
            && vapor_core::missions::scaling::capacity(usage, account, self.family, windows, now)
                .is_some_and(|c| {
                    c.expires == self.reset
                        && c.spacing <= self.spacing
                        && c.covers(self.required, self.cost)
                })
    }
}

pub(crate) enum WorkerLogins {
    Except(Vec<AccountId>),
    One(Spare, Box<vapor_proto::home::Usage>),
    None,
}

/// An ordinary worker can stay in the client where it is. A spare pass
/// requires the exact subscription and week, even on a later lease.
pub(crate) async fn closed_to(
    state: &DaemonState,
    session: &SessionId,
    first: Option<&str>,
    now: u64,
) -> WorkerLogins {
    let registered = state.task_id_for_session(&session.0);
    let task = first
        .or(registered.as_deref())
        .and_then(|id| state.get_task(id));
    if let Some(id) = first {
        // A wrapper registers with an account ID only after acquiring
        // its first lease. Only the tracked pending worker can request it.
        let Some(task) = &task else {
            return WorkerLogins::None;
        };
        let owns = match &task.session_id {
            None => task.state == vapor_proto::TaskState::Launching,
            Some(wrapper) => wrapper == session,
        };
        if !owns
            || registered.as_deref().is_some_and(|known| known != id)
            || !matches!(mission_of(task), Some((_, Role::Worker)))
            || !task.facets.contains_key(Spare::FACET)
        {
            return WorkerLogins::None;
        }
    }
    let is_worker = |task: &TaskRecord| matches!(mission_of(task), Some((_, Role::Worker)));
    let Some(task) = task.filter(is_worker) else {
        return WorkerLogins::Except(Vec::new());
    };
    if let Some(saved) = task.facets.get(Spare::FACET) {
        let Ok(pass) = serde_json::from_value::<Spare>(saved.clone()) else {
            return WorkerLogins::None;
        };
        if Started::of(&task).is_none_or(|s| s.family != pass.family)
            || task
                .facets
                .get(vapor_proto::FIRST_LOGIN)
                .and_then(|v| v.as_str())
                != Some(&pass.login.0)
        {
            return WorkerLogins::None;
        }
        let state = state.clone();
        return crate::blocking::run(move || {
            let current = || {
                let id = mission_of(&task)?.0;
                if state.mission_memory().held()
                    || !crate::settings::is_on(
                        &state,
                        vapor_proto::settings::Setting::MissionScaling,
                    )
                {
                    return None;
                }
                let usage = crate::home::usage::read(&state);
                let db = state.vapor_store().ok()?;
                let managed = state.mission_memory().extra_with_room(&db, id)?;
                let m = &managed.mission;
                let manager = keep::manager(&state, &managed, now).ok()?;
                let week = state.used().of(id).week;
                if m.brief_revision != pass.brief_revision
                    || manager.extra_lease(m, week, now, &task.id)? != pass.login.0
                    || manager.scaling.debit()? != (pass.required, pass.cost)
                    || !db.mission_questions(id).ok()?.is_empty()
                    || unbound(&state, &m.folder).is_err()
                {
                    return None;
                }
                let mut pass = pass;
                pass.priced_peers = manager.scaling.priced_peers()?.to_vec();
                Some(WorkerLogins::One(pass, Box::new(usage)))
            };
            current().unwrap_or(WorkerLogins::None)
        })
        .await
        .unwrap_or(WorkerLogins::None);
    }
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
    WorkerLogins::Except(closed.ok().flatten().unwrap_or_default())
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
