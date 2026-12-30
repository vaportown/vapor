// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The board's rows, the defaults, and the choices made before.
//!
//! The rows come from each login's saved list of models and from its meters. So reading them
//! starts nothing and waits for nobody. [`keep_fresh`] asks the logins in the background.

use super::{No, Reply, usage};
use crate::state::{DaemonState, local_hostname};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use vapor_core::choice::{self, FOLDERS};
use vapor_core::order::{self, Offered, Step};
use vapor_core::ranking::{
    RESERVE, RESERVE_ENDS_SECS, for_new_work, kept_apart, leaves_reserve, lifts_at,
    limit_is_a_guess, only_by_name, per_token, rank_key,
};
use vapor_core::strength::{self, Fit};
use vapor_core::usage_outlook::clock;
use vapor_proto::dispatch::Started;
use vapor_proto::home::{
    Choice, Choices, Client, Cost, Effort, Family, Home, HomeReply, Instead, Model, ModelRow,
    Refusal, Role, Room, Secs, Target, TypedIn,
};
use vapor_proto::missions::mission_of;
use vapor_proto::settings::{Quality, Setting};
use vapor_proto::{AccountId, AccountRecord};
use vapor_providers::at_limit::describe;
use vapor_providers::mission_routing::local_catalogs;
use vapor_providers::model_cache::{self, Lists, Offer};
use vapor_providers::opencode::routing::reviewed_by_id;
use vapor_store::locks::{Mutex, MutexGuard};
use vapor_telemetry::fsutil::write_private_atomic;

/// OpenCode has no login record. Its wrapper uses this name too.
pub(super) const OPENCODE: &str = "opencode";

/// How often to look for a login whose list is old, or that is new.
const LOOK: Duration = Duration::from_secs(60);

// ---- The rows ----

pub(crate) fn read(state: &DaemonState) -> Vec<ModelRow> {
    Shelf::read(state).rows()
}

/// The rows, and the choices with what stands in for the default while that has no room.
pub(super) fn board(
    state: &DaemonState,
    now: Secs,
    accounts: &[AccountRecord],
) -> (Vec<ModelRow>, Choices) {
    let shelf = Shelf::new(state, now, local(state, accounts));
    let rows = shelf.rows();
    let mut choices = resolve(state, &rows, shelf.choices.clone());
    choices.instead = shelf.instead(state, &choices.default);
    super::connections::offer(state, &mut choices);
    if let Some(ledger) = state
        .clients_home()
        .filter(|_| !choices.connection_policy.connections_only)
        .and_then(|home| vapor_providers::opencode::wallet::Wallet::for_home(&home).ok())
        .and_then(|wallet| wallet.snapshot().ok())
    {
        choices.paid_fallback = ledger.settings();
        if ledger.may_fallback() && shelf.may_pay(state, &choices) {
            choices.instead = Some(Instead {
                choice: Choice {
                    target: Target::Model(Family::Mistral),
                    effort: None,
                    ultra: false,
                    folder: None,
                    login: None,
                    openrouter_model: None,
                },
                why: "All subscriptions are full. OpenRouter charges apply".into(),
            });
        }
    }
    if let Some(client) = choices.personal.home
        && !rows.iter().any(|row| row.client == client)
        && choices
            .connection_policy
            .defaults
            .keys()
            .any(|kind| model_cache::client(*kind) == client)
        && !matches!(
            choices.default.target,
            Target::Mission | Target::Model(Family::Local)
        )
    {
        // The picker reviews the paid route even if there is no subscription row.
        choices.default.target = Target::Model(choice::first_model(&choices, client));
        choices.default.effort = None;
        choices.default.ultra = false;
        choices.instead = None;
    }
    (rows, choices)
}

/// [limit.other-client] Check again under the launch lock. The quote covers the
/// model and money. It cannot tell us whether a subscription recovered.
pub(super) fn paid_stand_in(state: &DaemonState) -> Result<(), No> {
    let now = DaemonState::now_secs();
    let accounts = state
        .logins_now(now)
        .ok_or_else(|| No::new(Refusal::Changed, "Check your subscriptions again."))?;
    let (_, choices) = board(state, now, &accounts);
    if choices
        .instead
        .is_some_and(|i| i.choice.target == Target::Model(Family::Mistral))
    {
        Ok(())
    } else {
        Err(No::new(
            Refusal::Changed,
            "Paid fallback changed. Check the subscriptions before starting.",
        ))
    }
}

/// The model and login verified at Enter while the default has no room.
pub(super) fn stands_in(
    state: &DaemonState,
    default: &Choice,
    shown: &Choice,
) -> Result<(Started, AccountId), No> {
    let changed = |say| No::new(Refusal::Changed, say);
    let shelf = Shelf::for_start(state)?;
    let wish = wish(default).ok_or_else(|| changed("The default has changed.".into()))?;
    let name = wish.family.name();
    if !shelf.lacks_room(&wish) {
        return Err(changed(format!(
            "{name} has room again. Press Enter to start it."
        )));
    }
    let found = shelf.counterpart(state, &wish, Some(shown.target));
    let found = found.filter(|(runs, _)| {
        shown.effort == runs.choice_effort() && shown.ultra == (runs.ultra == Some(true))
    });
    found.ok_or_else(|| {
        changed(format!(
            "What stands in for {name} has changed. Check it before you press Enter."
        ))
    })
}

