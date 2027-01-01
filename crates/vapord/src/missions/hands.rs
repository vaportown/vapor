// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the program does outside the store. Tests have hands of their own.

use crate::home::actions::{self, NewSession, Settled};
use crate::home::usage::{ManagerRoom, manager_limit, manager_room};
use crate::home::{No, missions, models};
use crate::rex_link::{self, NewPane, Opened};
use crate::state::DaemonState;
use tokio::runtime::Handle;
use vapor_core::missions::{Login, Manager, Room, Stage};
use vapor_proto::home::{Client, Family, ModelRow, Rex, Secs};
use vapor_proto::{AccountId, AccountRecord, ProviderKind};
use vapor_providers::manager_turn::{Call, Job, installed};
use vapor_store::sqlite_ffi::SqliteConn;

pub(super) enum Attempt {
    First,
    Retry,
}

/// Sends while no mission can change, if this opening is still wanted. The
/// caller holds the session lock.
pub(super) fn dispatch<T>(
    state: &DaemonState,
    db: &SqliteConn,
    mission: &str,
    key: &str,
    attempt: Attempt,
    reading: impl FnOnce() -> (Secs, Option<vapor_core::missions::Week>),
    send: impl FnOnce() -> T,
) -> Result<Option<T>, String> {
    let check = |db: &SqliteConn| {
        let rows = db.query_cached(
            "SELECT manager,(SELECT fuel FROM mission_limits WHERE mission_id=missions.id),
                    folder,until_secs
             FROM missions LEFT JOIN mission_auto_stop ON mission_id=missions.id
             WHERE id=?1 AND status='active'",
            &[mission.into()],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let manager: Manager = row.json(0).map_err(|e| e.to_string())?;
        let (now, week) = reading();
        let limit = row.get_opt_i64(1).map(|v| v as u32);
        // [missions.stop] The separate --until deadline can pass while Rex connects.
        let until = row.get_opt_i64(3).map(|at| at as Secs);
        if until.is_some_and(|at| now >= at)
            || manager.blocks_assignments(now)
            || manager.fuel_held(limit, week, now)
        {
            return Ok(None);
        }
        let current = manager
            .workers
            .iter()
            .any(|w| w.key == key && matches!(w.stage, Stage::Opening { .. }));
        // Rex may have waited for a connection since the worker was approved.
        Ok((current && super::unbound(state, &row.get_string(2)).is_ok()).then(send))
    };
    match attempt {
        Attempt::First => match state.vapor_store_if_open() {
            Some(store) => {
                // Share the connection's five-second wait across admission
                // and SQLite, both before the request and at the final fence.
                let deadline = vapor_store::Deadline::system(std::time::Duration::from_secs(5));
                db.with_worker_check_until(&store, &deadline, check)
            }
            None => db.with_tx(check),
        },
        // The caller holds the session lock. Don't wait for the writer twice.
        Attempt::Retry => db.try_with_tx(check),
    }
}

// [missions.start-once] The commit can fail after the request left Vapor.
// Only a failed check before the send can try again, with fresh permission.
pub(super) fn send_if_wanted(
    mut wanted: impl FnMut(Attempt, &mut dyn FnMut()) -> Result<Option<()>, String>,
    send: &mut dyn FnMut(),
) -> Result<Option<()>, &'static str> {
    for attempt in [Attempt::First, Attempt::Retry] {
        let mut attempted = false;
        let result = wanted(attempt, &mut || {
            attempted = true;
            send();
        });
        match result {
            Ok(allowed) => return Ok(allowed),
            Err(_) if attempted => {
                return Err("mission check failed after the worker pane request started");
            }
            Err(_) => {}
        }
    }
    Err("mission check failed before the worker pane request")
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
            let wanted = |attempt, send: &mut dyn FnMut()| {
                dispatch(
                    &state,
                    &db,
                    &mission,
                    &key,
                    attempt,
                    || (DaemonState::now_secs(), state.used().of(&mission).week),
                    send,
                )
            };
            let open = rex_link::open_if(&state, pane, |send| {
                if let Err(why) = send_if_wanted(wanted, send) {
                    eprintln!("vapord: {why}");
                }
            });
            let opened = Handle::current().block_on(open);
            match wanted(Attempt::First, &mut || ()) {
                Ok(None) => {
                    // The request may have gone out before a pause. Stop its
                    // wrapper before it can take a turn. The record gets the pane,
                    // so whoever settles this opening closes it.
                    let home = state.effective_home_dir();
                    vapor_providers::mission_receipts::fence(&home, &session);
                }
                Err(_) => eprintln!("vapord: could not recheck worker pane permission"),
                Ok(Some(())) => {}
            }
            Ok::<_, String>(opened)
        })
        .await;
        match result {
            Ok(Ok(reply)) => return reply,
            Ok(Err(_)) => eprintln!(
                "vapord: could not open the mission database before requesting a worker pane"
            ),
            Err(_) => eprintln!("vapord: worker pane task interrupted"),
        }
        // A request may already have gone out. Settle it through the same
        // receipt as a lost reply, without retrying the request here.
        Ok(Opened::Unsure)
    }
}

