// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What is left on each login, the forecast, and login maintenance.

mod acts;
pub(super) mod agents;
mod files;
pub(crate) mod items;
pub(crate) mod plans;
mod rows;

pub(crate) use acts::{act, add, login_command};
pub(crate) use agents::manager_agent;

use super::{No, Reply};
use crate::state::DaemonState;
use rows::Facts;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use vapor_core::missions::{manager_model, scaling::Windows};
use vapor_core::ranking::{
    account_limit_until, for_new_work, leaves_reserve, lifts_at, limit_is_a_guess, per_token,
    rank_key, reserve_holders,
};
use vapor_core::usage_outlook::steady;
use vapor_proto::home::{
    Change, Changed, Choices, Curve, Family, HomeReply, ModelRow, Outlook, Refusal, Room, Secs,
    Session, Usage, Uses,
};
use vapor_proto::missions::Status;
use vapor_proto::settings::Setting;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, ExclusiveSlotMeta, ExclusiveSlotState, HostId,
    ProviderKind, UsageSnapshot,
};
use vapor_providers::{claude_usage::SummaryWindows, model_cache};
use vapor_store::VaporStore;
use vapor_store::locks::{Mutex, MutexGuard};
use vapor_store::missions::Managed;

/// The history that the speeds and the forecast look at.
const LOOK: Secs = 7 * 24 * 3_600;

/// What the daemon remembers about usage from one read to the next.
#[derive(Debug, Default)]
pub(crate) struct Notes {
    pub(crate) plans: plans::Plans,
    same_client: AtomicBool,
    pub(crate) settings: crate::settings::Notes,
    /// Only writers wait here. A lease reads the reserve while holding the ledger.
    mission_changes: Mutex<()>,
    /// One look at the logins' files at a time, and none between an answer and its record.
    files: tokio::sync::Mutex<()>,
    /// What the last look found.
    uses: Mutex<BTreeMap<AccountId, Uses>>,
    /// The questions about the logins' files that the person can see.
    asked: Mutex<Vec<files::Question>>,
    /// Logins that the person took out of Vapor and that use another one's files. They get
    /// their own back.
    left: Mutex<Vec<AccountRecord>>,
    /// Whether a change of a login's files can wait for the end of a session.
    waits: AtomicBool,
    banked: Mutex<BTreeMap<AccountId, Banked>>,
    /// [missions.reserve] A restored or replaced meter is display data only.
    /// An extra worker needs the precise native reading verified this run.
    included: Mutex<BTreeMap<AccountId, (ProviderKind, UsageSnapshot)>>,
    /// Since when each claim that is under way runs.
    claims: Mutex<BTreeMap<AccountId, Secs>>,
    /// What was changed last about each login, or nothing until the event log has been read.
    changed: Mutex<Option<BTreeMap<AccountId, Change>>>,
    shown: Mutex<Option<Shown>>,
    agents: Mutex<agents::Activity>,
}

/// The free resets that a login can use.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Banked {
    /// When each expires, where the provider says so. The one that expires first comes first.
    pub ends: Vec<Option<Secs>>,
    /// Vapor knows how to claim them without the person.
    pub by_vapor: bool,
}

/// What a screen got last, and what it was made of.
#[derive(Debug)]
struct Shown {
    facts: Facts,
    minute: Secs,
    usage: Usage,
    /// When all of its curves were new.
    drawn: Secs,
}

fn lock<T>(notes: &Mutex<T>) -> MutexGuard<'_, T> {
    notes.lock().unwrap_or_else(|e| e.into_inner())
}

impl Notes {
    /// The person wants a session to stay with its client at a limit.
    pub(crate) fn same_client(&self) -> bool {
        self.same_client.load(Ordering::Relaxed)
    }

    /// Returns what it was before.
    pub(crate) fn keep_same_client(&self, on: bool) -> bool {
        self.same_client.swap(on, Ordering::Relaxed)
    }

    pub(crate) fn claims(&self) -> MutexGuard<'_, BTreeMap<AccountId, Secs>> {
        lock(&self.claims)
    }

    /// Codex names them with each reading. Claude's come from claude.ai.
    pub(crate) fn bank(&self, id: &AccountId, resets: Banked) {
        lock(&self.banked).insert(id.clone(), resets);
    }

    /// The end of the reset that a claim would use, and whether Vapor can claim it.
    pub(crate) fn offer(&self, id: &AccountId, now: Secs) -> Option<(Option<Secs>, bool)> {
        let mut all = lock(&self.banked);
        let banked = all.get_mut(id)?;
        banked.ends.retain(|by| by.is_none_or(|by| by > now));
        banked.ends.first().map(|by| (*by, banked.by_vapor))
    }

    /// A claim used the first one.
    pub(crate) fn spend(&self, id: &AccountId) {
        let mut all = lock(&self.banked);
        if let Some(banked) = all.get_mut(id).filter(|banked| !banked.ends.is_empty()) {
            banked.ends.remove(0);
        }
    }

    /// Vapor couldn't claim the first one, and leaves it to the person.
    pub(crate) fn leave(&self, id: &AccountId) {
        if let Some(banked) = lock(&self.banked).get_mut(id) {
            banked.by_vapor = false;
        }
    }

    /// Returns whether the logins' pages say something else than before.
    fn note_uses(&self, uses: BTreeMap<AccountId, Uses>) -> bool {
        let mut before = lock(&self.uses);
        let is_new = *before != uses;
        *before = uses;
        is_new
    }

    pub(crate) fn note_mission_meter(
        &self,
        account: &AccountRecord,
        included: bool,
        claude: Option<SummaryWindows>,
    ) {
        let mut known = lock(&self.included);
        // A partial reading cannot remove a five-hour limit. The
        // Codex probe checks the complete one- or two-window reply.
        // Claude must also confirm the plan and matching reset.
        let complete = |usage: &UsageSnapshot| {
            let Some(week) = &usage.weekly else {
                return false;
            };
            let Some(reset) = week.resets_at_secs else {
                return false;
            };
            // For both kinds of Claude subscription the native probe also
            // checks that the same login and plan answered on either side.
            let session = usage.five_hour.is_some();
            included
                && match account.provider {
                    ProviderKind::Codex => true,
                    // Grok confirms one window. Monthly plans and accounts without
                    // an available model cannot supply weekly spare capacity.
                    ProviderKind::Grok => {
                        !session
                            && account.readiness == AccountReadiness::Ready
                            && vapor_providers::grok::binding(account).is_some()
                            && week.window_secs == 7 * 86_400
                    }
                    ProviderKind::Claude if session => {
                        claude == Some(SummaryWindows::SessionAndWeek)
                    }
                    ProviderKind::Claude => claude == Some(SummaryWindows::WeeklyOnly(reset)),
                    // The display falls back to third-party balances if the
                    // native reading has no Gemini group. Those windows
                    // cannot authorize an included Gemini model.
                    ProviderKind::Antigravity => {
                        session
                            && usage.groups.iter().any(|g| {
                                vapor_providers::antigravity::is_gemini_group(g)
                                    && g.weekly == usage.weekly
                                    && g.five_hour == usage.five_hour
                            })
                    }
                }
        };
        if let Some(snapshot) = account.usage.as_ref().filter(|s| complete(s)) {
            known.insert(account.id.clone(), (account.provider, snapshot.clone()));
        } else {
            known.remove(&account.id);
        }
    }

    pub(crate) fn mission_meter(&self, account: &AccountRecord) -> Option<Windows> {
        let known = lock(&self.included);
        let (client, meter) = known.get(&account.id)?;
        if *client != account.provider || account.usage.as_ref() != Some(meter) {
            return None;
        }
        Some(if meter.five_hour.is_some() {
            Windows::SessionAndWeek
        } else {
            Windows::WeeklyOnly
        })
    }

    /// The person took this login out of Vapor. Nobody counts its sessions from here on.
    pub(crate) fn login_left(&self, mut login: AccountRecord) {
        self.note_mission_meter(&login, false, None);
        login.active_sessions = 0;
        lock(&self.left).push(login);
    }

    /// The event log has another change of a login.
    pub(crate) fn read_changes_again(&self) {
        *lock(&self.changed) = None;
    }
}

