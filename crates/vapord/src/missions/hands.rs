// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the program does outside the store. Tests have hands of their own.

use crate::home::actions::{self, NewSession, Settled};
use crate::home::usage::{ManagerRoom, manager_limit, manager_room};
use crate::home::{No, missions, models};
use crate::rex_link::{self, NewPane, Opened};
use crate::state::DaemonState;
use tokio::runtime::Handle;
use vapor_core::missions::{Login, Manager, Room, Stage};
use vapor_proto::home::{Client, Family, Rex, Role, Secs, Target};
use vapor_proto::{AccountId, AccountRecord, ProviderKind};
use vapor_providers::manager_turn::{Call, Job, installed};
use vapor_store::sqlite_ffi::SqliteConn;

/// Rex can wait for a connection or create a group before it sends the open
/// request. Serialize each send with mission writes, releasing SQLite whenever
/// Rex needs time to answer. The caller holds the session lock.
pub(super) fn dispatch<T>(
    db: &SqliteConn,
    mission: &str,
    role: Role,
    key: &str,
    send: impl FnOnce() -> T,
) -> Result<Option<T>, String> {
    db.with_tx(|db| {
        let rows = db.query_cached(
            "SELECT manager FROM missions WHERE id=?1 AND status='active'",
            &[mission.into()],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let manager: Manager = row.json(0).map_err(|e| e.to_string())?;
        let current = match role {
            Role::Worker => manager
                .workers
                .iter()
                .any(|w| w.key == key && matches!(w.stage, Stage::Opening { .. })),
            Role::Chat => manager
                .chat
                .opening
                .is_some_and(|opening| opening.key == key),
        };
        Ok(current.then(send))
    })
}

impl DaemonState {
    pub(crate) async fn open_mission_pane(
        &self,
        mission: &str,
        role: Role,
        session: &str,
        key: &str,
        pane: NewPane,
    ) -> Result<Opened, No> {
        let (state, mission, key) = (self.clone(), mission.to_owned(), key.to_owned());
        let session = session.to_owned();
        let result = crate::blocking::run(move || {
            let path = state.database_path().ok_or("Missing mission database")?;
            let db = SqliteConn::open_file(&path)?;
            let mut open = std::pin::pin!(rex_link::open(&state, pane));
            Handle::current().block_on(std::future::poll_fn(|cx| {
                match dispatch(&db, &mission, role, &key, || open.as_mut().poll(cx)) {
                    Ok(Some(poll)) => poll.map(Ok),
                    Ok(None) => {
                        // The request may have gone out before the pause. Stop
                        // its wrapper before it can take a turn.
                        let home = state.effective_home_dir();
                        vapor_providers::mission_receipts::fence(&home, &session);
                        std::task::Poll::Ready(Ok(Ok(Opened::Unsure)))
                    }
                    Err(why) => std::task::Poll::Ready(Err(why)),
                }
            }))
        })
        .await;
        match result {
            Ok(Ok(reply)) => reply,
            // A request may already have gone out. Settle it through the same
            // receipt as a lost reply, without retrying the request here.
            _ => Ok(Opened::Unsure),
        }
    }
}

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