/// The same for a worker of a mission that may use these models, or any when it names none.
/// Nobody presses Enter for a worker. So it costs money only where the person has no other login
/// that could run the mission, not even one that is full or signed out.
pub(crate) fn for_worker(state: &DaemonState, allowed: &[Family]) -> Vec<ModelRow> {
    let mut shelf = Shelf::read(state);
    let may = |family: &Family| allowed.is_empty() || allowed.contains(family);
    let could = |login: &&AccountRecord| {
        let mut families = Family::ALL.into_iter().filter(may);
        families.any(|family| shelf.lists.offer(&login.id, family).is_some())
    };
    let open = for_new_work(&shelf.logins).into_iter();
    shelf.included_only = Some(!open.filter(could).all(per_token));
    shelf.rows()
}

pub(super) struct Reset {
    pub login: AccountId,
    pub family: Family,
    pub at: Secs,
    pub known: bool,
}

/// The board combines logins, but a waiting session may be tied to just one.
/// Keep the login with each offer and read its meters once for all waiting sessions.
/// The second list names the separate logins.
pub(super) fn resets(state: &DaemonState) -> (Vec<Reset>, Vec<AccountId>) {
    let shelf = Shelf::read(state);
    let mut offers = Vec::new();
    for login in &shelf.logins {
        let client = model_cache::client(login.provider);
        for family in Family::ALL {
            if family.client() != client || shelf.lists.offer(&login.id, family).is_none() {
                continue;
            }
            let (at, known) = match shelf.room(login, family) {
                Room::Ready => (0, false),
                Room::UsedUp { until: Some(at) } => (at, true),
                Room::UsedUp { until: None } if limit_is_a_guess(login, shelf.now) => {
                    (lifts_at(&login.readiness).unwrap_or_default(), false)
                }
                Room::UsedUp { until: None } | Room::NoLogin => continue,
            };
            offers.push(Reset {
                login: login.id.clone(),
                family,
                at,
                known,
            });
        }
    }
    let separate = shelf.logins.iter().filter(|login| login.is_separate());
    let separate = separate.map(|login| login.id.clone()).collect();
    (offers, separate)
}

/// Whether some login can start this model at once, or the one login that the person chose. If
/// none can, the words say why, and nothing else starts in its place.
pub(crate) fn launch(state: &DaemonState, family: Family, only: Option<&str>) -> Result<(), No> {
    let shelf = Shelf::for_start(state)?;
    if let Some(only) = only {
        return shelf.starts_on(only, family);
    }
    let name = family.name();
    // Setup can change between two background reads. Check it again on an explicit start.
    let room = if family.client() == Client::OpenCode {
        if model_cache::opencode(&state.effective_home_dir()).contains(&family) {
            return Ok(());
        }
        Room::NoLogin
    } else {
        shelf
            .model(family)
            .map_or(Room::NoLogin, |model| model.room)
    };
    let (why, say) = match room {
        Room::Ready => return Ok(()),
        Room::UsedUp { .. } => {
            let paid = shelf.logins.iter().find(|login| {
                shelf.room_unnamed(login, family) != Room::Ready
                    && shelf.starts_on(&login.id.0, family).is_ok()
            });
            let say = paid.map_or(format!("No login has room for {name}."), |login| {
                let who = usage::items::name(login, &shelf.logins);
                format!(
                    "Only {who} has room for {name}, and it can be billed per token. Choose New \
                     session on its page under Usage."
                )
            });
            (Refusal::UsedUp, say)
        }
        Room::NoLogin => (
            Refusal::SignedOut,
            format!("No signed-in login offers {name}."),
        ),
    };
    Err(No::new(why, say))
}

/// What this machine's logins offer.
struct Shelf {
    lists: Lists,
    /// In the order in which sessions take them, the separate ones too.
    logins: Vec<AccountRecord>,
    choices: Choices,
    opencode: Vec<Offer>,
    /// The logins that hold the managers' reserve, while a mission is active.
    reserve: Option<Vec<AccountId>>,
    /// For a worker: whether only the person may use a login that is billed per token.
    included_only: Option<bool>,
    now: Secs,
}

impl Shelf {
    fn may_pay(&self, state: &DaemonState, choices: &Choices) -> bool {
        choices.instead.is_none()
            && !choices.connections_invalid
            && choices.connection_policy.defaults.is_empty()
            && choices.personal.error.is_none()
            && choices.personal.problems.is_empty()
            && wish(&choices.default).is_some_and(|wish| {
                wish.family.client() != Client::OpenCode && self.lacks_room(&wish)
            })
            && self.opencode.iter().any(|o| o.family == Family::Mistral)
            && crate::settings::is_on(state, Setting::SwitchLogins)
            && crate::settings::is_on(state, Setting::OtherClients)
            && vapor_providers::at_limit::subscriptions_exhausted(&self.logins, self.now)
    }

    fn read(state: &DaemonState) -> Self {
        let now = DaemonState::now_secs();
        Self::new(state, now, logins(state, now))
    }

    fn for_start(state: &DaemonState) -> Result<Self, No> {
        let now = DaemonState::now_secs();
        let logins = try_logins(state, now).ok_or_else(|| {
            No::new(
                Refusal::Failed,
                "Vapor couldn't read your logins. Press Enter to try again.",
            )
        })?;
        Ok(Self::new(state, now, logins))
    }

