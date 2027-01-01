// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What a session does at a limit. It takes the first line that fits:
//!
//! 1. Its own login has room, or will within ten minutes, or Vapor is claiming its free reset.
//! 2. Claim the free reset of its own login, if a third of a week comes back. On the last day
//!    of an offer: that of any login of its client, if a seventh comes back.
//! 3. Another login of its client with room. When only the limit of its own model is full, and
//!    no other login has room for that model: Opus on its own login.
//! 4. Claim the free reset of a login of its client, if a seventh of a week comes back.
//! 5. Another client, preferring the one the session began in, then the person's order.
//! 6. A login with little left, then the last choice, then a login of its client that offers less.
//! 7. Any free reset that gives back five points.
//! 8. Wait for the login that has room first.
//!
//! The session, the daemon's free resets, and the forecast all ask here, so they can't disagree.
//! The caller describes every login for the model that would run there.

use std::cmp::Reverse;

use serde::{Deserialize, Serialize};
use vapor_proto::home::SubscriptionOrder;
use vapor_proto::{AccountId, ProviderKind, QuotaWindow};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;

/// A session waits this long for its own login. A move would end its shells and helpers, and
/// the next login would read the whole conversation again.
const SOON: u64 = 10 * MINUTE;
/// How long a session waits for the answer to a claim.
pub const CLAIM_SECS: u64 = 3 * MINUTE;

/// Shares of a limit, in basis points.
const ALL: u64 = 10_000;
const THIRD: u64 = ALL / 3;
const SEVENTH: u64 = ALL / 7;
const TENTH: u64 = ALL / 10;
const FIVE_POINTS: u64 = ALL / 20;
/// What a session at work uses within an hour.
const HOUR_OF_WEEK: u64 = 250;
const HOUR_OF_FIVE: u64 = 1_000;
/// So little left counts as nothing. Several sessions use it up between two readings.
const ONE_TURN: u64 = 100;
const SEVERAL_TURNS: u64 = 300;

/// What a login offers for the session's work, the best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Offered {
    /// The session's model at its level, or an equal one of another client.
    Same,
    /// The login's list lacks the model. The lower the number, the nearer what it has instead.
    Less(u8),
    Nothing,
}

/// Whether a login takes turns, apart from its meters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Door {
    Open,
    /// It refused the session, and no reading since then shows less use. The client may have
    /// named the end.
    Refused(Option<u64>),
    /// On hold or signed out.
    Shut,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FreeReset {
    pub ends: Option<u64>,
    /// Since when Vapor is claiming it.
    pub claimed_at: Option<u64>,
}

/// One login as the session finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    pub id: AccountId,
    pub client: ProviderKind,
    pub five_hour: Option<QuotaWindow>,
    pub week: Option<QuotaWindow>,
    /// The week of the model that would run, where that model has its own.
    pub model: Option<QuotaWindow>,
    pub door: Door,
    /// It has never shown a limit, so every turn there costs money.
    pub per_token: bool,
    /// Its last tenth is kept for missions.
    pub reserve: bool,
    /// Other sessions in a turn there.
    pub at_work: u32,
    pub reset: Option<FreeReset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub login: AccountId,
    pub client: ProviderKind,
    /// The client that the session began in.
    pub home: ProviderKind,
    /// The session runs another model of Claude, and Opus has room in its own limit there.
    pub opus: bool,
    /// The person's settings.
    pub switch_logins: bool,
    pub other_clients: bool,
    pub order: SubscriptionOrder,
    pub claim_resets: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Which line of the list fitted.
    pub line: u8,
    pub step: Step,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Stay,
    /// Go on in the same login with the newest Opus at the same level.
    StayWithOpus,
    /// Claim the free reset of this login unless that is under way, then ask again.
    Claim(AccountId),
    Move(AccountId),
    /// The login that has room first, and when. Empty when nobody knows.
    Wait(Option<(AccountId, u64)>),
}

