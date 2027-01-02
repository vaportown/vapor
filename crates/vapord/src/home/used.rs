// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What sessions and missions used, on every login.
//!
//! The clients write down what each answer used, and `vapor_providers::used` reads that. Every
//! half minute this looks for what is new and adds it to the sums in the database. One fuel is
//! one US cent at the price of the API, and only Trail knows the prices. Whatever has no
//! numbers or no price makes the sum "at least".
//!
//! All of it happens in the background. The screen gets what the last look found.

mod history;
mod letters;

use crate::state::DaemonState;
use crate::tasks::EARLIER;
use crate::trail::pricing::{self, Probe};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};
use vapor_core::missions::{FUEL, Week, whole};
use vapor_proto::home::{Client, Gap, MissionFuel, Secs, TokenRate};
use vapor_proto::{AccountId, AccountRecord, NATIVE_SESSION_FACET, ProviderKind, TaskRecord};
use vapor_providers::manager_turn::Transcripts;
use vapor_providers::used::{self, Answer, Helpers, Reader, Writer};
use vapor_store::VaporStore;
use vapor_store::locks::Mutex;
use vapor_store::used::{Counted, Tokens, UsedAnswer, UsedDay, UsedFile};

const LOOK: Duration = Duration::from_secs(30);
/// While there is more to read than one look may.
const SOON: Duration = Duration::from_secs(1);
/// How much one look reads, and how much of it the database gets at once.
const MOST: u64 = 16 << 20;
const PART: u64 = 4 << 20;
/// Maximum answers written per `count_used` transaction so urgent event appends
/// can interleave between chunks.
const COUNT_USED_BATCH: usize = 200;
/// A client may write its last lines after its mission was archived.
const QUIET: Duration = Duration::from_secs(60);
/// Look less often for the files of sessions that have been quiet this long.
const SEARCH: Secs = 600;
const DAY: Secs = 86_400;
/// So many looks in a row that came to nothing are no moment's trouble.
const TRIES: u32 = 4;
/// So many days later, no copy of an answer counts, so nobody has to remember the answer.
const REMEMBERED: i64 = 60;

/// What the last look found out about a mission.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Shown {
    pub(crate) code: String,
    pub(crate) fuel: Option<MissionFuel>,
    /// The same seven days for the mission's limit. The screen doesn't get them.
    pub(crate) week: Option<Week>,
}

/// What the last look found.
#[derive(Debug, Default)]
pub(crate) struct Board {
    shown: Mutex<HashMap<String, Shown>>,
    charts: Mutex<history::Charts>,
    panes: Mutex<HashMap<String, std::sync::Weak<()>>>,
    rates: Mutex<Option<[TokenRate; 3]>>,
    /// The looks in a row that came to nothing.
    failed: AtomicU32,
    pub(crate) wake: tokio::sync::Notify,
}

impl Board {
    pub(crate) fn rates(&self) -> Option<[TokenRate; 3]> {
        *self.rates.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put_rates(&self, rates: Option<[TokenRate; 3]>) -> bool {
        let mut shown = self.rates.lock().unwrap_or_else(|e| e.into_inner());
        let changed = *shown != rates;
        *shown = rates;
        changed
    }

    pub(crate) fn of(&self, mission: &str) -> Shown {
        let shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        let mut its = shown.get(mission).cloned().unwrap_or_default();
        if self.fails() {
            // The mission may have used more since, and may be at its limit by now.
            its.week = None;
            its.fuel = its.fuel.map(incomplete);
        }
        its
    }

    /// Whether Vapor has tried for minutes and couldn't count.
    pub(crate) fn fails(&self) -> bool {
        self.failed.load(Ordering::Relaxed) >= TRIES
    }

    /// Notes whether a look came to its end. Says whether the screen has something new to show.
    fn ended(&self, whole: bool) -> bool {
        let before = self.fails();
        let failed = self.failed.load(Ordering::Relaxed).saturating_add(1);
        self.failed
            .store(if whole { 0 } else { failed }, Ordering::Relaxed);
        self.fails() != before
    }

    /// As if one look after another had come to nothing.
    #[cfg(test)]
    pub(crate) fn fail(&self) {
        self.failed.store(TRIES, Ordering::Relaxed);
    }

    /// As if a look had found this.
    #[cfg(test)]
    pub(crate) fn set(&self, mission: &str, week: Week) {
        self.failed.store(0, Ordering::Relaxed);
        let shown = Shown {
            week: Some(week),
            ..Shown::default()
        };
        let mut all = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        all.insert(mission.into(), shown);
    }

    /// Says whether the screen has something new to show.
    fn put(&self, new: &HashMap<String, Shown>) -> bool {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        let news = *shown != *new;
        if news {
            // A backlog can defer the chart scan. Withdraw the old bars
            // before publishing a changed total, even for a partial count.
            let mut charts = self.charts.lock().unwrap_or_else(|e| e.into_inner());
            charts.missions.retain(|id, _| {
                new.get(id)
                    .is_some_and(|next| shown.get(id).is_some_and(|old| old.week == next.week))
            });
        }
        shown.clone_from(new);
        news
    }
}

pub(crate) async fn keep(state: DaemonState) {
    let mut books = Books::default();
    let mut said = String::new();
    loop {
        let (daemon, handle) = (state.clone(), tokio::runtime::Handle::current());
        let looked = crate::blocking::run(move || {
            let looked = books.look_at(&daemon, &handle);
            (books, looked)
        });
        let (back, looked) = match looked.await {
            Ok((back, looked)) => (back, looked),
            Err(why) => (Books::default(), Err(why.to_string())),
        };
        books = back;
        if state.used().ended(books.whole) {
            super::touch(&state);
        }
        let (more, why) = match looked {
            Ok(more) => (more, String::new()),
            Err(why) => (false, why),
        };
        if why != said && !why.is_empty() {
            eprintln!("vapord: can't count what the missions used: {why}");
        }
        said = why;
        let next = pause(&state, more);
        if books.whole {
            tokio::select! {
                () = next => {}
                () = state.used().wake.notified() => {}
            }
        } else {
            // A moment's trouble fails one look, however often somebody asks for another.
            next.await;
        }
    }
}

/// [usage.line] Give other writers a turn between batches. Without Home,
/// keep the background pace until a screen opens. A failed scan or a
/// current meter keeps the full interval.
async fn pause(state: &DaemonState, more: bool) {
    if !more {
        tokio::time::sleep(LOOK).await;
        return;
    }
    let signal = state.home_signal();
    let opened = signal.screen_opened.notified();
    if signal.looks.any() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    } else {
        tokio::select! {
            () = tokio::time::sleep(SOON) => {}
            () = opened => {}
        }
    }
}