    fn new(state: &DaemonState, now: Secs, mut logins: Vec<AccountRecord>) -> Self {
        let home = state.effective_home_dir();
        logins.sort_by_cached_key(|login| rank_key(login, now));
        let lists = Lists::read(&home);
        Self {
            opencode: OpenCodeWatch::offers(&home),
            lists,
            choices: current(state).choices,
            reserve: usage::reserve(state, logins.iter(), now),
            included_only: None,
            logins,
            now,
        }
    }

    fn rows(&self) -> Vec<ModelRow> {
        let rows = Client::ALL
            .into_iter()
            .filter_map(|client| self.row(client));
        rows.collect()
    }

    fn row(&self, client: Client) -> Option<ModelRow> {
        let models: Vec<_> = if client == Client::OpenCode {
            self.opencode
                .iter()
                .filter_map(|offer| self.model(offer.family))
                .collect()
        } else {
            Family::ALL
                .into_iter()
                .filter(|f| f.client() == client)
                .filter_map(|f| self.model(f))
                .collect()
        };
        (!models.is_empty()).then_some(ModelRow { client, models })
    }

    /// Whether this login can start the family. What a mission's manager needs to go on is
    /// no room for anything else, as in a lease.
    fn room(&self, login: &AccountRecord, family: Family) -> Room {
        if self.included_only == Some(true) && per_token(login) {
            return Room::UsedUp { until: None };
        }
        let room = model_cache::room(login, family, self.now);
        let kept = |holders: &Vec<_>| !leaves_reserve(login, holders, self.now);
        if room == Room::Ready && self.reserve.as_ref().is_some_and(kept) {
            return Room::UsedUp {
                until: kept_until(login),
            };
        }
        room
    }

    /// The same for a start that names no login. One that is billed per token is left to the
    /// person while its client has another one that is signed in.
    fn room_unnamed(&self, login: &AccountRecord, family: Family) -> Room {
        if self.included_only.is_none() && only_by_name(login, &self.logins) {
            return Room::UsedUp { until: None };
        }
        self.room(login, family)
    }

    fn lacks_room(&self, wish: &Started) -> bool {
        let model = self.model(wish.family);
        model.is_some_and(|model| model.room != Room::Ready)
    }

    /// What the default runs as on a login with room, as for a session at its limit: the first
    /// model of its own client, else of another one, at the same level. `only` is the one that
    /// the person saw. Nobody chose it, so it never costs money.
    fn counterpart(
        &self,
        state: &DaemonState,
        wish: &Started,
        only: Option<Target>,
    ) -> Option<(Started, AccountId)> {
        let may =
            |family| family != wish.family && only.is_none_or(|only| only == Target::Model(family));
        let runs = |login: &AccountRecord| {
            let listed = |family| {
                let offer = self.lists.offer(&login.id, family);
                offer.filter(|_| may(family)).map(|offer| offer.efforts)
            };
            let client = model_cache::client(login.provider);
            let found = strength::counterpart(wish, client, Quality::Best, listed)?;
            let fits = found.fit == Fit::Equal
                && self.room(login, found.runs.family) == Room::Ready
                && !per_token(login);
            fits.then_some(found.runs)
        };
        let mut kinds = self.logins.iter().map(|login| login.provider);
        let home = kinds.find(|kind| model_cache::client(*kind) == wish.family.client())?;
        let is_apart = kept_apart(&self.logins, None, home, state.host_id(), &[]);
        let able = self.logins.iter().filter(|login| !is_apart(login));
        let able: Vec<_> = able.filter_map(|l| Some((l, runs(l)?))).collect();
        let logins = able.iter();
        let logins = logins.map(|(login, runs)| {
            let model = runs.family.name().to_ascii_lowercase();
            describe(login, Some(&model), self.now)
        });
        let logins: Vec<_> = logins.collect();
        let session = order::Session {
            login: AccountId(String::new()),
            client: home,
            home,
            opus: false,
            switch_logins: crate::settings::is_on(state, Setting::SwitchLogins),
            other_clients: crate::settings::is_on(state, Setting::OtherClients),
            order: self.choices.personal.subscription_order(),
            // The prompt waits for the person, who can claim one themself.
            claim_resets: false,
        };
        let answer = order::at_limit(&session, &logins, |_| Offered::Same, self.now);
        let Step::Move(to) = answer.step else {
            return None;
        };
        let taken = able.into_iter().find(|(login, _)| login.id == to);
        taken.map(|(login, runs)| (runs, login.id.clone()))
    }

    fn instead(&self, state: &DaemonState, default: &Choice) -> Option<Instead> {
        let wish = wish(default).filter(|wish| self.lacks_room(wish))?;
        let (runs, login) = self.counterpart(state, &wish, None)?;
        Some(Instead {
            choice: Choice {
                openrouter_model: None,
                target: Target::Model(runs.family),
                effort: runs.choice_effort(),
                ultra: runs.ultra == Some(true),
                folder: None,
                login: Some(login.0),
            },
            why: self.why_not(wish.family)?,
        })
    }

    /// Why the family can't start, without a full stop: `Claude is full until 9:48pm`.
    fn why_not(&self, family: Family) -> Option<String> {
        let client = family.client();
        let models = self.row(client)?.models;
        let room = models.iter().find(|model| model.family == family)?.room;
        // The limit of this model alone leaves room for the others.
        let alone = models.iter().any(|model| model.room == Room::Ready);
        let who = if alone { family.name() } else { client.name() };
        Some(match room {
            Room::NoLogin => format!("{} is signed out", client.name()),
            Room::UsedUp { until: Some(at) } => {
                let offset = vapor_os::terminal::utc_offset(at).unwrap_or(0);
                format!("{who} is full until {}", clock(at, self.now, offset))
            }
            // Also on hold, or refused by the client while no meter is full.
            Room::UsedUp { until: None } | Room::Ready => format!("{who} has no room"),
        })
    }