/// Answers for one session at its limit. `logins` may hold logins that it can't use.
pub fn at_limit(
    session: &Session,
    logins: &[Login],
    offers: impl Fn(&Login) -> Offered,
    now: u64,
) -> Answer {
    List {
        session,
        logins,
        offers,
        now,
        off: None,
    }
    .answer()
}

/// Whether the login can take one more session for a while. The list asks this of every login
/// before a session moves there.
pub fn has_room(login: &Login, now: u64) -> bool {
    let session = Session {
        login: login.id.clone(),
        client: login.client,
        home: login.client,
        opus: false,
        switch_logins: true,
        other_clients: true,
        order: SubscriptionOrder::default(),
        claim_resets: false,
    };
    let list = List {
        session: &session,
        logins: &[],
        offers: |_: &Login| Offered::Same,
        now,
        off: None,
    };
    list.has_room(login)
}

/// [limit.other-client] Wait for an imminent reset before spending.
pub fn full_past_short_wait(window: &QuotaWindow, now: u64) -> bool {
    window.used == vapor_proto::BasisPoints::FULL
        && window
            .resets_at_secs
            .is_some_and(|end| end > now.saturating_add(SOON))
}

/// [limit.other-client] Preserve the three required subscriptions in paid
/// fallback consent. Every additional login must also show a full meter.
/// A free reset or a short wait takes precedence over paid work.
pub fn subscriptions_exhausted(logins: &[Login], now: u64) -> bool {
    let mut full = [false; ProviderKind::ALL.len()];
    for login in logins.iter().filter(|login| !login.per_token) {
        if login.door == Door::Shut
            || login
                .reset
                .is_some_and(|reset| reset.ends.is_none_or(|end| end > now))
            || !login
                .five_hour
                .iter()
                .chain(&login.week)
                .any(|window| full_past_short_wait(window, now))
        {
            return false;
        }
        full[SubscriptionOrder::default().position(login.client)] = true;
    }
    [
        ProviderKind::Codex,
        ProviderKind::Claude,
        ProviderKind::Antigravity,
    ]
    .into_iter()
    .all(|p| full[SubscriptionOrder::default().position(p)])
}

/// When the daemon looks whether to claim the free reset of a login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claims {
    /// A session at its limit asks. The list has weighed the other logins.
    Asked,
    /// No session asks.
    Unasked,
    /// No session asks, and the Mac may be asleep later until the offer ends.
    LastCall,
}

/// Whether so little is left that the next turns use it up.
pub fn as_good_as_full(week: &QuotaWindow, sessions: u32, now: u64) -> bool {
    left(week, now) <= nothing_left(sessions > 1)
}

/// Whether the daemon claims the free reset of a login, by its newest reading of the week. In
/// the last hour of an offer there is nothing left to keep it for, so any share that comes back
/// is enough.
pub fn pays(
    client: ProviderKind,
    week: &QuotaWindow,
    claims: Claims,
    ends: Option<u64>,
    sessions: u32,
    now: u64,
) -> bool {
    let (left, full) = (left(week, now), as_good_as_full(week, sessions, now));
    let back = comes_back(client, if full { ALL } else { ALL - left }, week, now);
    let goes_on = |ahead| week.resets_at_secs.is_none_or(|at| at > now + ahead);
    let ends_within = |ahead| ends.is_some_and(|at| at <= now + ahead);
    if ends_within(HOUR) {
        return back > 0;
    }
    match claims {
        // A full five-hour limit alone never uses one up.
        Claims::Asked => {
            back >= FIVE_POINTS && goes_on(HOUR) && (left <= TENTH || ends_within(DAY))
        }
        Claims::Unasked => back >= THIRD && goes_on(DAY) && full,
        Claims::LastCall => back >= THIRD && goes_on(HOUR),
    }
}

macro_rules! rules {
    ($($rule:ident)*) => {
        /// What the list goes by. A test turns off each one alone, and some case has to notice.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Rule { $($rule),* }

        #[cfg(test)]
        const RULES: &[Rule] = &[$(Rule::$rule),*];
    };
}