/// Adds what a turn of a manager used, or that nobody knows. Such a turn keeps no conversation,
/// so there is no file to read. A turn that runs again on another login begins at another time.
pub(crate) fn add_turn(
    state: &DaemonState,
    (mission, turn, now): (&str, u64, Secs),
    provider: ProviderKind,
    used: Option<&[(String, used::Tokens)]>,
) {
    let answer = |model: &str, tokens| UsedAnswer {
        id: used::id("manager", &format!("{mission}/{turn}/{now}/{model}")),
        at: now,
        day: day(now, offset(now)),
        client: client(provider),
        model: model.into(),
        tokens,
    };
    let answers: Vec<_> = match used {
        // A login that refused the turn at its limit reports an empty list.
        // No model ran. A missing receipt for a turn that ran is unknown.
        Some(used) => {
            let each = used.iter();
            let each = each.map(|(model, tokens)| {
                let known = *tokens != used::Tokens::default();
                answer(model, known.then(|| numbers(tokens)))
            });
            each.collect()
        }
        None => vec![answer("", None)],
    };
    let db = state.vapor_store().map_err(|e| e.to_string());
    if let Err(why) = db.and_then(|db| db.count_used(mission, None, &answers, now)) {
        eprintln!("vapord: can't count what a manager used: {why}");
    }
    state.used().wake.notify_one();
}

const fn client(provider: ProviderKind) -> &'static str {
    provider.as_str()
}

const fn numbers(t: &used::Tokens) -> Tokens {
    [
        t.input,
        t.cache_read,
        t.cache_write,
        t.cache_write_hour,
        t.output,
    ]
}

/// Days begin at midnight where the person is.
fn day(at: Secs, offset: i32) -> i64 {
    let at = i64::try_from(at).unwrap_or(i64::MAX - i64::from(i32::MAX));
    (at + i64::from(offset)).div_euclid(86_400)
}

fn offset(at: Secs) -> i32 {
    vapor_os::terminal::utc_offset(at).unwrap_or(0)
}

/// The quotes have the same order as the probes. A missing rate is
/// local to a probe. A broken reply invalidates the entire batch.
type Ask<'a> = dyn FnMut(&[Probe<'_>]) -> Result<Vec<Option<u64>>, ()> + 'a;

/// Where and when a look happens.
struct At<'a> {
    home: &'a Path,
    logins: &'a [AccountRecord],
    now: Secs,
    /// The time after reading a chunk, possibly later than this scan began.
    read_at: &'a dyn Fn() -> Secs,
    /// How far the clock on the wall is from UTC at a time, in seconds.
    offset: &'a dyn Fn(Secs) -> i32,
}

/// Helpers belong to the session that started them, even after it changes logins.
#[derive(Clone, PartialEq, Eq)]
struct Owner {
    login: AccountId,
    root: String,
}