/// A session is over. The change of a login's files can have waited for its process, which ends
/// after the lease.
pub(crate) fn session_ended(state: &DaemonState) {
    let can_look = tokio::runtime::Handle::try_current().is_ok();
    if can_look && state.usage_notes().waits.swap(false, Ordering::SeqCst) {
        items::refresh(state);
    }
}

/// Earlier versions wrote this when the person supplied no reason.
const DEFAULT_HOLD_REASON: &str = "held by operator";

/// What the person or a session did with each login last.
fn changes(state: &DaemonState) -> BTreeMap<AccountId, Change> {
    const TYPES: [(&str, Changed); 4] = [
        ("harness.added", Changed::Added),
        ("harness.held", Changed::Held),
        ("harness.released", Changed::Resumed),
        ("harness.signed_in", Changed::SignedIn),
    ];
    let mut changed = lock(&state.usage_notes().changed);
    if let Some(known) = &*changed {
        return known.clone();
    }
    let db = state.vapor_store().map_err(|e| e.to_string());
    let newest = db.and_then(|db| db.newest_harness_changes(&TYPES.map(|(name, _)| name)));
    let found = newest.unwrap_or_else(|error| {
        eprintln!("vapord: could not read who changed the logins: {error}");
        BTreeMap::new()
    });
    let found = found.into_iter().filter_map(|(id, change)| {
        let mut types = TYPES.into_iter();
        let (_, what) = types.find(|(name, _)| *name == change.event_type)?;
        let change = Change {
            what,
            by: change.session,
            at: change.at_secs,
        };
        Some((AccountId(id), change))
    });
    changed.insert(found.collect()).clone()
}

/// Adds a meter to the login's history, which the speeds and the forecast come from.
pub(crate) async fn keep_reading(state: &DaemonState, id: &AccountId, usage: &UsageSnapshot) {
    let (writer, id, usage) = (state.clone(), id.clone(), usage.clone());
    let keep = move || {
        let db = writer.vapor_store().map_err(|e| e.to_string())?;
        db.keep_usage_reading(&id, &usage, DaemonState::now_secs())
    };
    if let Ok(Err(error)) = crate::blocking::run(keep).await {
        eprintln!("vapord: could not save a usage reading: {error}");
    }
}

/// A busy ledger leaves both parts of the screen on the last reading. Starts
/// check the ledger again and never use the cached rows.
pub(super) fn screen(
    state: &DaemonState,
    now: Secs,
    logins: Option<Vec<AccountRecord>>,
    sessions: &[Session],
) -> (Usage, Vec<ModelRow>, Choices) {
    let (mut usage, rows) = display(state, now, logins);
    let (models, mut choices) = super::models::board(state, now, &rows);
    if choices.connections_invalid || choices.connection_policy.connections_only {
        choices.instead = None;
        choices.recent.clear();
        let mut hidden = vapor_proto::home::Home::empty().usage;
        hidden.rates = usage.rates;
        return (hidden, Vec::new(), choices);
    }
    agents::show(state, now, sessions, &mut usage.logins);
    (usage, models, choices)
}

/// The screen asks many times a second while sessions work. The history is read again when a
/// login changed, and once a minute for the time that passed.
pub(crate) fn read(state: &DaemonState) -> Usage {
    let now = DaemonState::now_secs();
    display(state, now, state.logins_now(now)).0
}

fn display(
    state: &DaemonState,
    now: Secs,
    logins: Option<Vec<AccountRecord>>,
) -> (Usage, Vec<AccountRecord>) {
    let notes = state.usage_notes();
    let facts = logins.map(|mut rows| {
        let latest = vapor_store::usage_readings::latest_reading_time(now);
        for row in &mut rows {
            if row
                .usage
                .as_ref()
                .is_some_and(|u| u.observed_at_secs > latest)
            {
                row.usage = None;
            }
        }
        let banked = lock(&notes.banked).clone();
        let journal = state.state_path().filter(|_| !banked.is_empty()).map(|_| {
            let path = state.state_dir().join("codex-resets.json");
            let modified = path.metadata().and_then(|m| m.modified()).ok();
            (path, modified)
        });
        let cooldowns = banked
            .keys()
            .map(|id| (id.clone(), state.auto_claim_after(id)))
            .collect();
        let switches = crate::settings::is_on(state, Setting::SwitchLogins);
        Facts {
            plans: notes.plans.snapshot(now),
            agents: lock(&notes.agents).history(now),
            trouble: state.login_trouble(&rows),
            rows,
            cooldowns,
            banked,
            journal,
            changed: changes(state),
            uses: lock(&notes.uses).clone(),
            claims: state.claims_resets(),
            switches,
            crosses: switches && crate::settings::is_on(state, Setting::OtherClients),
            reserve: crate::missions::any_active(state),
        }
    });
    let minute = now / 60;
    let mut shown = lock(&notes.shown);
    let previous = shown.take().filter(|last| last.minute <= minute);
    let last = match (previous, facts) {
        (Some(last), Some(facts)) if last.facts == facts && last.minute == minute => last,
        (last, Some(facts)) => {
            let db = state.vapor_store().map_err(|e| e.to_string());
            let history = db.and_then(|db| db.usage_readings(now.saturating_sub(LOOK), now));
            let mut usage = facts.read(&history.unwrap_or_default(), now);
            // Smooth ordinary polls only. A different set of logins, switching
            // policy, or mission reserve changes the question. [usage.forecast]
            let prior = last.filter(|last| last.facts.without_use() == facts.without_use());
            keep_times(prior.as_ref().map(|last| &last.usage), &mut usage, now);
            // Ten minutes are hardly a pixel of a curve, and a screen draws and sends each new
            // one. So the ones before stay that long while only the readings change.
            let mut drawn = now;
            if let Some(last) = prior.filter(|last| now < last.drawn + 600) {
                drawn = last.drawn;
                keep_curves(last.usage, &mut usage);
            }
            Shown {
                facts,
                minute,
                usage,
                drawn,
            }
        }
        (Some(last), None) => last,
        // Without the logins, the help for a new person would be wrong.
        (None, None) => {
            return (
                Usage {
                    outlook: Outlook::NotRead,
                    logins: Vec::new(),
                    clients: Vec::new(),
                    curve: None,
                    rates: None,
                },
                Vec::new(),
            );
        }
    };
    let last = shown.insert(last);
    let mut usage = last.usage.clone();
    usage.rates = state.used().rates();
    (usage, last.facts.rows.clone())
}