rules! {
    OwnRoom Soon ClaimRuns NoAnswer OwnReset Third LastDay OtherLogin Opus OtherReset
    OtherClient LittleLeft AnyReset
    Refused Shut PerToken Reserve Listed OneTurn SeveralTurns AtWork Lasts
    DayAhead HourAhead FivePoints WeekShort RoomAfter CodexWeek CodexFiveHours
    HomeFirst ClientOrder SoonestReset MostLeft EqualFirst RunningFirst
    SwitchLogins OtherClients ClaimResets
}

struct List<'a, F> {
    session: &'a Session,
    logins: &'a [Login],
    offers: F,
    now: u64,
    off: Option<Rule>,
}

/// The limits of a login, each with what a session at work uses of it within an hour.
fn limits(login: &Login) -> impl Iterator<Item = (&QuotaWindow, u64)> {
    let weeks = login.week.iter().chain(&login.model);
    let five_hour = login.five_hour.iter().map(|limit| (limit, HOUR_OF_FIVE));
    five_hour.chain(weeks.map(|limit| (limit, HOUR_OF_WEEK)))
}

/// What is left of a limit. All of it, once its reset has passed.
fn left(limit: &QuotaWindow, now: u64) -> u64 {
    match limit.resets_at_secs {
        Some(at) if at <= now => ALL,
        _ => limit.used.remaining().into(),
    }
}

/// How little of a limit counts as nothing.
fn nothing(login: &Login, on: impl Fn(Rule) -> bool) -> u64 {
    match login.at_work {
        1.. if on(Rule::SeveralTurns) => nothing_left(true),
        _ if on(Rule::OneTurn) => nothing_left(false),
        _ => 0,
    }
}

fn nothing_left(several_sessions: bool) -> u64 {
    if several_sessions {
        SEVERAL_TURNS
    } else {
        ONE_TURN
    }
}

/// What a claim gives back of a limit, as a share of all of it. Claude keeps the day of its
/// reset. Codex starts anew, so what is left until its own reset is lost.
fn comes_back(client: ProviderKind, used: u64, limit: &QuotaWindow, now: u64) -> u64 {
    match client {
        ProviderKind::Claude => used,
        ProviderKind::Codex => {
            // Some plans have one limit for the month.
            let length = limit.window_secs.max(WEEK);
            let ahead = limit.resets_at_secs.unwrap_or(0).saturating_sub(now);
            (used + ahead.min(length) * ALL / length).saturating_sub(ALL)
        }
        ProviderKind::Antigravity | ProviderKind::Grok => 0,
    }
}

impl Login {
    /// Whether its limits leave a turn. Its door can be closed all the same.
    pub fn has_turns(&self, now: u64) -> bool {
        limits(self).all(|(limit, _)| left(limit, now) > nothing(self, |_| true))
    }
}

fn offer_ends(login: &Login) -> Option<u64> {
    login.reset.and_then(|reset| reset.ends)
}

impl<'a, F: Fn(&Login) -> Offered> List<'a, F> {
    fn on(&self, rule: Rule) -> bool {
        self.off != Some(rule)
    }

    fn left(&self, limit: &QuotaWindow) -> u64 {
        left(limit, self.now)
    }

    fn is_full(&self, login: &Login, limit: &QuotaWindow) -> bool {
        self.left(limit) <= nothing(login, |rule| self.on(rule))
    }

    /// From when the login takes turns. `None` when nobody knows.
    fn back(&self, login: &Login) -> Option<u64> {
        let (mut from, mut full, mut known) = (self.now, false, true);
        for (limit, _) in limits(login) {
            let is_full = self.is_full(login, limit);
            let is_kept = login.reserve && self.left(limit) <= TENTH && self.on(Rule::Reserve);
            if is_full || is_kept {
                // The reserve ends an hour before the reset, which would waste it.
                let early = if is_full { 0 } else { HOUR };
                let ends = limit.resets_at_secs.map(|at| at.saturating_sub(early));
                from = from.max(ends.unwrap_or(0));
                known &= ends.is_some();
                full |= is_full;
            }
        }
        match login.door {
            // The refusal can be newer than the meters. Then only the client knows the end. Once
            // that has passed, a limit that is full without a date still closes the login.
            Door::Refused(until) if self.on(Rule::Refused) => {
                let ends = until.filter(|at| known || *at > self.now);
                let ends = ends.map(|at| at.max(from));
                ends.or((full && known).then_some(from))
            }
            Door::Shut if self.on(Rule::Shut) => None,
            _ => known.then_some(from),
        }
    }