/// Each call may take a while, so they all run on threads that may block.
pub(super) trait Hands: Send + Sync {
    /// Whether Rex takes requests.
    fn now(&self) -> Secs;
    fn poll_run(&self, repo: &str, run: u64) -> vapor_core::monitors::GithubRunObservation;
    fn rex(&self) -> bool;
    fn logins(&self) -> Vec<AccountRecord>;
    /// None if the person disabled extra work or settings could not be read.
    fn spare_usage(&self) -> Option<vapor_proto::home::Usage>;
    /// What a worker could start with, in a mission that may use these models.
    fn worker_models(&self, allowed: &[Family]) -> Vec<ModelRow>;
    fn room(&self, manager: &Manager, repairs: u32, now: Secs) -> Room;
    /// The client refused a turn with this model.
    fn empty(&self, login: &AccountId, model: Family);
    fn begin(&self, new: NewSession, pass: Option<super::Spare>) -> Result<String, No>;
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
    fn now(&self) -> Secs {
        DaemonState::now_secs()
    }
    fn poll_run(&self, repo: &str, run: u64) -> vapor_core::monitors::GithubRunObservation {
        self.1.block_on(
            self.0
                .monitor_poller()
                .poll_github_run("github.com", repo, run),
        )
    }
    fn rex(&self) -> bool {
        rex_link::status(&self.0) == Rex::Connected
    }

    fn logins(&self) -> Vec<AccountRecord> {
        self.1.block_on(self.0.accounts())
    }

    fn spare_usage(&self) -> Option<vapor_proto::home::Usage> {
        crate::settings::is_on(&self.0, vapor_proto::settings::Setting::MissionScaling)
            .then(|| crate::home::usage::read(&self.0))
    }

    fn worker_models(&self, allowed: &[Family]) -> Vec<ModelRow> {
        models::for_worker(&self.0, allowed)
    }

    fn room(&self, manager: &Manager, repairs: u32, now: Secs) -> Room {
        const CLIENTS: [ProviderKind; 2] = [ProviderKind::Claude, ProviderKind::Codex];
        let clients = CLIENTS.into_iter().filter(|c| installed(*c));
        let clients: Vec<_> = clients.collect();
        let reserve = manager.may_use_reserve(now);
        let room = manager_room(
            &self.0,
            &clients,
            manager.avoid(),
            reserve,
            repairs,
            Some(manager),
        );
        let room = self.1.block_on(room);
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

    fn empty(&self, login: &AccountId, model: Family) {
        self.1.block_on(manager_limit(&self.0, login, model));
    }

    fn begin(&self, new: NewSession, pass: Option<super::Spare>) -> Result<String, No> {
        self.1.block_on(actions::begin_worker(&self.0, new, pass))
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
        let layout = rex_link::layout(&self.0)?;
        Some(layout.pane(actions::lost_pane(&task)?)?.block.clone())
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