/// Keeps each time that the screen shows, until it has moved by enough. Once every login is
/// empty, those of each client are, so the time of a client never passes that of all.
fn keep_times(last: Option<&Usage>, usage: &mut Usage, now: Secs) {
    // A pause on the other side of a refill belongs to another run of work.
    let previous = last.map(|last| last.outlook).filter(|old| {
        let (Outlook::Depleted { at: before, .. }, Outlook::Depleted { at, .. }) =
            (*old, usage.outlook)
        else {
            return true;
        };
        let between = before.min(at)..=before.max(at);
        before == at
            || !usage
                .curve
                .iter()
                .flat_map(|c| &c.refills)
                .any(|r| between.contains(&r.at))
    });
    usage.outlook = steady(previous, usage.outlook, now);
    for new in &mut usage.clients {
        let mut before = last.into_iter().flat_map(|last| &last.clients);
        let said = before.find(|old| old.client == new.client);
        new.outlook = steady(said.map(|old| old.outlook), new.outlook, now);
        if let (Outlook::Depleted { at, .. }, Outlook::Depleted { at: end, .. }) =
            (&mut new.outlook, usage.outlook)
        {
            *at = (*at).min(end);
        }
    }
}

/// Whether no login has room, so that everything which waits for usage goes on at one reset.
pub(crate) fn all_empty(state: &DaemonState) -> bool {
    matches!(read(state).outlook, Outlook::Empty { .. })
}

/// A later poll of an unchanged balance can move the average a fraction
/// of a point. Allow less than half a displayed point of drift, never a
/// different step to empty or a different reset. [usage.forecast]
fn same_projection(old: &Curve, new: &Curve) -> bool {
    old.ahead.len() == new.ahead.len()
        && old
            .ahead
            .iter()
            .zip(&new.ahead)
            .all(|(&a, &b)| a == b || (a.min(b) > 0 && a.max(b) < 1_000 && a.abs_diff(b) < 5))
}

/// The combined curve must also agree with the dates and refills in its caption.
fn keep_curves(before: Usage, usage: &mut Usage) {
    let keep = |old: Option<Curve>, new: &mut Option<Curve>| {
        if let (Some(old), Some(new)) = (old, new)
            && old.step == new.step
            && old.past.last() == new.past.last()
            && old.refills == new.refills
            && same_projection(&old, new)
        {
            *new = old;
        }
    };
    if before.outlook == usage.outlook
        && let (Some(old), Some(new)) = (&before.curve, &usage.curve)
        && old.ahead == new.ahead
    {
        keep(before.curve, &mut usage.curve);
    }
    for old in before.logins {
        if let Some(login) = usage.logins.iter_mut().find(|login| login.id == old.id) {
            keep(old.week, &mut login.week);
            keep(old.day, &mut login.day);
        }
    }
}

/// Saves whether a session stays with its client at a limit. It also holds for sessions that
/// are open now.
pub(crate) async fn set_same_client(state: &DaemonState, on: bool) -> Reply {
    let before = state.usage_notes().keep_same_client(on);
    if let Err(error) = state.persist().await {
        eprintln!("vapord: could not save which clients a session may use: {error}");
        state.usage_notes().keep_same_client(before);
        let say = "Vapor couldn't save that. Try again.";
        return Err(No::new(Refusal::Failed, say));
    }
    super::touch(state);
    Ok(HomeReply::Done)
}

/// Hold the reserve before a write can make a mission active. A failed write or a repeated
/// request for an archived mission must not leave a reserve behind.
pub(crate) fn change_activity<T>(
    state: &DaemonState,
    db: &VaporStore,
    may_start: bool,
    write: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _guard = lock(&state.usage_notes().mission_changes);
    let before = crate::missions::any_active(state);
    let turns = crate::missions::turns(state);
    if may_start {
        state.mission_memory().note(true, turns);
    }
    let result = write();
    if result.is_err() {
        state.mission_memory().note(before, turns);
    } else {
        // If the read fails, keep protecting the reserve until the next look.
        let _ = read_activity(state, db);
    }
    result
}

fn read_activity(state: &DaemonState, db: &VaporStore) -> Result<Vec<Managed>, String> {
    let all = db.managed_missions()?;
    let disabled_shepherds: std::collections::HashSet<String> =
        if crate::settings::is_disabled_by_env(vapor_proto::settings::Setting::Shepherd) {
            db.shepherd_missions()?.into_iter().map(|m| m.id).collect()
        } else {
            std::collections::HashSet::new()
        };
    let active = all
        .iter()
        .any(|m| m.mission.status == Status::Active && !disabled_shepherds.contains(&m.mission.id));
    state
        .mission_memory()
        .note(active, crate::missions::turns(state));
    Ok(all)
}

/// Refresh the reserve at startup and when the manager reads its missions.
pub(crate) fn managed(state: &DaemonState, db: &VaporStore) -> Result<Vec<Managed>, String> {
    let _guard = lock(&state.usage_notes().mission_changes);
    read_activity(state, db)
}

/// A start or pause can commit while the manager decides which turns to run.
pub(crate) fn note_turns(state: &DaemonState, turns: usize) {
    let _guard = lock(&state.usage_notes().mission_changes);
    state
        .mission_memory()
        .note(crate::missions::any_active(state), turns);
}

/// The logins that hold the managers' reserve on this host, or `None` while no mission is
/// active and nothing is held back.
pub(crate) fn reserve<'a>(
    state: &DaemonState,
    accounts: impl Iterator<Item = &'a AccountRecord>,
    now: u64,
) -> Option<Vec<AccountId>> {
    if !crate::missions::any_active(state) {
        return None;
    }
    let here = accounts.filter(|row| crate::trail::local_enrollment(row, state.host_id()));
    Some(reserve_holders(here, now))
}

/// Where a manager's turn may run now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ManagerRoom {
    /// This login has room above the reserve.
    Free(AccountId),
    /// Only the reserve is left, and this login has it.
    Reserve(AccountId),
    /// Every login is empty until this time.
    Empty { until: Option<u64> },
}

/// Finds a login for a manager's turn from what the daemon knows, without asking a provider.
/// A login in `avoid`, whose last turn failed, comes after every other one, and the one that
/// failed last comes last.
pub(crate) async fn manager_room(
    state: &DaemonState,
    clients: &[ProviderKind],
    avoid: &[AccountId],
    may_use_reserve: bool,
    repairs: u32,
    manager: Option<&vapor_core::missions::Manager>,
) -> ManagerRoom {
    let now = DaemonState::now_secs();
    let mut rows = state.accounts().await;
    rows.retain(|row| {
        clients.contains(&row.provider) && crate::trail::local_enrollment(row, state.host_id())
    });
    room_for_manager(
        &rows,
        state.host_id(),
        avoid,
        may_use_reserve,
        repairs,
        now,
        manager,
    )
}

