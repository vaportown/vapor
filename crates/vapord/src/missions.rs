// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The program that keeps missions going. What the screen and `vapor mission` ask for is in
//! `crate::home::missions`.

use crate::DaemonState;
use vapor_core::strength;
use vapor_proto::dispatch::Started;
use vapor_proto::home::Role;
use vapor_proto::missions::mission_of;
use vapor_proto::settings::Quality;
use vapor_proto::{AccountId, AccountRecord, SessionId};
use vapor_providers::model_cache::{Lists, client};

#[cfg(test)]
pub(crate) mod bench;
mod desk;
mod git;
mod hands;
mod keep;
mod seen;
pub(crate) use git::repository;
pub(crate) use keep::{Memory, act, any_active, hold, turns, wish};

/// The logins of other clients that a mission's worker can't move to, because the mission
/// doesn't allow the model that it would go on with there.
pub(crate) fn closed_to(
    state: &DaemonState,
    session: &SessionId,
    logins: &[AccountRecord],
) -> Vec<AccountId> {
    let closed = || {
        let task = state.get_task(&state.task_id_for_session(&session.0)?)?;
        let (mission, role) = mission_of(&task)?;
        let wish = Started::of(&task).filter(|_| role == Role::Worker)?;
        let mission = state.vapor_store().ok()?.mission_record(mission).ok()??;
        if mission.models.is_empty() {
            return None;
        }
        let lists = Lists::read(&state.effective_home_dir());
        let stays = |login: &&AccountRecord| {
            let its = client(login.provider);
            let offered = |family| lists.offer(&login.id, family).map(|offer| offer.efforts);
            its == wish.family.client()
                || strength::counterpart(&wish, its, Quality::Best, offered)
                    .is_some_and(|there| mission.models.contains(&there.runs.family))
        };
        let others = logins.iter().filter(|login| !stays(login));
        Some(others.map(|login| login.id.clone()).collect())
    };
    closed().unwrap_or_default()
}

impl DaemonState {
    pub fn spawn_mission_supervisor(&self) -> tokio::task::JoinHandle<()> {
        crate::spawn_background(crate::home::used::keep(self.clone()));
        crate::spawn_background(keep::keep(self.clone()))
    }
}
