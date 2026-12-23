// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The board's rows, the defaults, and the choices made before.
//!
//! The rows come from each login's saved list of models and from its meters. So reading them
//! starts nothing and waits for nobody. [`keep_fresh`] asks the logins in the background.

use super::{No, Reply, usage};
use crate::state::{DaemonState, local_hostname};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use vapor_core::choice::{self, FOLDERS};
use vapor_core::ranking::{RESERVE, RESERVE_ENDS_SECS, leaves_reserve};
use vapor_proto::home::{
    Choice, Choices, Client, Family, Home, HomeReply, Model, ModelRow, Refusal, Role, Room, Secs,
    Target, TypedIn,
};
use vapor_proto::missions::mission_of;
use vapor_proto::{AccountId, AccountRecord};
use vapor_providers::mission_routing::local_catalogs;
use vapor_providers::model_cache::{self, Lists, Offer};
use vapor_telemetry::fsutil::write_private_atomic;

/// OpenCode has no login record. Its wrapper uses this name too.
const OPENCODE: &str = "opencode";

/// How often to look for a login whose list is old, or that is new.
const LOOK: Duration = Duration::from_secs(60);

// ---- The rows ----

pub(crate) fn read(state: &DaemonState) -> Vec<ModelRow> {
    let shelf = Shelf::read(state);
    let row = |client: Client| {
        let families = Family::ALL.into_iter().filter(|f| f.client() == client);
        let models: Vec<_> = families.filter_map(|f| shelf.model(f)).collect();
        (!models.is_empty()).then_some(ModelRow { client, models })
    };
    Client::ALL.into_iter().filter_map(row).collect()
}

/// The logins that can start this model at once, the newest release first. Without one, the
/// words say why, and nothing else starts in its place.
pub(crate) fn launch(state: &DaemonState, family: Family) -> Result<Vec<Offer>, No> {
    let offers = Shelf::read(state).offers(family);
    let name = family.name();
    match offers.first().map_or(Room::NoLogin, |(room, _)| *room) {
        Room::Ready => {
            let ready = offers.into_iter().filter(|(room, _)| *room == Room::Ready);
            Ok(ready.map(|(_, offer)| offer).collect())
        }
        Room::UsedUp { .. } => Err(No::new(
            Refusal::UsedUp,
            format!("No login has room for {name}."),
        )),
        Room::NoLogin => Err(No::new(
            Refusal::SignedOut,
            format!("No signed-in login offers {name}."),
        )),
    }
}

/// What this machine's logins offer.
struct Shelf {
    lists: Lists,
    logins: Vec<AccountRecord>,
    opencode: Vec<Family>,
    /// The logins that hold the managers' reserve, while a mission is active.
    reserve: Option<Vec<AccountId>>,
    now: Secs,
}

impl Shelf {
    fn read(state: &DaemonState) -> Self {
        let (home, now) = (state.effective_home_dir(), DaemonState::now_secs());
        let logins = logins(state, now);
        Self {
            lists: Lists::read(&home),
            opencode: model_cache::opencode(&home),
            reserve: usage::reserve(state, logins.iter(), now),
            logins,
            now,
        }
    }

    /// Whether this login can start the family. What a mission's manager needs to go on is
    /// no room for anything else, as in a lease.
    fn room(&self, login: &AccountRecord, family: Family) -> Room {
        let room = model_cache::room(login, family, self.now);
        let kept = |holders: &Vec<_>| !leaves_reserve(login, holders, self.now);
        if room == Room::Ready && self.reserve.as_ref().is_some_and(kept) {
            return Room::UsedUp {
                until: kept_until(login),
            };
        }
        room
    }