    fn starts_on(&self, id: &str, family: Family) -> Result<(), No> {
        let client = family.client();
        let named = |login: &&AccountRecord| {
            login.id.0 == id && model_cache::client(login.provider) == client
        };
        let Some(login) = self.logins.iter().find(named) else {
            return Err(No::new(Refusal::Gone, "That login is gone."));
        };
        let (who, model) = (usage::items::name(login, &self.logins), family.name());
        let (why, say) = match self.room(login, family) {
            Room::NoLogin => (Refusal::SignedOut, format!("{who} is signed out.")),
            _ if self.lists.offer(&login.id, family).is_none() => {
                let say = format!("{who} doesn't offer {model}.");
                (Refusal::SignedOut, say)
            }
            Room::UsedUp { .. } => {
                let say = format!("{who} has no room for {model}.");
                (Refusal::UsedUp, say)
            }
            Room::Ready => return Ok(()),
        };
        Err(No::new(why, say))
    }

    /// What a start of the family gets: the newest release that a login with room has, at any
    /// level that one of them offers for it.
    fn model(&self, family: Family) -> Option<Model> {
        let mine = |login: &&AccountRecord| model_cache::client(login.provider) == family.client();
        let open = for_new_work(&self.logins);
        let logins = open.iter().copied().filter(mine);
        let offer = |login: &AccountRecord| {
            let offer = self.lists.offer(&login.id, family)?;
            Some((self.room_unnamed(login, family), offer))
        };
        let mut offers: Vec<_> = logins.clone().filter_map(offer).collect();
        if let Some(offer) = self.opencode.iter().find(|o| o.family == family) {
            offers.push((Room::Ready, offer.clone()));
        }
        // Where only separate logins have the model, a start has to name one of them.
        let mut by_name = Vec::new();
        if offers.is_empty() {
            for login in self.logins.iter().filter(mine) {
                let Some((room, offer)) = offer(login) else {
                    continue;
                };
                if room != Room::NoLogin {
                    by_name.push(login.id.0.clone());
                }
                offers.push((Room::NoLogin, offer));
            }
        }
        offers.sort_by_key(|(room, offer)| (back(*room), Reverse(version(offer))));

        let (room, first) = offers.first()?;
        let same = |(r, offer): &&(Room, Offer)| r == room && offer.release == first.release;
        let same: Vec<_> = offers.iter().filter(same).collect();
        let offered = |e: &Effort| same.iter().any(|(_, offer)| offer.efforts.contains(e));
        let signed_in = offers.iter().filter(|(room, _)| *room != Room::NoLogin);
        let newest = signed_in.map(|(_, o)| o).max_by_key(|o| version(o));
        let newer = |o: &&Offer| *room == Room::Ready && version(o) > version(first);
        // Vapor tries a login again before the first reset that a meter names. Then nobody knows
        // when the first one returns.
        let sooner = |login: &AccountRecord| {
            limit_is_a_guess(login, self.now)
                && offer(login).is_some()
                && lifts_at(&login.readiness).is_some_and(|at| at < back(*room))
        };
        let unsure = logins.clone().any(sooner);
        // Until a login has answered, the name is a guess.
        let known = family.client() == Client::OpenCode || self.lists.newest(family).is_some();
        let mut efforts: Vec<_> = Effort::ALL.into_iter().filter(offered).collect();
        let ready = logins.filter(|login| self.room_unnamed(login, family) == Room::Ready);
        let ranked = |effort| {
            self.lists
                .takes(ready.clone(), &Started::new(family, effort), self.now)
                .into_iter()
                .flatten()
                .map(|login| login.0)
                .collect::<Vec<_>>()
        };
        let usual = choice::effort(&self.choices, family, None, Some(&efforts));
        let mut order = ranked(usual);
        let mut by_effort = Vec::new();
        if order.len() > 1 {
            // The switches of Codex stand among its levels, and a login may lack them too.
            for &level in &efforts {
                if Some(level) != usual {
                    let ids = ranked(Some(level));
                    if ids != order {
                        by_effort.push((level, ids));
                    }
                }
            }
        }
        order.extend(by_name);
        // Claude Code has it as a setting beside the level, for every model with this one.
        if family.client() == Client::Claude && efforts.contains(&Effort::Xhigh) {
            efforts.push(Effort::Ultra);
        }
        Some(Model {
            family,
            name: known
                .then(|| display_name(first))
                .and_then(Model::plain_name),
            cost: Some(Cost::for_family(family)),
            release: Some(first.release.clone()).filter(|id| known && !id.is_empty()),
            newest: newest.filter(newer).map(|o| o.release.clone()),
            order,
            by_effort,
            efforts,
            room: match room {
                Room::UsedUp { .. } if unsure => Room::UsedUp { until: None },
                room => *room,
            },
        })
    }
}

/// What the default asks for, if it is a model on any login.
fn wish(default: &Choice) -> Option<Started> {
    let Target::Model(family) = default.target else {
        return None;
    };
    default.login.is_none().then(|| Started {
        ultra: Some(default.ultra),
        ..Started::new(family, default.effort)
    })
}

