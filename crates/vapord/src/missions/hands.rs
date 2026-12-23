// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the program does outside the store. Tests have hands of their own.

use crate::home::actions::{self, NewSession, Settled};
use crate::home::usage::{ManagerRoom, manager_limit, manager_room};
use crate::home::{No, missions, models};
use crate::rex_link;
use crate::state::DaemonState;
use tokio::runtime::Handle;
use vapor_core::missions::{Login, Manager, Room};
use vapor_proto::home::{Client, Family, Rex, Secs, Target};
use vapor_proto::{AccountId, AccountRecord, ProviderKind};
use vapor_providers::manager_turn::{Call, Job, installed};

/// Each call may take a while, so they all run on threads that may block.
pub(super) trait Hands: Send + Sync {
    /// Whether Rex takes requests.
    fn rex(&self) -> bool;
    fn logins(&self) -> Vec<AccountRecord>;
    fn room(&self, manager: &Manager, now: Secs) -> Room;
    /// This login has nothing left.
    fn empty(&self, login: &AccountId);
    /// The model of a worker that a schedule starts.
    fn usual(&self) -> Family;
    fn begin(&self, new: NewSession) -> Result<String, No>;
    fn begin_chat(&self, mission: &str, key: &str) -> Result<String, No>;
    fn reopen(&self, session: &str, key: &str, prompt: Option<String>) -> Result<String, No>;
    /// A session has the key of its first opening as its ID.
    fn settle(&self, session: &str) -> Settled;
    fn close(&self, session: &str) -> Result<(), No>;
    /// Types into an idle session. The same key is typed once.
    fn say(&self, session: &str, key: &str, text: &str) -> Result<(), String>;
    fn client(&self, job: &Job<'_>) -> Result<Call, String>;
}

pub(super) struct Real(pub(super) DaemonState, pub(super) Handle);

impl Hands for Real {
    fn rex(&self) -> bool {
        rex_link::status(&self.0) == Rex::Connected
    }

    fn logins(&self) -> Vec<AccountRecord> {
        self.1.block_on(self.0.accounts())
    }

    fn room(&self, manager: &Manager, now: Secs) -> Room {
        const CLIENTS: [ProviderKind; 3] = [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
        ];
        let clients = CLIENTS.into_iter().filter(|c| installed(*c));
        let clients: Vec<_> = clients.collect();
        let ask = |avoid: &[AccountId]| {
            let room = manager_room(&self.0, &clients, avoid);
            self.1.block_on(room)
        };
        let mut room = ask(manager.avoid());
        if matches!(room, ManagerRoom::Reserve(_)) && !manager.may_use_reserve(now) {
            // A login that failed before may have more than its reserve.
            room = ask(&[]);
        }
        let logins = self.logins();
        let login = |id: AccountId| {
            let known = logins.iter().find(|login| login.id == id)?;
            let client = match known.provider {
                ProviderKind::Claude => Client::Claude,
                ProviderKind::Codex => Client::Codex,
                ProviderKind::Antigravity => Client::Antigravity,
            };
            Some(Login { id, client })
        };
        let found = match room {
            ManagerRoom::Free(id) => login(id).map(Room::Free),
            ManagerRoom::Reserve(id) => login(id).map(Room::Reserve),
            ManagerRoom::Empty { until } => return Room::Empty { until },
        };
        found.unwrap_or(Room::Empty { until: None })
    }

    fn empty(&self, login: &AccountId) {
        self.1.block_on(manager_limit(&self.0, login));
    }

    fn usual(&self) -> Family {
        let choices = models::choices(&self.0);
        let first = choices.models.first().copied();
        match choices.default.target {
            Target::Model(family) => family,
            Target::Mission => first.unwrap_or(Family::Opus),
        }
    }

    fn begin(&self, new: NewSession) -> Result<String, No> {
        self.1.block_on(actions::begin(&self.0, new))
    }

    fn begin_chat(&self, mission: &str, key: &str) -> Result<String, No> {
        let chat = missions::fresh_chat(&self.0, mission, key.into());
        self.1.block_on(chat)
    }

    fn reopen(&self, session: &str, key: &str, prompt: Option<String>) -> Result<String, No> {
        self.1
            .block_on(actions::reopen(&self.0, session, key, prompt))
    }

    fn settle(&self, session: &str) -> Settled {
        self.1.block_on(actions::settle(&self.0, session))
    }

    fn close(&self, session: &str) -> Result<(), No> {
        self.1.block_on(actions::close(&self.0, session))
    }

    fn say(&self, session: &str, key: &str, text: &str) -> Result<(), String> {
        let queued = self.0.queue_session_message(session, key, text);
        queued.map(drop).map_err(|e| e.to_string())
    }

    fn client(&self, job: &Job<'_>) -> Result<Call, String> {
        job.call()
    }
}