    fn takes_turns(&self, login: &Login) -> bool {
        self.back(login).is_some_and(|at| at <= self.now)
    }

    /// Whether the login takes turns for a while: more than a tenth is left after what the
    /// sessions there need, or what is left lasts until the reset.
    fn has_room(&self, login: &Login) -> bool {
        let at_work = u64::from(login.at_work) * u64::from(self.on(Rule::AtWork));
        self.takes_turns(login)
            && limits(login).all(|(limit, hour)| {
                let left = self.left(limit);
                let lasts = limit.resets_at_secs.is_some_and(|at| {
                    let need = (at_work + 1) * hour;
                    left * HOUR >= need.saturating_mul(at.saturating_sub(self.now))
                });
                left > TENTH + at_work * hour || (lasts && self.on(Rule::Lasts))
            })
    }

    fn worth(&self, login: &Login, week: &QuotaWindow) -> u64 {
        let used = if self.is_full(login, week) {
            ALL
        } else {
            ALL - self.left(week)
        };
        match login.client {
            ProviderKind::Codex if !self.on(Rule::CodexWeek) => used,
            client => comes_back(client, used, week, self.now),
        }
    }

    fn last_day(&self, login: &Login) -> bool {
        self.on(Rule::LastDay) && offer_ends(login).is_some_and(|at| at <= self.now + DAY)
    }

    /// Whether a claim is under way that can still get its answer.
    fn claim_runs(&self, login: &Login) -> bool {
        let since = login.reset.and_then(|reset| reset.claimed_at);
        since.is_some_and(|at| self.now < at.saturating_add(CLAIM_SECS) || !self.on(Rule::NoAnswer))
    }

    /// From when a claim pays: at least `share` of a week comes back, the week goes on for
    /// longer than `ahead`, and the session can go on there afterwards.
    fn claim(&self, login: &Login, share: u64, ahead: u64) -> Option<u64> {
        let (reset, week) = (login.reset?, login.week.as_ref()?);
        let (last_day, own) = (self.last_day(login), login.id == self.session.login);
        // An offer that ends would be lost otherwise.
        let (share, ahead) = if last_day {
            (share.min(SEVENTH), ahead.min(HOUR))
        } else {
            (share, ahead)
        };
        // A full five-hour limit alone never uses one up.
        let short = last_day || self.left(week) <= TENTH || !self.on(Rule::WeekShort);
        let pressed = reset.claimed_at.is_some() && !self.claim_runs(login);
        let wanted = self.session.claim_resets || !self.on(Rule::ClaimResets);
        let open = login.door != Door::Shut || !self.on(Rule::Shut);
        if !(wanted && open && short) || pressed || self.worth(login, week) < share {
            return None;
        }
        let five_too = login.client == ProviderKind::Codex && self.on(Rule::CodexFiveHours);
        let from = self.back(&Login {
            week: None,
            five_hour: login.five_hour.clone().filter(|_| !five_too),
            model: login.model.clone().filter(|_| !(own && self.session.opus)),
            door: Door::Open,
            reserve: false,
            ..login.clone()
        });
        let from = if self.on(Rule::RoomAfter) {
            from?
        } else {
            self.now
        };
        let goes_on = |at: u64| at > from.saturating_add(ahead);
        week.resets_at_secs.is_none_or(goes_on).then_some(from)
    }