fn display_name(offer: &Offer) -> String {
    let name = offer.family.name();
    if offer.family == Family::Local {
        if offer.release.is_empty() {
            return "Choose in pane".into();
        }
        // Keep the exact tag in release, including the default tag that Ollama adds.
        let id = offer
            .release
            .strip_suffix(":latest")
            .unwrap_or(&offer.release);
        let (model, tag) = id.split_at(id.find(':').unwrap_or(id.len()));
        let mut label = String::new();
        for word in model.split(['-', '_']).filter(|word| !word.is_empty()) {
            if !label.is_empty() {
                label.push(' ');
            }
            let mut letters = word.chars();
            label.push(letters.next().unwrap().to_ascii_uppercase());
            label.push_str(letters.as_str());
        }
        label.push_str(&tag.replace('_', " "));
        return label;
    }
    if offer.family == Family::OpenRouter && offer.release.is_empty() {
        return "Search OpenRouter".into();
    }
    if offer.family.client() == Client::OpenCode {
        return reviewed_by_id(&offer.release)
            .map_or(name, |model| model.name)
            .to_owned();
    }
    let mut parts = version(offer).unwrap_or_default();
    while parts.len() > 1 && parts.last() == Some(&0) {
        parts.pop();
    }
    if parts.is_empty() {
        return name.into();
    }
    let number = parts
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(".");
    format!("{name} {number}")
}

/// Without the date, because a later snapshot isn't a newer release.
fn version(offer: &Offer) -> Option<Vec<u32>> {
    let (_, version) = choice::release_for(offer.family.client(), &offer.release)?;
    Some(version.into_iter().take(3).collect())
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
    try_logins(state, now).unwrap_or_default()
}