fn room_for_manager(
    rows: &[AccountRecord],
    host: &HostId,
    avoid: &[AccountId],
    may_use_reserve: bool,
    repairs: u32,
    now: u64,
    manager: Option<&vapor_core::missions::Manager>,
) -> ManagerRoom {
    let model_for = |client| {
        manager.map_or_else(
            || manager_model(client, repairs),
            |m| m.turn_model(client, repairs),
        )
    };
    // A mission reads what its sessions did, and none of them runs on a separate login.
    let rows = for_new_work(rows);
    let runs = |row: &&AccountRecord| {
        let client = model_cache::client(row.provider);
        crate::trail::local_enrollment(row, host) && manager_model(client, repairs).is_some()
    };
    // Nobody presses Enter for a manager's turn. So it costs money only where the person has
    // no other login for it, not even one that is signed out.
    let only = rows.iter().copied().filter(runs).all(per_token);
    let rows = || rows.iter().copied().filter(|row| only || !per_token(row));
    let room = |row: &AccountRecord| {
        let client = model_cache::client(row.provider);
        model_for(client).map_or(Room::NoLogin, |model| model_cache::room(row, model, now))
    };
    let spare = |row: &AccountRecord| leaves_reserve(row, &[], now);
    let first = rows()
        .filter(|row| crate::trail::local_ready(row, host, now) && room(row) == Room::Ready)
        .min_by_key(|row| {
            let failed = avoid.iter().position(|id| *id == row.id);
            let last = !spare(row);
            let closed = last && !may_use_reserve;
            (
                closed,
                failed.map_or(0, |at| at + 1),
                last,
                rank_key(row, now),
            )
        });
    match first {
        Some(row) if spare(row) => ManagerRoom::Free(row.id.clone()),
        Some(row) => ManagerRoom::Reserve(row.id.clone()),
        None => {
            let first = rows()
                .filter_map(|row| room_again(row, room(row), now))
                .min();
            let known = first.filter(|(_, is_a_guess)| !is_a_guess);
            let until = known.map(|(at, _)| at);
            ManagerRoom::Empty { until }
        }
    }
}

/// When a login has room again by itself, and whether that is a guess. `None` when that needs
/// a person.
fn room_again(row: &AccountRecord, room: Room, now: u64) -> Option<(u64, bool)> {
    if ExclusiveSlotMeta::from_record(row)
        .is_some_and(|slot| slot.state != ExclusiveSlotState::Active)
    {
        return None;
    }
    match room {
        Room::UsedUp { until: Some(at) } => return Some((at, false)),
        Room::UsedUp { until: None } if row.readiness == AccountReadiness::Ready => {
            // A model refusal without a reset time can clear on the next reading.
            return Some((now, true));
        }
        _ => {}
    }
    let limit = account_limit_until(row, now);
    let at = match &row.readiness {
        AccountReadiness::Ready => limit,
        readiness => lifts_at(readiness).map(|at| limit.map_or(at, |until| until.max(at))),
    };
    Some((at?, limit_is_a_guess(row, now)))
}

