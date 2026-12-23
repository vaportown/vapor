// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the program does outside the store. Tests have hands of their own.

use crate::home::actions::{self, Ended, NewSession, Settled, ended};
use crate::home::usage::{ManagerRoom, manager_limit, manager_room};
use crate::home::{No, missions, models};
use crate::rex_link::{self, NewPane, Opened};
use crate::state::DaemonState;
use tokio::runtime::Handle;
use vapor_core::missions::{Login, Manager, Room, Stage};
use vapor_proto::home::{Client, Family, Rex, Secs, Target};
use vapor_proto::{AccountId, AccountRecord, ProviderKind};
use vapor_providers::manager_turn::{Call, Job, installed};
use vapor_store::sqlite_ffi::SqliteConn;

/// Sends while no mission can change, if this opening is still wanted. The
/// caller holds the session lock.
pub(super) fn dispatch<T>(
    db: &SqliteConn,
    mission: &str,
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
        let current = manager
            .workers
            .iter()
            .any(|w| w.key == key && matches!(w.stage, Stage::Opening { .. }));
        Ok(current.then(send))
    })
}

impl DaemonState {
    pub(crate) async fn open_worker_pane(
        &self,
        mission: &str,
        session: &str,
        key: &str,
        pane: NewPane,
    ) -> Result<Opened, No> {
        let (state, mission, key) = (self.clone(), mission.to_owned(), key.to_owned());
        let session = session.to_owned();
        let result = crate::blocking::run(move || {
            let path = state.database_path().ok_or("Missing mission database")?;
            let db = SqliteConn::open_file(&path)?;
            // Rex can wait for a connection or make a group before it gets the
            // request, and SQLite is free while Rex takes its time to answer.
            let wanted = |send: &mut dyn FnMut()| dispatch(&db, &mission, &key, send);
            let open = rex_link::open_if(&state, pane, |send| drop(wanted(send)));
            let opened = Handle::current().block_on(open);
            if matches!(wanted(&mut || ()), Ok(None)) {
                // The request may have gone out before a pause. Stop its
                // wrapper before it can take a turn. The record gets the pane,
                // so whoever settles this opening closes it.
                let home = state.effective_home_dir();
                vapor_providers::mission_receipts::fence(&home, &session);
            }
            Ok::<_, String>(opened)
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
    /// The pane of a session that was lost with Rex, once Rex shows it again. It holds a shell.
    fn left(&self, session: &str) -> Option<String>;
    /// Closes the pane of a session that has ended, unless the person uses a shell in it.
    fn clear(&self, session: &str);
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

    fn left(&self, session: &str) -> Option<String> {
        let task = self.0.get_task(session)?;
        let lost = ended(&task) == Some(Ended::Lost);
        let pane = task.rex_block.filter(|_| lost)?;
        let shown = rex_link::layout(&self.0)?.pane(&pane).is_some();
        shown.then_some(pane)
    }

    fn clear(&self, session: &str) {
        self.1.block_on(actions::clear(&self.0, session));
    }

    fn say(&self, session: &str, key: &str, text: &str) -> Result<(), String> {
        let queued = self.0.queue_session_message(session, key, text);
        queued.map(drop).map_err(|e| e.to_string())
    }

    fn client(&self, job: &Job<'_>) -> Result<Call, String> {
        job.call()
    }
}