pub(super) fn try_logins(state: &DaemonState, now: Secs) -> Option<Vec<AccountRecord>> {
    for _ in 0..200 {
        if let Ok(ledger) = state.ledger().try_read() {
            let all: Vec<_> = ledger.accounts_at(now).collect();
            drop(ledger);
            return Some(local(state, &all));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    None
}

fn local(state: &DaemonState, accounts: &[AccountRecord]) -> Vec<AccountRecord> {
    local_catalogs(accounts, Some(state.host_id()), &local_hostname())
        .into_iter()
        .cloned()
        .collect()
}

/// Asks the logins for their models whenever a list is old, so that the picker never waits.
/// It starts their clients, so a daemon that doesn't read usage must not run it.
pub(crate) fn keep_fresh(state: DaemonState) -> impl Future<Output = ()> {
    // Register before spawning so even the first screen reads the snapshot.
    let watch = OpenCodeWatch::start(state.effective_home_dir());
    async move {
        tokio::join!(keep_logins(&state), watch.keep_fresh(&state));
    }
}

async fn keep_logins(state: &DaemonState) {
    loop {
        let reader = state.clone();
        let changed = crate::blocking::run(move || {
            if reader.allow_subscriptions().is_err() {
                return false;
            }
            let (home, now) = (reader.effective_home_dir(), DaemonState::now_secs());
            let logins = logins(&reader, now);
            model_cache::due(&home, &logins, now) && model_cache::refresh(&home, &logins, now)
        });
        if changed.await.unwrap_or(false) {
            super::touch(state);
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// One snapshot per watched home. Never hold the lock while reading a file.
struct OpenCodeWatch(PathBuf);

impl OpenCodeWatch {
    fn snapshots() -> MutexGuard<'static, BTreeMap<PathBuf, Vec<Offer>>> {
        static ROWS: Mutex<BTreeMap<PathBuf, Vec<Offer>>> = Mutex::new(BTreeMap::new());
        ROWS.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start(home: PathBuf) -> Self {
        Self::snapshots().insert(home.clone(), Vec::new());
        Self(home)
    }

    fn offers(home: &Path) -> Vec<Offer> {
        let saved = Self::snapshots().get(home).cloned();
        // Daemons with background probes disabled still see the local setup.
        saved.unwrap_or_else(|| opencode_offers(home))
    }

    async fn keep_fresh(&self, state: &DaemonState) {
        loop {
            self.refresh(state, opencode_offers).await;
            tokio::time::sleep(LOOK).await;
        }
    }

    async fn refresh(
        &self,
        state: &DaemonState,
        read: impl FnOnce(&Path) -> Vec<Offer> + Send + 'static,
    ) {
        let home = self.0.clone();
        let Ok(offers) = crate::blocking::run(move || read(&home)).await else {
            return;
        };
        let mut rows = Self::snapshots();
        if rows.get(&self.0) != Some(&offers) {
            rows.insert(self.0.clone(), offers);
            drop(rows);
            super::touch(state);
        }
    }
}

impl Drop for OpenCodeWatch {
    fn drop(&mut self) {
        Self::snapshots().remove(&self.0);
    }
}

/// Refresh cached OpenCode offers immediately after a local model change.
pub(crate) async fn refresh_opencode(state: &DaemonState) {
    let home = state.effective_home_dir();
    let read_home = home.clone();
    let Ok(offers) = crate::blocking::run(move || opencode_offers(&read_home)).await else {
        return;
    };
    let mut rows = OpenCodeWatch::snapshots();
    if let Some(slot) = rows.get_mut(&home)
        && *slot != offers
    {
        *slot = offers;
        drop(rows);
        super::touch(state);
    }
}

fn opencode_offers(home: &Path) -> Vec<Offer> {
    // Vapor starts OpenCode with its own provider profile. The standalone CLI lists
    // a different catalog, so use the wrapper's releases and the person's preferences.
    Lists::default().opencode_offers(home, &AccountId(OPENCODE.into()))
}

// ---- The choices ----

mod personal;
#[cfg(test)]
mod personal_tests;
use personal::current;
pub(crate) use personal::{change_default, import};

static ONE: Mutex<()> = Mutex::new(());

/// What the person chose before. It lies beside the daemon's other state.
#[derive(Serialize, Deserialize)]
struct Saved {
    /// Whether the person set the default. Until then it follows the logins.
    chosen: bool,
    #[serde(default)]
    imported: bool,
    #[serde(flatten)]
    choices: Choices,
}

impl Default for Saved {
    fn default() -> Self {
        // The placeholder Home shows before the first feed is not a saved effort.
        let mut choices = Home::empty().choices;
        choices.default.effort = None;
        Self {
            chosen: false,
            imported: false,
            choices,
        }
    }
}

/// A daemon without a state folder is a test, and it keeps nothing.
fn file(state: &DaemonState) -> Option<PathBuf> {
    Some(state.state_path()?.with_file_name("choices.json"))
}

fn saved(state: &DaemonState) -> Saved {
    load(state).unwrap_or_default()
}

fn load(state: &DaemonState) -> io::Result<Saved> {
    let Some(path) = file(state) else {
        return Ok(Saved::default());
    };
    let mut saved: Saved = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => {
            return Ok(Saved::default());
        }
        Err(e) => return Err(e),
    };
    // Older screens could save a paid model. A mission can also use the first
    // per-client default, so keep paid choices only in the recent list.
    saved
        .choices
        .models
        .retain(|&family| !paid(Target::Model(family)));
    let target = saved.choices.default.target;
    // Changing quality can leave the old client behind. OpenCode has no automatic model.
    if paid(target) || (!saved.chosen && target == Target::Model(Family::Local)) {
        saved.chosen = false;
        saved.choices.default = Home::empty().choices.default;
    }
    Ok(saved)
}

fn paid(target: Target) -> bool {
    matches!(target, Target::Connection(_))
        || matches!(target, Target::Model(family) if Cost::for_family(family) == Cost::PerRequest)
}

fn change(state: &DaemonState, change: impl FnOnce(&mut Saved)) -> io::Result<()> {
    // Two starts may come at once, and each one has to stay.
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(file) = file(state) else {
        return Err(io::Error::other("this daemon keeps no state"));
    };
    // Rebuild a damaged recent list on the next start. The separate
    // preferences file never participates in this recovery write.
    let mut saved = saved(state);
    change(&mut saved);
    write_private_atomic(&file, &serde_json::to_vec(&saved)?)
}

pub(crate) fn choices(state: &DaemonState) -> Choices {
    choices_for(state, &read(state))
}

/// The level that a start of this model gets when nobody names one: what the person saved for
/// it, or what the setting says, and never more than the model offers.
pub(crate) fn usual(state: &DaemonState, family: Family) -> Option<Effort> {
    let rows = read(state);
    let model = rows
        .iter()
        .flat_map(|row| &row.models)
        .find(|m| m.family == family);
    choice::effort(
        &choices_for(state, &rows),
        family,
        None,
        model.map(|m| m.efforts.as_slice()),
    )
}

/// Whether some login offers this model with the switch that splits large tasks among agents.
pub(crate) fn has_ultra(state: &DaemonState, family: Family) -> bool {
    let rows = read(state);
    let model = rows
        .iter()
        .flat_map(|row| &row.models)
        .find(|m| m.family == family);
    model.is_some_and(|m| m.efforts.contains(&Effort::Ultra))
}

/// What the person saved with the default, such as `Opus high`, while it is a model. It goes
/// before the setting.
pub(crate) fn saved_start(state: &DaemonState) -> Option<Started> {
    let Saved {
        chosen, choices, ..
    } = current(state);
    let Target::Model(family) = choices.default.target else {
        return None;
    };
    let mut start = Started::new(family, choices.default.effort);
    start.ultra = start.ultra.or(choices.default.ultra.then_some(true));
    chosen.then_some(start)
}

pub(crate) fn preferences(state: &DaemonState) -> vapor_proto::home::Personal {
    current(state).choices.personal
}

pub(super) fn choices_for(state: &DaemonState, rows: &[ModelRow]) -> Choices {
    resolve(state, rows, current(state).choices)
}

fn resolve(state: &DaemonState, rows: &[ModelRow], mut choices: Choices) -> Choices {
    let chosen = choices.personal.home.is_some()
        || choices.personal.order.is_some()
        || matches!(
            choices.default.target,
            Target::Mission | Target::Model(Family::Local)
        );
    // OpenCode's own default and recent models order its row. They never choose
    // what Enter starts. Keep the local-only setup and an explicit local default.
    let local = Target::Model(Family::Local);
    let only_local =
        matches!(rows, [row] if row.models.len() == 1 && row.models[0].family == Family::Local);
    if choices.default.target == local || (!chosen && only_local) {
        choices.default.target = local;
        choices.default.effort = None;
        choices.default.ultra = false;
    } else if let Target::Model(preferred) = choices.default.target {
        let row = choices
            .personal
            .subscription_order()
            .clients()
            .into_iter()
            .find_map(|client| rows.iter().find(|row| row.client == client));
        let client = row.map_or(preferred.client(), |row| row.client);
        // A missing family can temporarily yield to the strongest available
        // model. Never infer an opt-in to Fable or a third-party quota.
        let wanted = [choice::first_model(&choices, client)]
            .into_iter()
            .chain(strength::models(client).iter().copied());
        let models = row.map_or(&[][..], |row| &row.models);
        let offered = wanted
            .clone()
            .find_map(|family| models.iter().find(|m| m.family == family));
        let family = offered.map_or_else(
            || wanted.clone().next().unwrap_or(preferred),
            |model| model.family,
        );
        choices.default.effort = choice::effort(
            &choices,
            family,
            None,
            offered.map(|m| m.efforts.as_slice()),
        );
        // The switch belongs to the model that it was saved with.
        choices.default.ultra = choices.personal.ultra.contains(&family)
            && offered.is_none_or(|m| m.efforts.contains(&Effort::Ultra));
        choices.default.target = Target::Model(family);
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
    choices.projects = state.home_signal().projects.lock().unwrap().clone();
    choices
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
    choices_for(state, &[]).folders.swap_remove(0)
}

pub(crate) async fn set_default(state: &DaemonState, choice: Choice) -> Reply {
    if matches!(choice.target, Target::Connection(_)) {
        return super::connections::set_default(state, choice).await;
    }
    if choice
        .login
        .as_deref()
        .is_some_and(|id| id.starts_with("connection/"))
    {
        return Err(super::connections::changed());
    }
    super::connections::logins(state)?;
    if paid(choice.target) {
        return Err(No::new(
            Refusal::Failed,
            "You pay per request for this model. Choose it for each prompt.",
        ));
    }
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

#[tokio::test]
async fn a_slow_opencode_refresh_leaves_claude_and_the_last_row_available() {
    use tokio::sync::oneshot;
    use vapor_proto::{AccountReadiness, ProviderKind};

    let home = tempfile::tempdir().unwrap();
    let state = DaemonState::new(
        Default::default(),
        Some(home.path().join("pool.json")),
        None,
    )
    .with_home_dir(home.path().to_owned());
    state
        .upsert_account(AccountRecord {
            facets: Default::default(),
            id: AccountId("claude:a".into()),
            label: "a".into(),
            provider: ProviderKind::Claude,
            host_id: None,
            pinned_host: None,
            config_dir: Some("/logins/a".into()),
            readiness: AccountReadiness::Ready,
            usage: None,
            active_sessions: 0,
            active_frontier_sessions: 0,
            supports_images: true,
        })
        .await
        .unwrap();
    let watch = OpenCodeWatch::start(state.effective_home_dir());
    let mut wake = state.home_signal().subscribe();
    watch.refresh(&state, opencode_offers).await;
    let claude = read(&state);
    assert_eq!(claude.len(), 1);
    assert_eq!(claude[0].client, Client::Claude);
    assert!(!wake.has_changed().unwrap());

    let own = home.path().join(".local/share/vapor-opencode");
    std::fs::create_dir_all(&own).unwrap();
    let setup = own.join("allowance.json");
    std::fs::write(&setup, r#"{"connection":{}}"#).unwrap();
    watch.refresh(&state, opencode_offers).await;
    let both = read(&state);
    assert_eq!(both[1].client, Client::OpenCode);
    assert!(wake.has_changed().unwrap());
    wake.borrow_and_update();
    watch.refresh(&state, opencode_offers).await;
    assert!(!wake.has_changed().unwrap());

    std::fs::remove_file(setup).unwrap();
    let (begin, started) = oneshot::channel();
    let (resume, wait) = oneshot::channel();
    let slow = watch.refresh(&state, move |home| {
        begin.send(()).unwrap();
        wait.blocking_recv().unwrap();
        opencode_offers(home)
    });
    tokio::join!(slow, async {
        started.await.unwrap();
        assert_eq!(read(&state), both);
        launch(&state, Family::Opus, None).unwrap();
        assert!(launch(&state, Family::Kimi, None).is_err());
        resume.send(()).unwrap();
    });
    assert!(wake.has_changed().unwrap());
    assert_eq!(read(&state), claude);

    // Cancelling the loop releases the snapshot, even before its first poll.
    drop(watch);
    let refresh = keep_fresh(state.clone());
    std::fs::write(own.join("allowance.json"), r#"{"connection":{}}"#).unwrap();
    assert_eq!(read(&state), claude);
    drop(refresh);
    assert_eq!(read(&state), both);
}

// [prompt.default]
#[tokio::test]
async fn paid_models_are_choices_for_one_prompt_even_when_they_are_the_only_row() {
    let home = tempfile::tempdir().unwrap();
    let daemon = || {
        DaemonState::new(
            Default::default(),
            Some(home.path().join("pool.json")),
            None,
        )
        .with_home_dir(home.path().to_owned())
    };
    let state = daemon();
    let own = home.path().join(".local/share/vapor-opencode");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("allowance.json"), r#"{"connection":{}}"#).unwrap();
    let mut rows = read(&state);
    assert_eq!(rows.len(), 1);
    let choices_here = [
        Family::Kimi,
        Family::Glm,
        Family::Mistral,
        Family::OpenRouter,
    ];
    assert_eq!(rows[0].models.len(), choices_here.len());
    for family in choices_here {
        assert!(rows[0].models.iter().any(|model| model.family == family));
    }
    let astra = Target::Model(Family::Astra);
    assert_eq!(choices(&state).default.target, astra);

    let mut usual = Home::empty().choices.default;
    usual.effort = Some(Effort::High);
    set_default(&state, usual.clone()).await.unwrap();
    let before = std::fs::read(file(&state).unwrap()).unwrap();
    for _ in 0..rows[0].models.len() {
        rows[0].models.rotate_left(1);
        let family = rows[0].models[0].family;
        launch(&state, family, None).unwrap();
        let paid = Choice {
            openrouter_model: None,
            target: Target::Model(family),
            effort: None,
            ultra: false,
            folder: None,
            login: None,
        };
        assert!(set_default(&state, paid).await.is_err());
        assert_eq!(std::fs::read(file(&state).unwrap()).unwrap(), before);
        assert_eq!(choices_for(&state, &rows).default, usual);
    }
    assert!(launch(&state, Family::Opus, None).is_err());

    // A paid choice saved by an older daemon can still be picked from the recent list.
    let paid = Choice {
        target: Target::Model(Family::Kimi),
        effort: None,
        ..usual
    };
    change(&state, |old| {
        choice::make_default(&mut old.choices, &paid);
        choice::remember(&mut old.choices, &paid);
    })
    .unwrap();
    let again = daemon();
    assert!(saved_start(&again).is_none());
    let restored = choices(&again);
    assert_eq!(restored.default.target, astra);
    assert!(!restored.models.contains(&Family::Kimi));
    assert_eq!(restored.recent, [paid]);

    // Adding or losing local weights must never turn a local choice into a paid one.
    let installed = home.path().join(".ollama/models/manifests/one");
    std::fs::create_dir_all(&installed).unwrap();
    assert_eq!(choices(&again).default.target, astra);
    let local = Choice {
        target: Target::Model(Family::Local),
        effort: None,
        ..restored.default
    };
    set_default(&again, local.clone()).await.unwrap();
    assert_eq!(choices(&again).default, local);
    std::fs::remove_dir(installed).unwrap();
    assert_eq!(choices(&again).default, local);
    assert!(launch(&again, Family::Local, None).is_err());
    change_default(
        &again,
        String::new(),
        vapor_proto::home::DefaultEdit::Home { client: None },
    )
    .await
    .unwrap();
    assert_eq!(choices(&again).default.target, astra);
}

#[test]
fn a_model_shows_its_release_without_the_snapshot_date() {
    for (family, id, expected) in [
        (Family::Opus, "claude-opus-5-6-20261201", "Opus 5.6"),
        (Family::Astra, "gpt-6.3-astra", "Astra 6.3"),
        (Family::Neon, "gemini-4-neon", "Neon 4"),
        (Family::Helium, "gemini-helium", "Helium"),
        (Family::Opus, "claude-opus-5-0-1", "Opus 5.0.1"),
        (Family::Opus, "claude-opus-5-6-preview", "Opus"),
    ] {
        let offer = Offer {
            login: AccountId("example".into()),
            family,
            release: id.into(),
            efforts: vec![],
        };
        assert_eq!(display_name(&offer), expected);
        assert_eq!(Cost::for_family(family), Cost::Included);
    }
}

#[test]
fn the_opencode_row_names_the_reviewed_release_and_says_who_pays() {
    let lists = Lists::default();
    let families = [
        Family::Mistral,
        Family::Local,
        Family::Kimi,
        Family::Glm,
        Family::OpenRouter,
    ];
    let mut shelf = Shelf {
        opencode: families
            .into_iter()
            .map(|family| lists.offer(&AccountId(OPENCODE.into()), family).unwrap())
            .collect(),
        lists,
        logins: vec![],
        choices: Home::empty().choices,
        reserve: None,
        included_only: None,
        now: 1,
    };
    let row = shelf.row(Client::OpenCode).unwrap();
    assert_eq!(
        row.models.iter().map(|m| m.family).collect::<Vec<_>>(),
        families
    );
    for (family, id) in [
        (Family::Kimi, "moonshotai/kimi-k3.1-pro"),
        (Family::Glm, "z-ai/glm-5.4"),
        (Family::Mistral, "mistralai/mistral-5-flash"),
    ] {
        let reviewed = reviewed_by_id(id).unwrap();
        let model = shelf.model(family).unwrap();
        assert_eq!(model.release.as_deref(), Some(reviewed.id));
        assert_eq!(model.name(), reviewed.name);
        assert_eq!(model.cost, Some(Cost::PerRequest));
    }
    let search = shelf.model(Family::OpenRouter).unwrap();
    assert_eq!(search.name(), "Search OpenRouter");
    assert_eq!(search.cost, Some(Cost::PerRequest));
    assert_eq!(row.models[1].cost, Some(Cost::Local));
    assert_eq!(row.models[1].name(), "Choose in pane");
    shelf.opencode[1].release = "qwen3-coder:latest".into();
    assert_eq!(shelf.model(Family::Local).unwrap().name(), "Qwen3 Coder");
    shelf.opencode[1].release = "qwen3_coder:30b_q4".into();
    assert_eq!(
        shelf.model(Family::Local).unwrap().name(),
        "Qwen3 Coder:30b q4"
    );

    let exact = "a".repeat(40);
    shelf.opencode[1].release.clone_from(&exact);
    assert_eq!(
        shelf.model(Family::Local).unwrap().name(),
        format!("A{}", "a".repeat(39))
    );
    let id = format!("{exact}:30b");
    shelf.opencode[1].release.clone_from(&id);
    let local = shelf.model(Family::Local).unwrap();
    assert_eq!(local.name(), format!("A{}…", "a".repeat(38)));
    assert_eq!(local.release.as_ref(), Some(&id));
}

#[cfg(test)]
#[path = "models_tests.rs"]
mod tests;