    /// Every login that offers the family. The first one is the best to start it on.
    fn offers(&self, family: Family) -> Vec<(Room, Offer)> {
        let mine = |login: &&AccountRecord| model_cache::client(login.provider) == family.client();
        let offer = |login: &AccountRecord| {
            let offer = self.lists.offer(&login.id, family)?;
            Some((self.room(login, family), offer))
        };
        let logins = self.logins.iter().filter(mine);
        let mut offers: Vec<_> = logins.filter_map(offer).collect();
        if self.opencode.contains(&family) {
            let offer = self.lists.offer(&AccountId(OPENCODE.into()), family);
            offers.extend(offer.map(|offer| (Room::Ready, offer)));
        }
        let version = |offer: &Offer| choice::release(&offer.release).map(|(_, version)| version);
        offers.sort_by_key(|(room, offer)| (back(*room), Reverse(version(offer))));
        offers
    }

    fn model(&self, family: Family) -> Option<Model> {
        let (room, offer) = self.offers(family).into_iter().next()?;
        // Until a login has answered, the name is a guess.
        let known = family.client() == Client::OpenCode || self.lists.newest(family).is_some();
        Some(Model {
            family,
            release: Some(offer.release).filter(|id| known && !id.is_empty()),
            efforts: offer.efforts,
            room,
        })
    }
}

/// A login is free for all work again some time before its low meters reset.
fn kept_until(login: &AccountRecord) -> Option<Secs> {
    let usage = login.usage.as_ref()?;
    let windows = usage.five_hour.iter().chain(&usage.weekly);
    let mut low = windows.filter(|window| window.used.remaining() <= RESERVE.0);
    let last = low.try_fold(0, |last, window| Some(window.resets_at_secs?.max(last)))?;
    Some(last.saturating_sub(RESERVE_ENDS_SECS))
}

/// When this can start, for comparing.
const fn back(room: Room) -> Secs {
    match room {
        Room::Ready => 0,
        Room::UsedUp { until: Some(at) } => at,
        Room::UsedUp { until: None } => Secs::MAX - 1,
        Room::NoLogin => Secs::MAX,
    }
}

/// This machine's logins. Async code calls this too, where waiting for the lock would panic,
/// so it tries for a moment.
pub(crate) fn logins(state: &DaemonState, now: Secs) -> Vec<AccountRecord> {
    for _ in 0..200 {
        if let Ok(ledger) = state.ledger().try_read() {
            let all: Vec<_> = ledger.accounts_at(now).collect();
            drop(ledger);
            let mine = local_catalogs(&all, Some(state.host_id()), &local_hostname());
            return mine.into_iter().cloned().collect();
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Vec::new()
}

/// Asks the logins for their models whenever a list is old, so that the picker never waits.
/// It starts their clients, so a daemon that doesn't read usage must not run it.
pub(crate) async fn keep_fresh(state: DaemonState) {
    loop {
        let reader = state.clone();
        let changed = crate::blocking::run(move || {
            let (home, now) = (reader.effective_home_dir(), DaemonState::now_secs());
            let logins = logins(&reader, now);
            model_cache::due(&home, &logins, now) && model_cache::refresh(&home, &logins, now)
        });
        if changed.await.unwrap_or(false) {
            super::touch(&state);
        }
        tokio::time::sleep(LOOK).await;
    }
}

// ---- The choices ----

/// What the person chose before. It lies beside the daemon's other state.
#[derive(Serialize, Deserialize)]
struct Saved {
    /// Whether the person set the default. Until then it follows the logins.
    chosen: bool,
    #[serde(flatten)]
    choices: Choices,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            chosen: false,
            choices: Home::empty().choices,
        }
    }
}

/// A daemon without a state folder is a test, and it keeps nothing.
fn file(state: &DaemonState) -> Option<PathBuf> {
    Some(state.state_path()?.with_file_name("choices.json"))
}

fn saved(state: &DaemonState) -> Saved {
    let bytes = file(state).and_then(|file| std::fs::read(file).ok());
    serde_json::from_slice(&bytes.unwrap_or_default()).unwrap_or_default()
}