/// A conversation file and the cursor of its last committed answer.
struct Followed {
    path: PathBuf,
    owner: Option<Owner>,
    since: Secs,
    reader: Reader,
    /// How it was when it was read to the end.
    done: Option<(u64, Option<SystemTime>)>,
}

/// [usage.line] Keep the order in which we found the files. Build the
/// path index only if this pass discovers a conversation or a helper.
struct Listing<'a> {
    rows: &'a mut Vec<Followed>,
    positions: Option<HashMap<PathBuf, usize>>,
}

impl<'a> Listing<'a> {
    fn new(rows: &'a mut Vec<Followed>) -> Self {
        Self {
            rows,
            positions: None,
        }
    }

    fn follow(&mut self, path: PathBuf, reader: Reader, since: Secs, owner: Option<Owner>) {
        let positions = self.positions.get_or_insert_with(|| {
            self.rows
                .iter()
                .enumerate()
                .map(|(i, file)| (file.path.clone(), i))
                .collect()
        });
        if let Some(&i) = positions.get(&path) {
            let file = &mut self.rows[i];
            file.since = file.since.min(since);
            if file.owner.is_none() {
                file.owner = owner;
            }
        } else {
            positions.insert(path.clone(), self.rows.len());
            self.rows.push(Followed {
                path,
                owner,
                since,
                reader,
                done: None,
            });
        }
    }
}

/// What a look remembers for the next one. After a restart it comes back from the database.
#[derive(Default)]
struct Books {
    files: HashMap<String, Vec<Followed>>,
    missions: Sources,
    personal: Sources,
    readers: HashMap<String, history::Session>,
    recent: Option<history::Saved>,
    sessions: Vec<Followed>,
    pruned: Option<Secs>,
    catching_up: bool,
    prices: Prices,
    chart_prices: Prices,
    shown: HashMap<String, Shown>,
    today: Option<i64>,
    /// Everything was read once since the daemon started.
    counted: bool,
    /// The last look came to its end.
    whole: bool,
}

/// Discovery is separate so opening an ordinary session can never take an
/// answer away from the accounting for a mission.
#[derive(Default)]
struct Sources {
    /// For missing files, remember the session's last change and the last search.
    found: HashSet<(String, AccountId)>,
    missing: HashMap<(String, AccountId), (Secs, Secs)>,
    helpers: Helpers,
}

/// Only a quiet scan can finish counting an archived mission.
enum Scan {
    Quiet,
    Active,
    Partial,
}

/// Whether the chart can use the meter's file list for this pass.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Meter {
    CatchingUp,
    /// A warning or the last catch-up pass can leave discovery unfinished.
    CheckFiles,
    Current,
}

impl Books {
    fn look_at(
        &mut self,
        state: &DaemonState,
        handle: &tokio::runtime::Handle,
    ) -> Result<bool, String> {
        let db = state.vapor_store().map_err(|e| e.to_string())?;
        let trail = crate::trail::executable();
        let mut ask = |probes: &[Probe<'_>]| {
            let path = trail.as_deref().ok_or(())?;
            handle.block_on(pricing::rates(path, probes)).ok_or(())
        };
        let at = At {
            home: &state.effective_home_dir(),
            logins: &handle.block_on(state.accounts()),
            now: DaemonState::now_secs(),
            offset: &offset,
            read_at: &DaemonState::now_secs,
        };
        self.refresh(state, &db, &at, &mut ask)
    }

    fn refresh(
        &mut self,
        state: &DaemonState,
        db: &VaporStore,
        at: &At<'_>,
        ask: &mut Ask<'_>,
    ) -> Result<bool, String> {
        let missions = self.look(db, at, ask);
        if state.used().put(&self.shown) {
            super::touch(state);
        }
        if !self.whole {
            return missions;
        }
        // [sessions.live] A mission warning and a session backlog can
        // arrive together. Preserve the warning and check both counters
        // before relying on their list of helpers.
        let meter = if matches!(missions, Ok(true)) {
            Meter::CatchingUp
        } else {
            let skipped_discovery = self.catching_up;
            match self.count_rates(state, db, at) {
                Ok(true) => Meter::CatchingUp,
                Ok(false) if !skipped_discovery && missions.is_ok() => Meter::Current,
                _ => Meter::CheckFiles,
            }
        };
        let started = tokio::time::Instant::now();
        let time_left = || started.elapsed() < SOON;
        if self.charts(state, db, at, meter, time_left, ask) {
            // The reader already yielded to accounting. Resume on the
            // next turn without adding the meter's one-second delay.
            state.used().wake.notify_one();
        }
        missions.map(|_| meter == Meter::CatchingUp)
    }