/// Keep the refused model out of the next turn while other models can still run.
pub(crate) async fn manager_limit(state: &DaemonState, login: &AccountId, model: Family) {
    state.note_manager_limit(login, model).await;
    if let Err(error) = state.persist_reported_limits().await {
        eprintln!("vapord: could not save that a login reached its limit: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_core::ranking::hold_readiness;
    use vapor_proto::home::{Client, ClientUse};
    use vapor_proto::{
        AcquireLeaseRequest, BasisPoints, ModelTier, QuotaWindow, SessionId, UsageSnapshot,
    };

    const NOW: u64 = 1_000_000;

    pub(super) fn login(id: &str, left: u16, resets_in: u64) -> AccountRecord {
        AccountRecord {
            facets: Default::default(),
            id: AccountId(id.into()),
            label: id.into(),
            provider: ProviderKind::Codex,
            host_id: None,
            pinned_host: None,
            config_dir: None,
            readiness: AccountReadiness::Ready,
            usage: Some(UsageSnapshot {
                observed_at_secs: NOW,
                weekly: Some(QuotaWindow {
                    used: BasisPoints(10_000 - left),
                    resets_at_secs: Some(NOW + resets_in),
                    window_secs: 604_800,
                }),
                ..UsageSnapshot::default()
            }),
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        }
    }

    fn room(rows: &[AccountRecord], avoid: &[&str]) -> ManagerRoom {
        let avoid: Vec<_> = avoid.iter().map(|id| AccountId((*id).into())).collect();
        room_for_manager(rows, &HostId("here".into()), &avoid, true, 0, NOW, None)
    }

    // [usage.line]
    #[test]
    fn the_time_that_a_client_keeps_never_passes_that_of_all_logins() {
        let usage = |all, codex| {
            let depleted = |quarters: u64| Outlook::Depleted {
                at: NOW + quarters * 900,
                resets: None,
                to_claim: 0,
            };
            Usage {
                outlook: depleted(all),
                rates: None,
                logins: Vec::new(),
                clients: vec![ClientUse {
                    client: Client::Codex,
                    outlook: depleted(codex),
                    left: Some(50),
                    next: None,
                }],
                curve: None,
            }
        };
        let shown = usage(80, 64);
        let next = |mut new| {
            keep_times(Some(&shown), &mut new, NOW);
            new
        };
        assert_eq!(next(usage(76, 60)), shown, "both moved by little");
        // By itself, the client would keep its 64.
        assert_eq!(next(usage(60, 58)), usage(60, 60));
    }

    // Finding 2. [usage.forecast]
    #[tokio::test]
    async fn an_attempt_delays_the_forecast_before_the_journal_is_written() {
        use vapor_providers::codex_rpc::AUTO_CLAIM_COOLDOWN_SECS;

        let dir = crate::TempDir::new("vapord-claim-cooldown");
        let state = start(&dir);
        let mut row = only(0, 0);
        row.usage.as_mut().unwrap().earned_reset_available = true;
        let id = row.id.clone();
        state.upsert_account(row).await.unwrap();
        state.usage_notes().bank(
            &id,
            Banked {
                ends: vec![None],
                by_vapor: true,
            },
        );
        assert!(read(&state).logins[0].claims_itself);
        let revision = state.ledger().read().await.account_revision(&id).unwrap();
        let now = DaemonState::now_secs();
        let until = now + AUTO_CLAIM_COOLDOWN_SECS;
        assert!(state.begin_auto_claim(&id, revision, now).await);
        let shown = read(&state);
        assert!(!shown.logins[0].claims_itself);
        assert_eq!(
            shown.outlook,
            Outlook::Empty {
                resets: Some(until),
                to_claim: 0,
            }
        );
        assert!(!state.begin_auto_claim(&id, revision, until - 1).await);
        assert!(state.begin_auto_claim(&id, revision, until).await);
    }

    // Finding 2. [usage.forecast]
    #[tokio::test]
    async fn the_forecast_cannot_spend_a_second_reset_on_the_restored_week() {
        let dir = crate::TempDir::new("vapord-usage-reset");
        let state = start(&dir);
        let noon = DaemonState::now_secs();
        let tomorrow = noon + 86_400;
        let mut row = login("codex:a", 0, 0);
        let usage = row.usage.as_mut().unwrap();
        usage.earned_reset_available = true;
        usage.observed_at_secs = noon - 3 * 3_600;
        let week = usage.weekly.as_mut().unwrap();
        week.resets_at_secs = Some(tomorrow);
        week.used = BasisPoints::from_percent(97);
        keep_reading(&state, &row.id, usage).await;
        usage.observed_at_secs = noon;
        usage.weekly.as_mut().unwrap().used = BasisPoints::FULL;
        state.usage_notes().bank(
            &row.id,
            Banked {
                ends: vec![Some(tomorrow + 86_400)],
                by_vapor: true,
            },
        );
        let claim = noon - 7 * 3_600;
        let journal = serde_json::json!({"entries": [{
            "account_id": row.id.0, "credit_id": "first", "idempotency_key": "test",
            "status": "restored", "outcome": "reset", "created_at_secs": claim,
            "updated_at_secs": claim, "restored_until_secs": tomorrow
        }]});
        let path = dir.join("codex-resets.json");
        std::fs::write(&path, journal.to_string()).unwrap();
        let blocked =
            |at| vapor_providers::codex_rpc::automatic_claim_blocked(&path, "codex:a", at);
        assert!(blocked(tomorrow - 1));
        assert!(!blocked(tomorrow));
        state.upsert_account(row).await.unwrap();
        let usage = read(&state);
        assert_eq!(usage.logins[0].to_claim, 1);
        assert!(!usage.logins[0].claims_itself);
        assert!(matches!(usage.outlook, Outlook::Empty { resets: Some(at), .. } if at == tomorrow));
        assert_eq!(usage.curve.unwrap().ahead[0], 0);
    }

    // [missions.reserve] [usage.forecast] Run the same history through
    // the stored readings, the screen's forecast and worker admission.
    #[test]
    fn a_busier_day_can_close_extra_slots_before_the_balance_changes() {
        use vapor_core::missions::scaling::capacity;

        let pace = |left, spent| {
            let state = DaemonState::new(Default::default(), None, None);
            state.mission_memory().note(true, 0);
            let row = login("a", left, 24 * 3_600);
            let mut earlier = login("a", left + spent, 24 * 3_600).usage.unwrap();
            earlier.observed_at_secs -= 3 * 3_600;
            state
                .vapor_store()
                .unwrap()
                .keep_usage_reading(&row.id, &earlier, NOW)
                .unwrap();
            let usage = display(&state, NOW, Some(vec![row.clone()])).0;
            assert_eq!(usage.clients[0].left, Some((left / 100) as u8));
            assert_eq!(usage.logins[0].speed, Some(u32::from(spent) / 30));
            state.usage_notes().note_mission_meter(&row, true, None);
            let windows = state.usage_notes().mission_meter(&row).unwrap();
            assert_eq!(windows, Windows::WeeklyOnly);
            capacity(&usage, &row, Family::Sol, windows, NOW).map(|c| (c.simultaneous, c.spacing))
        };
        // The week has 80 points left. One point an hour for a day
        // plus the ten-point reserve leaves 46 points for 23 starts.
        let fast = Some((23, 157));
        // Identical current balance and reset. Only recent demand changes.
        for (spent, expected) in [
            (300, fast),
            (600, Some((11, 328))),
            (810, Some((1, 3600))),
            (1_200, None),
        ] {
            assert_eq!(pace(8_000, spent), expected, "spent {spent}");
        }
        // Identical usage rate. Only the remaining weekly allowance changes.
        for (left, expected) in [
            (8_000, fast),
            (4_500, Some((5, 720))),
            (4_000, Some((3, 1200))),
            (3_600, None),
        ] {
            assert_eq!(pace(left, 300), expected, "left {left}");
        }
    }

    // [usage.forecast] [missions.reserve]
    #[test]
    fn a_change_to_the_reserve_updates_the_pause_in_the_same_minute() {
        let state = DaemonState::new(Default::default(), None, None);
        let row = login("a", 7_000, 90_000);
        let mut earlier = login("a", 9_000, 90_000).usage.unwrap();
        earlier.observed_at_secs -= 3 * 3_600;
        state
            .vapor_store()
            .unwrap()
            .keep_usage_reading(&row.id, &earlier, NOW)
            .unwrap();
        let pause = |reserve| {
            state.mission_memory().note(reserve, 0);
            let usage = display(&state, NOW, Some(vec![row.clone()])).0;
            assert_eq!(usage.clients[0].outlook, usage.outlook);
            let Outlook::Depleted { at, .. } = usage.outlook else {
                panic!("{:?}", usage.outlook);
            };
            at
        };
        let all = pause(false);
        let held = pause(true);
        assert_eq!(all - held, 90 * 60, "the last tenth lasts 90 minutes");
        assert_eq!(pause(false), all);
    }

    // [usage.forecast] A corrected reset can move the jump while the balance stays put.
    #[test]
    fn a_new_return_keeps_its_own_curve() {
        let forecast = |back, ahead| {
            let mut usage = vapor_proto::home::Home::empty().usage;
            usage.outlook = Outlook::Depleted {
                at: NOW + 3_600,
                resets: Some(back),
                to_claim: 0,
            };
            usage.curve = Some(Curve {
                refills: Vec::new(),
                read: NOW,
                step: 3_600,
                past: vec![100],
                ahead,
            });
            usage
        };
        let old = forecast(NOW + 7_200, vec![0, 1_000, 900]);
        let mut fresh = forecast(NOW + 10_800, vec![0, 0, 1_000]);
        let expected = fresh.clone();
        keep_curves(old, &mut fresh);
        assert_eq!(fresh, expected);

        // The same amount can arrive and be spent between two readings.
        let with_refill = |minute: u64| {
            let mut usage = forecast(NOW + 7_200, vec![0, 0, 0]);
            usage
                .curve
                .as_mut()
                .unwrap()
                .refills
                .push(vapor_proto::home::Refill {
                    at: NOW + minute * 60,
                    before: 0,
                    after: 100,
                });
            usage
        };
        let mut new = with_refill(85);
        keep_curves(with_refill(75), &mut new);
        assert_eq!(new, with_refill(85));

        // A login can reach a corrected reset before it runs out at the same rate.
        let mut login = Facts {
            rows: vec![login("a", 1_000, 3_600)],
            ..Facts::default()
        }
        .read(&BTreeMap::new(), NOW);
        login.logins[0].week = forecast(NOW + 7_200, vec![0, 1_000]).curve;
        login.logins[0].day = forecast(NOW + 7_200, vec![0, 0, 1_000]).curve;
        let mut fresh = login.clone();
        fresh.logins[0].week = forecast(NOW + 3_600, vec![1_000]).curve;
        fresh.logins[0].day = forecast(NOW + 3_600, vec![0, 1_000]).curve;
        let expected = fresh.clone();
        keep_curves(login, &mut fresh);
        assert_eq!(fresh, expected);

        // Even a tenth of a point can move the time to empty or to full.
        let curve = |ahead| forecast(NOW + 3_600, ahead).curve.unwrap();
        let old = curve(vec![80, 0, 1_000]);
        assert!(!same_projection(&old, &curve(vec![80, 1, 1_000])));
        assert!(!same_projection(&old, &curve(vec![80, 0, 999])));
        assert!(!same_projection(&old, &curve(vec![40, 0, 1_000])));
        assert!(same_projection(&old, &curve(vec![78, 0, 1_000])));
    }

    // [usage.line] An estimate before a refill describes a different pause.
    #[test]
    fn a_pause_cannot_stay_on_the_other_side_of_a_refill() {
        const HOUR: u64 = 3_600;
        let at = |h: u64| NOW + h * HOUR;
        let outlook = |h| Outlook::Depleted {
            at: at(h),
            resets: Some(at(30)),
            to_claim: 0,
        };
        let mut old = vapor_proto::home::Home::empty().usage;
        old.outlook = outlook(22);
        let mut new = old.clone();
        new.outlook = outlook(25);
        new.curve = Some(Curve {
            read: NOW,
            step: HOUR,
            past: vec![100],
            ahead: vec![0; 30],
            refills: vec![vapor_proto::home::Refill {
                at: at(23),
                before: 0,
                after: 100,
            }],
        });
        keep_times(Some(&old), &mut new, NOW);
        assert_eq!(new.outlook, outlook(25));
    }

    #[tokio::test]
    async fn a_curve_stays_for_ten_minutes_while_only_the_readings_change() {
        let dir = crate::TempDir::new("vapord-curves");
        let state = start(&dir);
        let before = only(5_000, 14_400);
        keep_reading(&state, &before.id, before.usage.as_ref().unwrap()).await;
        let curve = || read(&state).logins.remove(0).week.unwrap();
        // When a new reading was made, and the one that the curve ends with.
        let times = async |left, ago| {
            let row = only(left, ago);
            let at = row.usage.as_ref().unwrap().observed_at_secs;
            state.upsert_account(row).await.unwrap();
            (at, curve().read)
        };
        let (first, shown) = times(4_000, 200).await;
        assert_eq!(shown, first);
        assert_eq!(times(4_000, 150).await.1, first, "the same is left");
        let (second, shown) = times(3_900, 100).await;
        assert_eq!(shown, second, "something was used");
        let ten_minutes_ago = || lock(&state.usage_notes().shown).as_mut().unwrap().drawn -= 600;
        ten_minutes_ago();
        let (third, shown) = times(3_900, 50).await;
        assert_eq!(shown, third);

        // Nothing runs on a login on hold, whatever the last curve said.
        assert!(!curve().ahead.is_empty());
        let id = &before.id;
        state.hold_account(id, "travel".into()).await.unwrap();
        assert!(curve().ahead.is_empty());
        state.unhold_account(id).await.unwrap();
        assert!(!curve().ahead.is_empty());
    }

    #[test]
    fn a_manager_uses_the_reserve_only_when_no_login_has_more() {
        let free = |id: &str| ManagerRoom::Free(AccountId(id.into()));
        let reserve = |id: &str| ManagerRoom::Reserve(AccountId(id.into()));
        let all = [
            login("tenth", 1_000, 90_000),
            login("later", 5_000, 300_000),
            login("sooner", 1_001, 200_000),
        ];
        assert_eq!(room(&all, &[]), free("sooner"));
        assert_eq!(room(&all, &["sooner"]), free("later"));
        // A login whose last turn failed waits until even the reserve is gone.
        assert_eq!(room(&all, &["sooner", "later"]), reserve("tenth"));
        assert_eq!(room(&all, &["sooner", "later", "tenth"]), free("sooner"));
        // Each has failed. The one that failed last may still be broken, so it comes last.
        assert_eq!(room(&all, &["later", "tenth", "sooner"]), free("later"));
        assert_eq!(room(&all, &["tenth", "later", "sooner"]), reserve("tenth"));
        // Without the reserve, the same order holds among the others.
        let host = HostId("here".into());
        let failed = ["tenth", "later", "sooner"].map(|id| AccountId(id.into()));
        let next = |failed: &[_]| room_for_manager(&all, &host, failed, false, 0, NOW, None);
        assert_eq!(next(&failed), free("later"));
        assert_eq!(next(&[]), free("sooner"));
        assert_eq!(room(&all[..1], &[]), reserve("tenth"));
        // What is left in the last hour before a reset would expire.
        assert_eq!(room(&[login("soon", 200, 3_600)], &[]), free("soon"));
    }

    #[test]
    fn a_mission_runs_on_a_separate_login_only_where_its_client_has_no_other() {
        let mut work = login("work", 9_000, 90_000);
        work.set_sharing(vapor_proto::Sharing::Separate);
        let free = |id: &str| ManagerRoom::Free(AccountId(id.into()));
        let home = login("home", 5_000, 300_000);
        assert_eq!(room(&[work.clone(), home], &[]), free("home"));
        assert_eq!(room(&[work], &[]), free("work"));
    }

    // [missions.wait] The client has just refused a turn on this login, whatever its last
    // reading says. The next turn goes to another one.
    #[tokio::test]
    async fn a_manager_leaves_the_login_that_refused_its_turn() {
        let dir = crate::TempDir::new("vapord-manager-refused");
        let state = start(&dir);
        let now = DaemonState::now_secs();
        for (id, resets_in) in [("claude:a", 90_000), ("claude:b", 400_000)] {
            let mut row = login(id, 5_000, 0);
            row.provider = ProviderKind::Claude;
            let usage = row.usage.as_mut().unwrap();
            usage.observed_at_secs = now - 60;
            let week = usage.weekly.as_mut().unwrap();
            week.resets_at_secs = Some(now + resets_in);
            // Fable's own week has been full since yesterday, on both.
            let full = QuotaWindow {
                used: BasisPoints::FULL,
                ..week.clone()
            };
            usage.groups.push(vapor_proto::QuotaGroup {
                name: "fable".into(),
                models: vec!["fable".into()],
                five_hour: None,
                weekly: Some(full),
            });
            state.upsert_account(row).await.unwrap();
        }
        let room = async |repairs| {
            manager_room(&state, &[ProviderKind::Claude], &[], true, repairs, None).await
        };
        // Fable's limit doesn't affect either kind of turn on Opus.
        assert_eq!(room(2).await, room(0).await);
        let ManagerRoom::Free(refused) = room(0).await else {
            panic!("both logins have room")
        };
        manager_limit(&state, &refused, Family::Opus).await;
        let row = state.account(&refused).await.unwrap();
        assert_eq!(row.readiness, AccountReadiness::Ready);
        assert_eq!(
            model_cache::room(&row, Family::Opus, DaemonState::now_secs()),
            Room::UsedUp { until: None }
        );
        assert_eq!(
            model_cache::room(&row, Family::Sonnet, DaemonState::now_secs()),
            Room::Ready
        );
        assert_eq!(room(2).await, room(0).await);
        let ManagerRoom::Free(next) = room(0).await else {
            panic!("the other login has room")
        };
        assert_ne!(
            next, refused,
            "the client refused a turn there a moment ago"
        );
    }

    // [missions.wait] Repairs and ordinary turns share a model limit.
    #[tokio::test]
    async fn a_refused_repair_stops_an_ordinary_turn_on_the_same_login() {
        let dir = crate::TempDir::new("vapord-manager-repair");
        let state = start(&dir);
        for (provider, model) in [
            (ProviderKind::Claude, Family::Opus),
            (ProviderKind::Codex, Family::Astra),
        ] {
            let mut row = only(5_000, 60);
            row.provider = provider;
            row.id = AccountId(format!("{}:a", provider.as_str()));
            let id = row.id.clone();
            state.upsert_account(row).await.unwrap();
            manager_limit(&state, &id, model).await;
            assert_eq!(
                manager_room(&state, &[provider], &[], true, 2, None).await,
                ManagerRoom::Empty { until: None }
            );
            assert_eq!(
                manager_room(&state, &[provider], &[], true, 0, None).await,
                ManagerRoom::Empty { until: None }
            );
        }
    }

    #[test]
    fn a_manager_waits_for_the_first_reset_that_needs_no_person() {
        let empty = |until: Option<u64>| ManagerRoom::Empty { until };
        assert_eq!(room(&[], &[]), empty(None));
        let first = login("first", 0, 500);
        let second = login("second", 0, 900);
        let rows = [second.clone(), first.clone()];
        assert_eq!(room(&rows, &[]), empty(Some(NOW + 500)));

        let mut signed_out = first.clone();
        signed_out.readiness = AccountReadiness::SignedOut;
        let rows = [second.clone(), signed_out];
        assert_eq!(room(&rows, &[]), empty(Some(NOW + 900)));

        let mut parked = first.clone();
        parked.facets.insert(
            vapor_proto::EXCLUSIVE_SLOT_FACET.into(),
            serde_json::json!({ "state": "parked" }),
        );
        let rows = [second.clone(), parked];
        assert_eq!(room(&rows, &[]), empty(Some(NOW + 900)));

        // A hold that ends before the reset doesn't bring the allowance back.
        let mut held = first;
        held.readiness = hold_readiness("travel".into(), Some(NOW + 100));
        assert_eq!(room(&[held], &[]), empty(Some(NOW + 500)));

        // Nobody knows when a login returns that reached a limit its meters don't show. That
        // matters when Vapor tries it again before the first known reset.
        let mut paused = login("paused", 4_000, 90_000);
        paused.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(NOW + 700),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        assert_eq!(room(&[second.clone(), paused.clone()], &[]), empty(None));
        paused.readiness = AccountReadiness::Limited {
            resets_at_secs: Some(NOW + 1_000),
            reason: vapor_core::ranking::LIMIT_SEEN.into(),
        };
        assert_eq!(room(&[second, paused], &[]), empty(Some(NOW + 900)));
    }

    // [missions.wait] A login with room can have used up the week of the manager's own model.
    #[test]
    fn a_manager_leaves_out_a_login_whose_week_of_its_model_is_full() {
        let mut full = login("claude:full", 6_000, 90_000);
        full.provider = ProviderKind::Claude;
        let opus = vapor_proto::QuotaGroup {
            name: "opus".into(),
            models: vec!["opus".into()],
            five_hour: None,
            weekly: Some(QuotaWindow {
                used: BasisPoints::FULL,
                resets_at_secs: Some(NOW + 200_000),
                window_secs: 604_800,
            }),
        };
        full.usage.as_mut().unwrap().groups.push(opus);
        let later = login("codex:later", 5_000, 300_000);
        let free = ManagerRoom::Free(later.id.clone());
        assert_eq!(room(&[full.clone(), later], &[]), free);
        // On the other client, too, the last tenth is for managers.
        let last = login("codex:last", 900, 300_000);
        let reserve = ManagerRoom::Reserve(last.id.clone());
        assert_eq!(room(&[full.clone(), last], &[]), reserve);
        let until = Some(NOW + 200_000);
        assert_eq!(room(&[full], &[]), ManagerRoom::Empty { until });
    }

    // [missions.wait] A login that has never shown a limit is billed for each token.
    #[test]
    fn a_manager_leaves_a_login_without_a_limit_to_the_person() {
        // Claude Code says that such a login has no limits. Codex answers without any.
        let mut silent = login("silent", 0, 0);
        silent.usage = None;
        let mut bare = login("bare", 0, 0);
        bare.usage.as_mut().unwrap().weekly = None;
        let paid = [silent, bare];
        let with = |other| [&paid[..], &[other]].concat();

        let mut subscription = login("subscription", 5_000, 90_000);
        subscription.provider = ProviderKind::Claude;
        let mut manager = vapor_core::missions::Manager::default();
        manager.plan.judge = true;
        manager.plan.judge_model = Some(Family::Sol);
        manager.wake.judging = true;
        assert!(matches!(
            room_for_manager(
                &with(subscription),
                &HostId("here".into()),
                &[],
                true,
                0,
                NOW,
                Some(&manager)
            ),
            ManagerRoom::Empty { .. }
        ));
        let full = login("full", 0, 500);
        let until = Some(NOW + 500);
        assert_eq!(room(&with(full), &[]), ManagerRoom::Empty { until });
        let last = login("last", 900, 90_000);
        let reserve = ManagerRoom::Reserve(last.id.clone());
        assert_eq!(room(&with(last), &[]), reserve);
        let mut out = login("out", 0, 0);
        (out.usage, out.readiness) = (None, AccountReadiness::SignedOut);
        assert_eq!(room(&with(out), &[]), ManagerRoom::Empty { until: None });
        // Without another login that could, the mission runs on what the person has.
        let mut other = login("other", 900, 90_000);
        other.provider = ProviderKind::Antigravity;
        let mut away = login("away", 900, 90_000);
        away.host_id = Some(HostId("another Mac".into()));
        for only in paid {
            let free = ManagerRoom::Free(only.id.clone());
            assert_eq!(room(&[only, other.clone(), away.clone()], &[]), free);
        }
    }

    /// A session of Claude Code that may move to another client asks for a login.
    pub(super) fn request(state: &DaemonState) -> AcquireLeaseRequest {
        AcquireLeaseRequest {
            session_id: SessionId("one".into()),
            host_id: state.host_id().clone(),
            provider: ProviderKind::Claude,
            tier: ModelTier::Standard,
            exclude_accounts: Vec::new(),
            allow_model_fallback: true,
            allow_cross_provider: true,
            has_queued_images: false,
            ttl_secs: 60,
        }
    }

    async fn gets_a_login(state: &DaemonState) -> bool {
        let lease = state.acquire_lease(request(state)).await.unwrap();
        if let Some(lease) = &lease {
            state.release_lease(lease.token).await.unwrap();
        }
        lease.is_some()
    }

    /// A daemon that finds in `dir` what the one before it saved there.
    fn start(dir: &crate::TempDir) -> DaemonState {
        let path = Some(dir.join("pool.json"));
        DaemonState::load_or_new(Default::default(), path, None).unwrap()
    }

    /// The only login, which had this much left when it was read `ago` seconds ago.
    fn only(left: u16, ago: u64) -> AccountRecord {
        let now = DaemonState::now_secs();
        let mut row = login("only", left, 0);
        let usage = row.usage.as_mut().unwrap();
        usage.observed_at_secs = now - ago;
        usage.weekly.as_mut().unwrap().resets_at_secs = Some(now + 90_000);
        row
    }

    // [missions.reserve]
    #[test]
    fn a_failed_activation_restores_the_reserve_and_preserves_running_turns() {
        let state = DaemonState::new(Default::default(), None, None);
        let db = state.vapor_store().unwrap();
        note_turns(&state, 2);
        let result: Result<(), String> = change_activity(&state, &db, true, || {
            assert!(crate::missions::any_active(&state));
            assert_eq!(crate::missions::turns(&state), 2);
            Err("write failed".into())
        });
        assert!(result.is_err());
        assert!(!crate::missions::any_active(&state));
        assert_eq!(crate::missions::turns(&state), 2);
    }

    // [missions.reserve]
    #[tokio::test]
    async fn the_reserve_starts_before_the_first_chat_and_ends_with_the_last_mission() {
        use crate::home::{missions, models};
        use vapor_proto::home::{Family, MissionAct};

        let dir = crate::TempDir::new("vapord-reserve");
        let state = start(&dir).with_home_dir(dir.to_path_buf());
        let mut login = only(1_000, 0);
        login.provider = ProviderKind::Claude;
        state.upsert_account(login).await.unwrap();
        let folder = dir.to_string_lossy().into_owned();
        let create = async |key: &str, brief: &str| {
            missions::start(&state, key.into(), brief.into(), Some(folder.clone())).await
        };
        assert!(create("bad", "").await.is_err());
        assert!(gets_a_login(&state).await);
        assert!(models::launch(&state, Family::Opus, None).is_ok());

        // No supervisor runs here. The chat itself must see the reserve.
        let HomeReply::Started { id: first } = create("a", "First").await.unwrap() else {
            panic!("expected a mission")
        };
        let db = state.vapor_store().unwrap();
        let log = db.mission_log(&first, 2).unwrap();
        let No(Refusal::UsedUp, why) = models::launch(&state, Family::Opus, None).unwrap_err()
        else {
            panic!("expected the last tenth to be reserved")
        };
        assert!(log.iter().any(|line| line.text.contains(&why)), "{log:?}");
        note_turns(&state, 1);
        assert!(!gets_a_login(&state).await);
        let HomeReply::Started { id: second } = create("b", "Second").await.unwrap() else {
            panic!("expected a second mission")
        };
        let set = async |id: &str, act| missions::act(&state, id.into(), act).await.unwrap();
        set(&first, MissionAct::Pause).await;
        assert!(!gets_a_login(&state).await);
        set(&second, MissionAct::Archive).await;
        assert_eq!(crate::missions::turns(&state), 1);
        note_turns(&state, 0);
        assert!(gets_a_login(&state).await);
        set(&first, MissionAct::Resume).await;
        assert!(!gets_a_login(&state).await);
        set(&first, MissionAct::Pause).await;
        assert!(gets_a_login(&state).await);
        set(&second, MissionAct::Reopen).await;
        assert!(!gets_a_login(&state).await);
        let restarted = start(&dir).with_home_dir(dir.to_path_buf());
        assert!(!gets_a_login(&restarted).await);
        missions::act(&restarted, second, MissionAct::Archive)
            .await
            .unwrap();
        assert!(gets_a_login(&restarted).await);
    }

    // [prompt.choice] [usage.login]
    #[tokio::test]
    async fn usage_and_the_prompt_share_one_read_even_when_a_refresh_is_interrupted() {
        let dir = crate::TempDir::new("vapord-prompt-logins");
        let state = start(&dir).with_home_dir(dir.to_path_buf());
        let now = DaemonState::now_secs();
        let mut row = login("codex:a", 5_000, 3_600);
        state.upsert_account(row.clone()).await.unwrap();
        // A busy first read has no previous rows to show, even with a saved login.
        let (unread, ..) = screen(&state, now, None, &[]);
        assert_eq!(unread.outlook, Outlook::NotRead);
        assert!(unread.logins.is_empty());

        let ready = state.logins_now(now);
        // A sign-out arrives between reading the logins and drawing the screen.
        row.readiness = AccountReadiness::SignedOut;
        state.upsert_account(row).await.unwrap();
        let first = screen(&state, now, ready, &[]);
        assert_eq!(first.1[0].models[0].room, Room::Ready);
        // A busy store has no new reading. A start must use fresh data anyway.
        assert_eq!(screen(&state, now, None, &[]), first);
        assert!(crate::home::models::launch(&state, Family::Astra, None).is_err());
        let next = screen(&state, now, state.logins_now(now), &[]);
        assert_eq!(
            next.0.logins[0].state,
            vapor_proto::home::LoginState::SignedOut
        );
        assert_eq!(next.1[0].models[0].room, Room::NoLogin);
        let empty = screen(&state, now, Some(Vec::new()), &[]);
        assert!(empty.0.logins.is_empty() && empty.1.is_empty());
    }

    #[tokio::test]
    async fn a_row_has_the_speed_of_the_kept_readings_and_the_newest_trouble() {
        let dir = crate::TempDir::new("vapord-readings");
        let state = start(&dir);
        assert_eq!(read(&state).outlook, Outlook::NotSetUp);
        let before = only(5_000, 10_800);
        keep_reading(&state, &before.id, before.usage.as_ref().unwrap()).await;
        state.upsert_account(only(4_000, 0)).await.unwrap();
        drop(state);
        let state = start(&dir);
        let row = || read(&state).logins.remove(0);
        // Ten points in three hours.
        assert_eq!((row().speed, row().trouble), (Some(33), None));
        let why = "Codex took too long to answer".to_owned();
        let found = BTreeMap::from([(before.id, why.clone())]);
        state.usage_trouble().note(found, None);
        assert_eq!(row().trouble, Some(why));
    }

    #[tokio::test]
    async fn a_session_stays_with_its_client_when_the_person_says_so() {
        let dir = crate::TempDir::new("vapord-same-client");
        let path = dir.join("pool.json");
        let start = || start(&dir);
        // No Claude login has room, and one of Codex has.
        let moves = gets_a_login;
        let state = start();
        let mut codex = login("codex", 5_000, 90_000);
        codex.usage = None;
        state.upsert_account(codex).await.unwrap();
        assert!(moves(&state).await, "off by default");
        set_same_client(&state, true).await.unwrap();
        assert!(!moves(&state).await);
        let state = start();
        assert!(!moves(&state).await, "it outlives the daemon");
        set_same_client(&state, false).await.unwrap();
        assert!(moves(&start()).await);

        // The same file holds the logins, so a policy that can't be read must not lose them.
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file["policy"] = "?".into();
        std::fs::write(&path, file.to_string()).unwrap();
        assert!(moves(&start()).await);
    }
}