fn change(state: &DaemonState, change: impl FnOnce(&mut Saved)) -> io::Result<()> {
    // Two starts may come at once, and each one has to stay.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(file) = file(state) else {
        return Err(io::Error::other("this daemon keeps no state"));
    };
    let mut saved = saved(state);
    change(&mut saved);
    write_private_atomic(&file, &serde_json::to_vec(&saved)?)
}

pub(crate) fn choices(state: &DaemonState) -> Choices {
    let Saved {
        chosen,
        mut choices,
    } = saved(state);
    if !chosen && let Some(client) = first_client(state) {
        choices.default.target = Target::Model(choice::first_model(&choices, client));
    }
    for folder in folders(state) {
        if choices.folders.len() < FOLDERS && !choices.folders.contains(&folder) {
            choices.folders.push(folder);
        }
    }
    if choices.folders.is_empty() {
        let home = state.effective_home_dir();
        choices.folders.push(home.to_string_lossy().into_owned());
    }
    choices
}

/// The first client that the person has. A person without Claude shouldn't have to say so.
fn first_client(state: &DaemonState) -> Option<Client> {
    let logins = logins(state, DaemonState::now_secs());
    let has = |client: &Client| match client {
        Client::OpenCode => !model_cache::opencode(&state.effective_home_dir()).is_empty(),
        _ => logins
            .iter()
            .any(|l| model_cache::client(l.provider) == *client),
    };
    Client::ALL.into_iter().find(has)
}

/// The folders that sessions were started in, newest first.
fn folders(state: &DaemonState) -> Vec<String> {
    let read = state.with_tasks(|tasks| {
        let mut newest: HashMap<&str, Secs> = HashMap::new();
        for task in tasks.records() {
            let host = task.host_id.as_ref();
            // A mission may make a folder for a worker, and it goes away with the worker.
            let worker = matches!(mission_of(task), Some((_, Role::Worker)));
            if host.is_none_or(|h| h == state.host_id()) && !worker && task.cwd.starts_with('/') {
                let at = newest.entry(&task.cwd).or_default();
                *at = task.created_at_secs.max(*at);
            }
        }
        let mut folders: Vec<_> = newest.into_iter().collect();
        folders.sort_unstable_by_key(|(folder, at)| (Reverse(*at), *folder));
        let folders = folders.into_iter().take(FOLDERS);
        folders.map(|(folder, _)| folder.to_owned()).collect()
    });
    read.unwrap_or_default()
}

/// The folder for a choice that names none.
pub(crate) fn last_folder(state: &DaemonState) -> String {
    choices(state).folders.swap_remove(0)
}

pub(crate) async fn set_default(state: &DaemonState, choice: Choice) -> Reply {
    let writer = state.clone();
    let saved = crate::blocking::run(move || {
        change(&writer, |saved| {
            saved.chosen = true;
            choice::make_default(&mut saved.choices, &choice);
        })
    });
    if !matches!(saved.await, Ok(Ok(()))) {
        let say = "Vapor couldn't save the default.";
        return Err(No::new(Refusal::Failed, say));
    }
    super::touch(state);
    Ok(HomeReply::Done)
}

/// Remembers what the person started and where. Call it once for each session or mission that
/// a person starts, and never for a mission's worker.
pub(crate) fn started(state: &DaemonState, choice: &Choice) {
    // The session runs. Losing this only costs the person a few keys next time.
    if change(state, |saved| choice::remember(&mut saved.choices, choice)).is_ok() {
        super::touch(state);
    }
}

/// The person typed `vapor` in this folder, so what they write next most likely belongs there.
pub(crate) fn typed_in(state: &DaemonState, folder: String) {
    let at = DaemonState::now_secs();
    let typed = Some(TypedIn { folder, at });
    // The screen opens all the same. Losing this only costs the person a few keys.
    if change(state, |saved| saved.choices.typed = typed).is_ok() {
        super::touch(state);
    }
}

#[cfg(test)]
#[path = "models_tests.rs"]
mod tests;