    /// A failure in the rate display must never change whether a
    /// mission can work under its fuel limit.
    fn count_rates(
        &mut self,
        state: &DaemonState,
        db: &VaporStore,
        at: &At<'_>,
    ) -> Result<bool, String> {
        let sessions = if self.catching_up {
            Vec::new()
        } else {
            let since = at.now.saturating_sub(vapor_store::token_rates::HISTORY);
            state
                .with_tasks(|tasks| {
                    tasks
                        .records()
                        .filter(|task| {
                            task.updated_at_secs >= since
                                || super::sessions::state_of(task)
                                    != vapor_proto::home::SessionState::Closed
                        })
                        .filter(|task| {
                            super::sessions::is_here(state, task)
                                && !task.uses_connection()
                                && vapor_proto::missions::mission_of(task).is_none()
                                && (task.facets.contains_key(NATIVE_SESSION_FACET)
                                    || task.facets.contains_key(EARLIER))
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        };
        let more = self.count_sessions(db, at, &sessions);
        let rates = match more {
            Ok(true) => return more,
            Ok(false) => {
                let files = self.sessions.iter().chain(self.files.values().flatten());
                let records = files.flat_map(|file| {
                    file.reader.agents().filter_map(|agent| {
                        let owner = file.owner.as_ref()?;
                        Some((
                            &owner.login,
                            owner.root.as_str(),
                            agent,
                            file.done.is_some(),
                        ))
                    })
                });
                super::usage::agents::observe(state, at.now, at.logins, records);
                db.token_rates(at.now).unwrap_or_default()
            }
            Err(_) => None,
        };
        if state.used().put_rates(rates) {
            super::touch(state);
        }
        more
    }

    /// [usage.line] Restore each cursor only after rediscovering its session
    /// from the local task list. Finish the backlog before showing any totals.
    fn count_sessions(
        &mut self,
        db: &VaporStore,
        at: &At<'_>,
        tasks: &[TaskRecord],
    ) -> Result<bool, String> {
        let today = at.now / DAY;
        if !self.catching_up && self.pruned != Some(today) {
            db.prune_tokens(at.now)?;
            self.pruned = Some(today);
            self.personal = Sources::default();
            self.sessions.clear();
        }
        let mut transcripts = Transcripts::default();
        let mut files = Listing::new(&mut self.sessions);
        for task in tasks {
            self.personal.watch(task, at, &mut files, &mut transcripts);
        }
        if !self.catching_up {
            self.personal.rollouts(
                files.rows.iter(),
                at.now,
                at.now.saturating_sub(vapor_store::token_rates::HISTORY),
            );
        }
        let mut left = MOST;
        self.personal.count(db, None, &mut files, at, &mut left)?;
        self.catching_up = left == 0;
        Ok(self.catching_up)
    }

    /// Says whether there is more to read.
    fn look(&mut self, db: &VaporStore, at: &At<'_>, ask: &mut Ask<'_>) -> Result<bool, String> {
        self.whole = false;
        let (mut missions, began) = db.counted_missions(at.now)?;
        letters::keep(db, &mut missions)?;
        let today = day(at.now, (at.offset)(at.now));
        let new_day = self.today != Some(today);
        if new_day {
            db.forget_used(today - REMEMBERED - 1)?;
        }
        let mut why = None;
        // What can't be read of one mission doesn't stop the others.
        let mut partly = HashSet::new();
        let open = |m: &&Counted| !m.settled;
        let mut transcripts = Transcripts::default();
        for mission in missions.iter().filter(open) {
            match self.sessions(db, mission, began, at, &mut transcripts) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => why = Some(e),
            }
            partly.insert(&mission.id);
        }
        let files = missions
            .iter()
            .filter(open)
            .filter_map(|m| self.files.get(&m.id))
            .flatten();
        self.missions.rollouts(files, at.now, 0);
        let mut left = MOST;
        for mission in missions.iter().filter(open) {
            let mut files = Listing::new(self.files.entry(mission.id.clone()).or_default());
            match self
                .missions
                .count(db, Some(&mission.id), &mut files, at, &mut left)
            {
                Ok(Scan::Quiet) if mission.archived && !partly.contains(&mission.id) => {
                    db.settle_used(&mission.id, mission.revision)?;
                    self.files.remove(&mission.id);
                }
                Ok(Scan::Partial) => {
                    partly.insert(&mission.id);
                }
                Ok(_) => {}
                Err(e) => {
                    why = Some(e);
                    partly.insert(&mission.id);
                }
            }
        }
        self.counted |= left > 0 || why.is_some();
        let mut answers = true;
        for mission in &missions {
            let old = self.shown.get(&mission.id);
            let code = mission.code.as_ref().map(|(_, _, code)| code.clone());
            let code = code.unwrap_or_default();
            if mission.settled && !new_day && old.is_some_and(|old| old.code == code) {
                continue;
            }
            let days = db.used_days(&mission.id)?;
            for group in days.chunks(pricing::MODELS) {
                let metered = group.iter().filter(|day| day.tokens != [0; 5]);
                Price::load(&mut self.prices, None, metered, at.now, &mut answers, ask);
            }
            let (mut fuel, mut week) = fuel(&days, at, &mut |day| Price::lookup(&self.prices, day));
            if partly.contains(&mission.id) {
                week.at_least = true;
                fuel = fuel.map(incomplete);
            }
            let week = self.counted.then_some(week);
            self.shown
                .insert(mission.id.clone(), Shown { code, fuel, week });
        }
        self.whole = true;
        // Without prices there may be nothing to show, and then the next look tries again.
        self.today = answers.then_some(today);
        match why {
            Some(why) => Err(why),
            None => Ok(left == 0),
        }
    }

    /// Finds the files of a mission's sessions. A missing file can arrive later.
    fn sessions(
        &mut self,
        db: &VaporStore,
        mission: &Counted,
        began: Secs,
        at: &At<'_>,
        transcripts: &mut Transcripts,
    ) -> Result<bool, String> {
        if !self.files.contains_key(&mission.id) {
            let files = db.used_files(&mission.id)?.into_iter().filter_map(|file| {
                Some(Followed {
                    path: file.path.into(),
                    owner: None,
                    since: file.since,
                    reader: serde_json::from_str(&file.reader).ok()?,
                    done: None,
                })
            });
            self.files.insert(mission.id.clone(), files.collect());
        }
        let unknown = |client, name: &str, when| UsedAnswer {
            id: used::id(client, name),
            at: when,
            day: day(when, (at.offset)(when)),
            client,
            model: String::new(),
            tokens: None,
        };
        let mut gaps = Vec::new();
        if mission.created < began {
            // Nobody wrote down which conversations it had before that, or its manager's turns.
            gaps.push(unknown("vapor", &mission.id, began));
        }
        let mut complete = true;
        let mut files = Listing::new(self.files.entry(mission.id.clone()).or_default());
        for task in db.mission_sessions(&mission.id)? {
            if super::sessions::client(&task) == Client::OpenCode {
                // Vapor reads no numbers from it, so the days on which it worked are unknown.
                let when = task.updated_at_secs;
                let name = format!("{}/{}", task.id, day(when, (at.offset)(when)));
                gaps.push(unknown("opencode", &name, when));
                continue;
            }
            complete &= self.missions.watch(&task, at, &mut files, transcripts);
        }
        if !gaps.is_empty() {
            db.count_used(&mission.id, None, &gaps, at.now)?;
        }
        Ok(complete)
    }
}

impl Sources {
    fn watch(
        &mut self,
        task: &TaskRecord,
        at: &At<'_>,
        files: &mut Listing<'_>,
        transcripts: &mut Transcripts,
    ) -> bool {
        let mut complete = true;
        let now = task.facets.get(NATIVE_SESSION_FACET);
        let earlier = task.facets.get(EARLIER).and_then(|all| all.as_array());
        for its in now.into_iter().chain(earlier.into_iter().flatten()) {
            complete &= self.conversation(task, its, at, files, transcripts);
        }
        complete
    }

    /// The file of one of a session's conversations, once for each login that has it.
    fn conversation(
        &mut self,
        task: &TaskRecord,
        its: &serde_json::Value,
        at: &At<'_>,
        files: &mut Listing<'_>,
        transcripts: &mut Transcripts,
    ) -> bool {
        let Some(id) = its["id"].as_str() else {
            return false;
        };
        let login = its["account_id"].as_str().map(|id| AccountId(id.into()));
        let Some(account) = login.or_else(|| task.account_id.clone()) else {
            return false;
        };
        let key = (id.to_owned(), account);
        if key.1.0 == super::models::OPENCODE || self.found.contains(&key) {
            return true;
        }
        let changed = task.updated_at_secs;
        if at.now.saturating_sub(changed) > SEARCH
            && let Some(&(before, searched)) = self.missing.get(&key)
            && before == changed
            && searched <= at.now
            && at.now - searched < SEARCH
        {
            return false;
        }
        let login = at.logins.iter().find(|login| login.id == key.1);
        // Older records don't name the client.
        let client = its["provider"].as_str().unwrap_or(task.provider.as_str());
        let login = login.filter(|login| login.provider.as_str() == client);
        let Some((provider, path)) = login.and_then(|login| {
            Some((
                login.provider,
                transcripts.find(login, at.home, &task.cwd, id)?,
            ))
        }) else {
            self.missing.insert(key, (changed, at.now));
            return false;
        };
        let writer = Writer::subscription(provider);
        let path = if provider == ProviderKind::Grok {
            vapor_providers::grok::usage_path(&path)
        } else {
            path
        };
        self.missing.remove(&key);
        let owner = Owner {
            login: key.1.clone(),
            root: id.to_owned(),
        };
        self.found.insert(key);
        files.follow(
            path,
            Reader::new(writer, id),
            task.created_at_secs,
            Some(owner),
        );
        true
    }

    /// Look in each Codex folder once for all of its sessions.
    fn rollouts<'a>(&mut self, files: impl Iterator<Item = &'a Followed>, now: Secs, oldest: Secs) {
        let mut folders = HashMap::<PathBuf, Secs>::new();
        for file in files {
            if let Some(sessions) = file.reader.codex_sessions(&file.path) {
                let since = folders.entry(sessions.to_owned()).or_insert(now);
                *since = file.since.max(oldest).min(*since);
            }
        }
        for (sessions, since) in folders {
            self.helpers.rollouts(&sessions, since, now);
        }
    }

    fn follow_helpers(&mut self, files: &mut Listing<'_>, next: usize) {
        let file = &files.rows[next];
        let since = file.since;
        let helpers = self.helpers.of(&file.path, &file.reader);
        if !helpers.is_empty() {
            let owner = file.owner.clone();
            for (path, reader) in helpers {
                files.follow(path, reader, since, owner.clone());
            }
        }
    }

    /// Keep counting other files if one disappears. Retry the missing file from
    /// its saved cursor so its return can restore the exact total.
    fn count(
        &mut self,
        db: &VaporStore,
        mission: Option<&str>,
        files: &mut Listing<'_>,
        at: &At<'_>,
        left: &mut u64,
    ) -> Result<Scan, String> {
        let mut next = 0;
        let mut quiet = true;
        let mut partial = false;
        while next < files.rows.len() {
            self.follow_helpers(files, next);
            let file = &mut files.rows[next];
            if mission.is_none()
                && file.done.is_none()
                && file.reader.at() == 0
                && let Some(saved) = db.token_reader(&file.path.to_string_lossy())?
                && let Ok(reader) = serde_json::from_str::<Reader>(&saved)
                && reader.writer == file.reader.writer
                && reader.own == file.reader.own
            {
                file.reader = reader;
            }
            next += 1;
            // Keep the cursor for retries, but only a verified file can
            // renew a helper's activity or contribute a complete minute.
            let previous = file.done.take();
            let Some(meta) = file.path.metadata().ok().filter(|m| m.is_file()) else {
                partial = true;
                continue;
            };
            let changed = meta.modified().ok();
            let age = changed.and_then(|changed| changed.elapsed().ok());
            quiet &= age.is_some_and(|age| age > QUIET);
            let whole = Some((meta.len(), changed));
            if previous == whole {
                file.done = whole;
                continue;
            }
            loop {
                if *left == 0 {
                    return Ok(Scan::Partial);
                }
                let Ok(rest) = part(db, mission, file, at, left)? else {
                    partial = true;
                    break;
                };
                if !rest {
                    file.done = whole;
                    break;
                }
            }
        }
        Ok(if partial {
            Scan::Partial
        } else if quiet {
            Scan::Quiet
        } else {
            Scan::Active
        })
    }
}

type Prices = HashMap<(&'static str, String), Price>;

impl Price {
    /// A session chart may use a known mission price. Its own quotes,
    /// including missing prices, can never affect a mission's limit.
    fn load<'a>(
        prices: &mut Prices,
        known: Option<&Prices>,
        rows: impl Iterator<Item = &'a UsedDay>,
        now: Secs,
        answers: &mut bool,
        ask: &mut Ask<'_>,
    ) {
        // Several days, or two client spellings, can share the same rates.
        // Each distinct context may cross a different price threshold.
        let mut wanted = std::collections::BTreeMap::new();
        for day in rows {
            let Some((provider, model)) = listed(&day.client, &day.model) else {
                continue;
            };
            let entry = prices.entry((provider, model.to_owned()));
            let known = known.and_then(|rates| rates.get(entry.key()));
            let price = entry.or_default();
            if let Some(known) = known
                && known.asked > price.asked
            {
                *price = known.clone();
            }
            if !*answers {
                continue;
            }
            let good = if price.rates == [None; 5] {
                DAY / 24
            } else {
                DAY
            };
            let renew = price
                .asked
                .is_none_or(|asked| now.saturating_sub(asked) > good);
            let check = u32::try_from(day.largest).is_ok()
                && if renew {
                    day.largest > PROBE
                } else {
                    price.rates[0].is_some()
                        && day.largest > price.usual
                        && day.largest < price.dearer
                };
            if renew || check {
                let (_, contexts) = wanted
                    .entry((provider, model))
                    .or_insert_with(|| (renew, Vec::new()));
                if check {
                    contexts.push(day.largest);
                }
            }
        }
        if wanted.is_empty() {
            return;
        }
        let mut probes = Vec::new();
        for (&(provider, model), (renew, contexts)) in &mut wanted {
            let mut add = |tokens| {
                probes.push(Probe {
                    provider,
                    model,
                    tokens,
                })
            };
            if *renew {
                for kind in 0..5 {
                    let mut tokens = [0; 5];
                    tokens[kind] = PROBE;
                    add(tokens);
                }
            }
            contexts.sort_unstable();
            contexts.dedup();
            for &size in contexts.iter() {
                add([size, 0, 0, 0, 0]);
            }
        }
        let Some(reply) = ask(&probes).ok().filter(|v| v.len() == probes.len()) else {
            *answers = false;
            return;
        };
        let mut amounts = reply.into_iter();
        for ((provider, model), (renew, contexts)) in wanted {
            let price = prices.entry((provider, model.to_owned())).or_default();
            if renew {
                *price = Price {
                    rates: std::array::from_fn(|_| amounts.next().unwrap()),
                    usual: PROBE,
                    dearer: u64::MAX,
                    asked: Some(now),
                    silent: false,
                };
            }
            for size in contexts {
                let amount = amounts.next().unwrap();
                if price.rates[0].is_some() && size < price.dearer {
                    if amount.is_some() {
                        price.usual = size;
                    } else {
                        price.dearer = size;
                    }
                }
            }
        }
    }

    fn lookup(prices: &Prices, day: &UsedDay) -> Price {
        let Some((provider, model)) = listed(&day.client, &day.model) else {
            return Price::default();
        };
        let mut price = prices
            .get(&(provider, model.to_owned()))
            .cloned()
            .unwrap_or_default();
        price.silent = price.asked.is_none();
        price
    }
}

/// Reads one part of a file into the database. Says whether more is left, or that the file
/// can't be read.
fn part(
    db: &VaporStore,
    mission: Option<&str>,
    file: &mut Followed,
    at: &At<'_>,
    left: &mut u64,
) -> Result<Result<bool, ()>, String> {
    let mut reader = file.reader.clone();
    let Ok((answers, rest)) = reader.read(&file.path, PART.min(*left)) else {
        return Ok(Err(()));
    };
    let oldest = at.now.saturating_sub(REMEMBERED.unsigned_abs() * DAY);
    let since = file.since.max(oldest);
    let answer = |answer: Answer| UsedAnswer {
        id: answer.id,
        at: answer.at,
        day: day(answer.at, (at.offset)(answer.at)),
        client: reader.writer.client(),
        model: answer.model,
        tokens: answer.tokens.as_ref().map(numbers),
    };
    let its = answers.into_iter().filter(|answer| answer.at >= since);
    let its: Vec<_> = its.map(answer).collect();
    let row = UsedFile {
        path: file.path.to_string_lossy().into_owned(),
        since: file.since,
        reader: serde_json::to_string(&reader).map_err(|e| e.to_string())?,
    };
    // A client may have appended the last answer since discovery began.
    // Check its timestamp against the end of this read before saving the cursor.
    write_used_chunks(db, mission, &row, &its, (at.read_at)())?;
    let read = reader.at().saturating_sub(file.reader.at());
    *left = left.saturating_sub(read.max(1));
    file.reader = reader;
    Ok(Ok(rest))
}

/// Persists `answers` in bounded transactions so urgent event appends can interleave
/// between chunks. `used_answers` and `used_days` are idempotent per `answer.id`, so
/// saving the reader cursor on the final chunk stays crash-safe.
fn write_used_chunks(
    db: &VaporStore,
    mission: Option<&str>,
    row: &UsedFile,
    answers: &[UsedAnswer],
    now: Secs,
) -> Result<(), String> {
    let write = |file, answers: &[UsedAnswer]| match mission {
        Some(id) => db.count_used(id, file, answers, now),
        None => db.count_tokens(file, answers, now),
    };
    if answers.is_empty() {
        return write(Some(row), &[]);
    }
    let mut chunks = answers.chunks(COUNT_USED_BATCH).peekable();
    while let Some(chunk) = chunks.next() {
        let file = chunks.peek().is_none().then_some(row);
        write(file, chunk)?;
    }
    Ok(())
}

/// So many tokens tell what a kind of them costs, to the last digit that prices have.
const PROBE: u64 = 100_000;
// Trail says what they cost in millionths of a fuel.
const _: () = assert!(FUEL == PROBE as u128 * 1_000_000);

/// What a model costs.
#[derive(Debug, Clone, Default)]
struct Price {
    /// For [`PROBE`] tokens of each kind, in millionths of a fuel.
    rates: [Option<u64>; 5],
    /// An answer that read this much has the usual price.
    usual: u64,
    /// One that read this much has another, and Trail doesn't say which.
    dearer: u64,
    asked: Option<Secs>,
    /// Trail hasn't said yet whether it knows a price.
    silent: bool,
}

/// How Trail's price list names a model.
fn listed<'a>(client: &str, model: &'a str) -> Option<(&'static str, &'a str)> {
    // `claude-opus-5-6[1m]` can read more, at the same price.
    let model = model.split('[').next().unwrap_or(model);
    let word = |c: char| c.is_ascii_alphanumeric() || "-_.:".contains(c);
    if model.is_empty() || model.len() > 128 || !model.chars().all(word) {
        return None;
    }
    let kind = ProviderKind::parse_str(client)?;
    let (kind, model) = if kind == ProviderKind::Antigravity && model.starts_with("claude-") {
        let level = ["-low", "-medium", "-high", "-xhigh", "-max", "-persistent"];
        let plain = level.iter().find_map(|end| model.strip_suffix(end));
        (ProviderKind::Claude, plain.unwrap_or(model))
    } else {
        (kind, model)
    };
    Some((vapor_providers::trail::provider(kind), model))
}

// [missions.fuel] An unsupported provider must not interrupt the other
// clients' price queries. A missing program is a different failure.
#[tokio::test]
async fn an_unpriced_login_leaves_the_price_service_available() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("absent");
    assert_eq!(listed("grok", "grok-4.7"), Some(("xai", "grok-4.7")));
    let query = |provider, model| Probe {
        provider,
        model,
        tokens: [1, 0, 0, 0, 0],
    };
    assert!(
        pricing::rates(&path, &[query("xai", "grok-4.7")])
            .await
            .is_none()
    );
    assert_eq!(
        pricing::rates(&path, &[query("other", "unknown")]).await,
        Some(vec![None])
    );
    assert!(
        pricing::rates(&path, &[query("openai", "test")])
            .await
            .is_none()
    );
}