    /// Whether the login has the session's model, or an equal one. What offers less comes last.
    fn equal(&self, login: &Login) -> bool {
        (self.offers)(login) == Offered::Same || !self.on(Rule::EqualFirst)
    }

    /// Whether what a login offers is enough. One whose list lacks the model comes only when no
    /// login of the session's client lists it, full or not.
    fn fits(&self, login: &Login) -> bool {
        let lists = |other: &Login| {
            other.client == self.session.client
                && other.door != Door::Shut
                && (self.offers)(other) == Offered::Same
        };
        match (self.offers)(login) {
            Offered::Same => true,
            Offered::Less(_) => {
                !self.on(Rule::Listed)
                    || login.client == self.session.client && !self.logins.iter().any(lists)
            }
            Offered::Nothing => false,
        }
    }

    /// The logins that the session may go to.
    fn others(&self) -> Vec<&'a Login> {
        let session = self.session;
        let switch = session.switch_logins || !self.on(Rule::SwitchLogins);
        let cross = session.other_clients || !self.on(Rule::OtherClients);
        let logins = self.logins.iter().filter(|login| {
            login.id != session.login
                && switch
                && (login.client == session.client || cross)
                && !(login.per_token && self.on(Rule::PerToken))
                && self.fits(login)
        });
        logins.collect()
    }

    /// [limit.other-client] Stay with this client, then return to the original
    /// conversation when possible. Compare expiry only within a client.
    fn place(&self, login: &Login) -> (bool, bool, usize) {
        (
            login.client != self.session.client,
            login.client != self.session.home && self.on(Rule::HomeFirst),
            if self.on(Rule::ClientOrder) {
                self.session.order.position(login.client)
            } else {
                0
            },
        )
    }

    /// [limit.other-client] Even a short turn on a preferred subscription
    /// precedes the next alternative. Skip the current client in the order.
    fn alternative(&self, login: &Login) -> usize {
        let session = self.session;
        if !self.on(Rule::ClientOrder)
            || login.client == session.client
            || login.client == session.home
        {
            return 0;
        }
        let at = session.order.position(login.client);
        at - usize::from(session.order.position(session.client) < at)
    }

    /// What expires first goes first. Without a date nothing expires.
    fn expires(&self, login: &Login) -> (bool, u64) {
        let limit = login.week.as_ref().or(login.five_hour.as_ref());
        let at = limit
            .and_then(|limit| limit.resets_at_secs)
            .filter(|at| *at > self.now && self.on(Rule::SoonestReset));
        (at.is_none(), at.unwrap_or(0))
    }

    fn best_move(&self, logins: impl Iterator<Item = &'a Login>) -> Option<Step> {
        logins
            .filter(|login| self.has_room(login))
            .min_by_key(|l| (self.place(l), (self.offers)(l), self.expires(l), &l.id))
            .map(|login| Step::Move(login.id.clone()))
    }

    /// The own login goes first, then a claim that is under way, then the offer that ends first.
    fn best_claim(
        &self,
        logins: impl Iterator<Item = &'a Login>,
        share: u64,
        ahead: u64,
    ) -> Option<Step> {
        let pays = |login: &Login| {
            let from = self.claim(login, share, ahead);
            from.is_some_and(|at| at <= self.now)
        };
        logins
            .filter(|login| pays(login))
            .min_by_key(|l| {
                let ends = offer_ends(l);
                let own = l.id == self.session.login;
                let runs = self.claim_runs(l) && self.on(Rule::RunningFirst);
                let place = (!self.equal(l), self.place(l));
                (!own, !runs, place, ends.is_none(), ends, &l.id)
            })
            .map(|login| Step::Claim(login.id.clone()))
    }

    fn answer(&self) -> Answer {
        let say = |line, step| Answer { line, step };
        let session = self.session;
        let own = self.logins.iter().find(|l| l.id == session.login);
        let others = self.others();
        let same_client = |login: &&'a Login| login.client == session.client;
        let siblings = || others.iter().copied().filter(same_client);
        let mine = || own.into_iter().chain(siblings());
        let all = || own.into_iter().chain(others.iter().copied());

        if let Some(own) = own {
            if self.takes_turns(own) && self.on(Rule::OwnRoom) {
                return say(1, Step::Stay);
            }
            let claimed_at = own.reset.and_then(|reset| reset.claimed_at);
            let answer = claimed_at
                .filter(|_| self.claim_runs(own) && self.on(Rule::ClaimRuns))
                .map(|at| at.saturating_add(CLAIM_SECS));
            let soon = self
                .back(own)
                .filter(|at| *at <= self.now + SOON && self.on(Rule::Soon));
            if let Some(at) = answer.or(soon) {
                return say(1, Step::Wait(Some((own.id.clone(), at))));
            }
        }
        let share = if self.on(Rule::Third) { THIRD } else { SEVENTH };
        let day = if self.on(Rule::DayAhead) { DAY } else { HOUR };
        let is_own = |login: &Login| login.id == session.login;
        let first = mine().filter(|login| {
            is_own(login) && self.on(Rule::OwnReset) || self.last_day(login) && self.equal(login)
        });
        if let Some(step) = self.best_claim(first, share, day) {
            return say(2, step);
        }
        if self.on(Rule::OtherLogin)
            && let Some(step) = self.best_move(siblings().filter(|login| self.equal(login)))
        {
            return say(3, step);
        }
        if let Some(own) = own.filter(|_| session.opus && self.on(Rule::Opus)) {
            let shared = Login {
                model: None,
                ..own.clone()
            };
            if self.takes_turns(&shared) {
                return say(3, Step::StayWithOpus);
            }
        }
        if self.on(Rule::OtherReset)
            && let Some(step) = self.best_claim(
                mine().filter(|login| is_own(login) || self.equal(login)),
                SEVENTH,
                day,
            )
        {
            return say(4, step);
        }
        // The sessions that work there share what is left.
        let share = |login: &Login| {
            let sessions = u64::from(login.at_work) * u64::from(self.on(Rule::AtWork)) + 1;
            let left = limits(login).map(|(limit, _)| self.left(limit)).min();
            left.map(|left| left / sessions)
        };
        let most = |login: &Login| Reverse(share(login).filter(|_| self.on(Rule::MostLeft)));
        const LOWER_MODEL: usize = ProviderKind::ALL.len() - 1;
        let turn = |login: &Login| match self.equal(login) {
            true => self.alternative(login),
            false => LOWER_MODEL,
        };
        for now in 0..=LOWER_MODEL {
            let line = if now == 0 { 5 } else { 6 };
            let group = || {
                let others = others.iter().copied();
                others.filter(move |login| turn(login) == now)
            };
            let next = group().filter(|login| {
                now == LOWER_MODEL || !same_client(login) && self.on(Rule::OtherClient)
            });
            if let Some(step) = self.best_move(next) {
                return say(line, step);
            }
            let little = group().filter(|l| self.takes_turns(l) && self.on(Rule::LittleLeft));
            if let Some(login) =
                little.min_by_key(|l| (self.place(l), (self.offers)(l), most(l), &l.id))
            {
                return say(6, Step::Move(login.id.clone()));
            }
        }
        let share = if self.on(Rule::FivePoints) {
            FIVE_POINTS
        } else {
            0
        };
        let hour = if self.on(Rule::HourAhead) { HOUR } else { 0 };
        if self.on(Rule::AnyReset)
            && let Some(step) = self.best_claim(all(), share, hour)
        {
            return say(7, step);
        }
        // Claude can't give back five full hours. Its free reset helps once they are over.
        let from = |login: &Login| {
            let claimed = self.claim(login, share, hour);
            [self.back(login), claimed].into_iter().flatten().min()
        };
        let first = all().filter_map(|login| Some((from(login)?, !is_own(login), &login.id)));
        let first = first.min().map(|(at, _, id)| (id.clone(), at));
        say(8, Step::Wait(first))
    }
}

#[cfg(test)]
#[path = "order_tests.rs"]
mod tests;