// [missions.fuel] A malformed success must never contribute to a mission total.
#[tokio::test]
async fn a_price_needs_a_basis_even_for_a_mission() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("trail");
    vapor_test_support::write_executable(
        &bin,
        r#"#!/bin/sh
cat >/dev/null
echo '[{"microfuel":3}]'
"#,
        0o700,
    );
    let probe = Probe {
        provider: "openai",
        model: "test",
        tokens: [1, 0, 0, 0, 0],
    };
    assert!(pricing::rates(&bin, &[probe]).await.is_none());
}

/// Something of the last seven days may be missing.
fn incomplete(fuel: MissionFuel) -> MissionFuel {
    MissionFuel {
        gap: Some(Gap::Week),
        ..fuel
    }
}

/// A long context or an unknown rate makes the priced part a lower bound.
fn amount(day: &UsedDay, price: &Price) -> (u128, bool) {
    let mut gap = day.unknown > 0 || day.largest > price.usual;
    let mut cost = 0_u128;
    for (tokens, rate) in day.tokens.iter().zip(price.rates) {
        match rate {
            Some(rate) => cost = cost.saturating_add(u128::from(*tokens) * u128::from(rate)),
            None => gap |= *tokens > 0,
        }
    }
    (cost, gap)
}

/// Adds up what a mission used, at today's prices.
fn fuel(
    days: &[UsedDay],
    at: &At<'_>,
    price: &mut dyn FnMut(&UsedDay) -> Price,
) -> (Option<MissionFuel>, Week) {
    let utc_offset = (at.offset)(at.now);
    let today = day(at.now, utc_offset);
    let midnight = |day: i64| {
        let begins = |offset: i32| day * 86_400 - i64::from(offset);
        let about = u64::try_from(begins(utc_offset)).unwrap_or(0);
        u64::try_from(begins((at.offset)(about))).unwrap_or(0)
    };
    // Today and the six days before it.
    let mut week = Week {
        days: [0, 1, 2, 3, 4, 5, 6].map(|ago| (0, midnight(today - ago + 7))),
        at_least: false,
        unsure: false,
        utc_offset,
    };
    let (mut all, mut all_at_least) = (0_u128, false);
    for day in days {
        let known = day.tokens == [0; 5];
        let price = if known { Price::default() } else { price(day) };
        let (cost, gap) = amount(day, &price);
        all += cost;
        all_at_least |= gap;
        // A clock that was set back has written days that are yet to come.
        let ago = usize::try_from((today - day.day).max(0)).unwrap_or(usize::MAX);
        if let Some((used, _)) = week.days.get_mut(ago) {
            *used += cost;
            week.at_least |= gap;
            week.unsure |= price.silent;
        }
    }
    let fuel = MissionFuel {
        week: week.fuel(),
        all: whole(all),
        gap: match (week.at_least, all_at_least) {
            (true, _) => Some(Gap::Week),
            (false, true) => Some(Gap::All),
            (false, false) => None,
        },
    };
    ((!days.is_empty()).then_some(fuel), week)
}

#[cfg(test)]
#[path = "used_tests.rs"]
mod tests;
