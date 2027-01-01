// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Claude's free resets and the questions about free resets on both clients.
//!
//! Claude shows them only on claude.ai, so Claude needs Vapor Browser. After each pass over the
//! logins, Vapor looks after one login at a time. It claims a reset just before the login
//! reaches its limit, or before the offer ends, and reads the login again to see what came of
//! it. What Vapor can't or may not claim becomes one item in the person's queue, with the
//! address. A temporary block gets another look in 15 minutes or at the last call.

pub(crate) mod codex;
pub(crate) mod sign_in;

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use vapor_core::order::{Claims, as_good_as_full, pays};
use vapor_core::usage_outlook::{day, day_and_time};
use vapor_events::Timestamp;
use vapor_notify::{
    AnswerPath, Content, How, Need, Origin, Reason, Refs, Request, RequestAction, Urgency,
};
use vapor_proto::network::State;
use vapor_proto::{
    AccountId, AccountReadiness, AccountRecord, BasisPoints, ClaimResetResponse, ClaimResetStatus,
    PoolEvent, ProviderKind, QuotaWindow, UsageSnapshot,
};
use vapor_providers::claude_auth;
use vapor_providers::claude_reset::{
    Offer, Problem, Seats, USAGE_PAGE, Visit, needs_reading, pending_since, tried,
};
use vapor_providers::claude_usage::ClaudeUsageReport;
use vapor_providers::codex_rpc::ClaimRequester;
use vapor_providers::model_cache::client;
use vapor_providers::onboarding::duplicate_readiness;
use vapor_providers::reset_eligibility::{MeterChange, ResetScope, reset_evidence};
use vapor_store::locks::{Mutex as StdMutex, MutexGuard};

use crate::auto_claim::unattended_allowed;
use crate::claude_login::{BrowserFactory, default_browser, local_profile, settle, tell};
use crate::home::usage::Banked;
use crate::state::DaemonState;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
/// An offer usually stays for days, and each look opens tabs.
const LOOK_EVERY: u64 = 6 * HOUR;
/// After a look or a claim that something stopped.
pub(crate) const TRY_AGAIN: u64 = HOUR / 4;
/// A person's command waits a minute for the answer, of which Claude Code can take a quarter.
pub(crate) const TURN_WITHIN: Duration = Duration::from_secs(10);
const PERSON_WITHIN: Duration = Duration::from_secs(30);
const VISIT_WITHIN: Duration = Duration::from_secs(180);
/// The pauses before each reading after a claim. Claude may take a while to count it.
const READ_AFTER: [u64; 4] = [0, 20, 40, 120];

/// What the keys of a login's two items in the queue begin with. Its ID follows.
const ASK: &str = "claude-reset:";
const RESULT: &str = "claude-reset-result:";
/// Vapor's action IDs are fixed, and this one fits what an item offers to do.
pub(crate) const YES: &str = "approve";

/// What the daemon remembers about the resets, apart from the offers in
/// [`crate::home::usage::Notes`].
#[derive(Default)]
pub(crate) struct Notes {
    /// One browser page per pending sign-in warning.
    sign_ins: StdMutex<BTreeMap<AccountId, Arc<sign_in::Page>>>,
    /// One login at a time, because two claims at once could use two resets.
    turn: tokio::sync::Mutex<()>,
    /// One pass over the logins at a time.
    round: tokio::sync::Mutex<()>,
    /// The page's reader in `vapor-providers` locks it, too, and it knows only this kind.
    seats: Arc<std::sync::Mutex<Seats>>,
    logins: StdMutex<BTreeMap<AccountId, Seen>>,
    #[cfg(test)]
    stand_in: StdMutex<Option<tests::StandIn>>,
}

/// What Vapor remembers about one login.
#[derive(Debug, Clone, Copy, Default)]
struct Seen {
    codex: Option<codex::CodexReset>,
    /// When to look for offers again.
    look: u64,
    /// When a claim that something stopped may be tried again.
    claim: u64,
    /// The last press whose result this daemon checks in `confirm`.
    pressed_at: u64,
    /// The login was nearly empty at the last look.
    nearly_empty: bool,
    /// The last look succeeded and the list was empty.
    no_offers: bool,
    /// The page confirmed a reset, but the queue still says the numbers are missing.
    awaiting_week: bool,
    /// Why the last look can't tell whether there is an offer.
    unread: Option<Problem>,
}

impl Seen {
    /// A missed read with no backoff waits for the next regular pass, even at a session limit.
    fn waiting_for_page(self) -> bool {
        self.unread == Some(Problem::NotLoaded) && self.look == 0
    }

    fn blocked_end(self) -> Option<u64> {
        match self.unread {
            Some(Problem::Blocked(end)) => end,
            _ => None,
        }
    }

    /// The button may lose its date when Claude disables it, even between a look and a press.
    fn retry_page(self, problem: Problem, ends: Option<u64>, now: u64) -> (u64, Option<Problem>) {
        match problem {
            // The daemon can start before Vapor Browser. Retry on the next pass.
            Problem::NoBrowser => (0, Some(problem)),
            Problem::Blocked(at) => {
                let end = at.or(self.blocked_end().filter(|end| *end > now)).or(ends);
                (retry_at(now, end, TRY_AGAIN), Some(Problem::Blocked(end)))
            }
            Problem::OtherWords => (check_words_again(now, ends), Some(problem)),
            _ => (retry_at(now, ends, TRY_AGAIN), Some(problem)),
        }
    }
}

fn lock<T>(notes: &StdMutex<T>) -> MutexGuard<'_, T> {
    notes.lock().unwrap_or_else(|e| e.into_inner())
}

impl Notes {
    fn seen(&self, id: &AccountId) -> Seen {
        lock(&self.logins).get(id).copied().unwrap_or_default()
    }

    fn note(&self, id: &AccountId, change: impl FnOnce(&mut Seen)) {
        change(lock(&self.logins).entry(id.clone()).or_default());
    }

    /// The person may have signed in somewhere. A refresh cannot shorten
    /// the wait for a disabled or unfamiliar button.
    pub(crate) fn look_again(&self) {
        self.seats.lock().unwrap_or_else(|e| e.into_inner()).clear();
        for seen in lock(&self.logins).values_mut() {
            if !matches!(seen.unread, Some(Problem::Blocked(_) | Problem::OtherWords)) {
                (seen.look, seen.claim) = (0, 0);
            }
        }
    }
}

/// Why Vapor didn't press the button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Busy,
    OnHold,
    Off,
    NotDue,
    NoAnswer,
    CheckLater,
    Page(Problem),
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let says = match self {
            Self::Busy => "Vapor is busy with the reset of another login",
            Self::OnHold => "Vapor isn't using this login, so it leaves this to you",
            Self::Off => "Automatic claims are off, so Vapor leaves this to you",
            Self::NotDue => "This login has enough left, so Vapor keeps the reset",
            Self::NoAnswer => "Vapor couldn't read what is left on this login",
            Self::CheckLater => "Vapor will check Claude's usage page again",
            Self::Page(problem) => return write!(f, "{problem}"),
        };
        f.write_str(says)
    }
}

fn utc_offset(at: u64) -> i32 {
    vapor_os::terminal::utc_offset(at).unwrap_or(0)
}

/// Claude's week as it is now. One that is over, or that nobody has read, is unused.
fn week(usage: Option<&UsageSnapshot>, now: u64) -> QuotaWindow {
    let week = usage.and_then(|usage| usage.weekly.clone());
    let week = week.filter(|week| week.resets_at_secs.is_none_or(|at| at > now));
    week.unwrap_or(QuotaWindow {
        used: BasisPoints::ZERO,
        resets_at_secs: None,
        window_secs: 7 * DAY,
    })
}

/// Keep the comparison tied to the enrollment and organization that pressed the button.
struct Attempt {
    login: Login,
    before: Option<UsageSnapshot>,
    pressed_at: u64,
    confirmed_at: Option<u64>,
}

/// Whether to use a reset now although no session asks: just before the limit, or else before
/// the offer ends.
fn due(
    client: ProviderKind,
    week: &QuotaWindow,
    sessions: u32,
    ends: Option<u64>,
    now: u64,
    utc_offset: fn(u64) -> i32,
) -> bool {
    let last_call = ends.is_some_and(|ends| now >= last_call(ends, utc_offset));
    let pays = |claims| pays(client, week, claims, ends, sessions, now);
    pays(Claims::Unasked) || (last_call && pays(Claims::LastCall))
}

/// The last sensible time to use an offer: two hours before it ends, or 9pm before a night in
/// which the Mac may sleep.
fn last_call(ends: u64, utc_offset: fn(u64) -> i32) -> u64 {
    let at = ends.saturating_sub(2 * HOUR);
    let time = at.saturating_add_signed(utc_offset(at).into()) % DAY;
    match time / HOUR {
        0..8 => at.saturating_sub(time + 3 * HOUR),
        22.. => at.saturating_sub(time - 21 * HOUR),
        _ => at,
    }
}

/// A pause before a press must never skip the last call for that offer.
fn retry_at(now: u64, ends: Option<u64>, wait: u64) -> u64 {
    let next = now.saturating_add(wait);
    ends.map(|end| last_call(end, utc_offset))
        .filter(|at| *at > now)
        .map_or(next, |at| at.min(next))
}

fn check_words_again(now: u64, ends: Option<u64>) -> u64 {
    // If the words are still unfamiliar at the last call, leave this offer to the person.
    retry_at(
        now,
        ends,
        ends.map_or(LOOK_EVERY, |end| end.saturating_sub(now)),
    )
}

#[derive(PartialEq, Eq)]
struct Login {
    org: String,
    payer: String,
}

/// Codex can name the end of one and the same week a second later in the next reading.
fn same_end(one: Timestamp, other: Timestamp) -> bool {
    one.millis().abs_diff(other.millis()) <= 60_000
}

fn key(item: &str, id: &AccountId) -> String {
    format!("{item}{}", id.0)
}

/// What the screen calls this login, with its whole address.
pub(crate) fn name(row: &AccountRecord) -> String {
    let (client, name) = (client(row.provider).name(), row.display_name());
    let start = name.get(..client.len()).unwrap_or_default();
    if start.eq_ignore_ascii_case(client) {
        name.into()
    } else {
        format!("{client} {name}")
    }
}

/// A time that stays right while an item waits: `Mon 1pm`, or `3 Jan` from a week on.
pub(crate) fn moment(at: u64, now: u64) -> String {
    let offset = utc_offset(at);
    if at < now + 7 * DAY {
        day_and_time(at, offset)
    } else {
        day(at, offset)
    }
}

/// An item about usage. `yes` is what the person can have Vapor do.
pub(crate) fn item(
    login: Option<&AccountId>,
    title: String,
    body: String,
    yes: Option<&str>,
) -> Content {
    with_action(login, title, body, yes.map(|label| (YES, label)))
}

fn with_action(
    login: Option<&AccountId>,
    title: String,
    body: String,
    button: Option<(&str, &str)>,
) -> Content {
    let action = |id: &str, label: &str| RequestAction {
        id: id.into(),
        label: label.into(),
        surfaces: Vec::new(),
    };
    let yes = button.map(|(id, label)| action(id, label));
    Content {
        need: Need::Limit,
        origin: Origin {
            how: How::Declared,
            signal: "daemon".into(),
        },
        urgency: Urgency::Active,
        title,
        body: Some(body),
        detail: None,
        request: Some(Request {
            answer: None,
            actions: yes
                .into_iter()
                .chain([action("dismiss", "Dismiss")])
                .collect(),
            answer_path: AnswerPath::Mailbox,
            expires: None,
        }),
        group: None,
        refs: Refs {
            harness: login.map(|id| id.0.clone()),
            ..Refs::default()
        },
    }
}

/// The item for an offer that Vapor doesn't claim by itself. Its words stay the same from one
/// pass to the next.
fn ask(row: &AccountRecord, ends: Option<u64>, why: Stop, now: u64) -> Content {
    let until = ends.map_or_else(String::new, |at| format!(" until {}", moment(at, now)));
    let title = format!("{} has a free reset{until}", name(row));
    match why {
        Stop::OnHold | Stop::Off => item(
            Some(&row.id),
            format!("{title}. Claim it?"),
            format!("{why}."),
            Some("Claim it"),
        ),
        Stop::Page(Problem::SignedOut) => sign_in::warning(&row.id, title),
        Stop::Page(Problem::Blocked(_)) => item(
            Some(&row.id),
            title,
            format!("{why}. Check {USAGE_PAGE}."),
            None,
        ),
        _ => {
            let body = format!("{why}. You can claim it on {USAGE_PAGE}.");
            item(Some(&row.id), title, body, None)
        }
    }
}

/// The item for a login that is about to run out while Vapor can't read the page.
fn unsure(row: &AccountRecord, problem: Problem) -> Content {
    let title = format!("{} may have a free reset", name(row));
    if problem == Problem::SignedOut {
        return sign_in::warning(&row.id, title);
    }
    let body = format!("{problem}. Look at {USAGE_PAGE}.");
    item(Some(&row.id), title, body, None)
}

fn unverified(row: &AccountRecord) -> Content {
    let title = format!("Vapor couldn't verify the free reset of {}", name(row));
    let body = format!("Vapor won't try again. Check {USAGE_PAGE}.");
    item(Some(&row.id), title, body, None)
}

impl DaemonState {
    /// Vapor Browser, if there is a file in which to note claims. A test never opens the one of
    /// whoever runs it.
    fn reset_browser(&self) -> Option<BrowserFactory> {
        self.state_path()?;
        #[cfg(test)]
        if let Some(stand_in) = &*lock(&self.resets().stand_in) {
            return Some(Arc::clone(&stand_in.browser));
        }
        (!vapor_os::secrets::TEST_BUILD).then(default_browser)
    }

    /// Checks Claude offers after the native pass has handled Codex credits.
    pub(crate) fn look_after_resets(&self, bin: &str) {
        if self.reset_browser().is_none() {
            return;
        }
        let (state, bin) = (self.clone(), bin.to_owned());
        crate::spawn_background(async move {
            let Ok(_round) = state.resets().round.try_lock() else {
                return;
            };
            for row in state.accounts().await {
                state.look_after(&row.id, false, &bin).await;
            }
        });
    }

    /// A session has reached a limit on this login, which its meters can show minutes later.
    pub(crate) fn reset_at_limit(&self, id: &AccountId) {
        let offer = self.usage_notes().offer(id, Self::now_secs());
        if (offer.is_none() && !self.resets().seen(id).no_offers) || self.reset_browser().is_none()
        {
            return;
        }
        let (state, id) = (self.clone(), id.clone());
        crate::spawn_background(async move {
            state.look_after(&id, true, &claude_auth::bin()).await;
        });
    }

    /// Only a read before the press can take this path. If the second read also fails,
    /// leave it to the person unless we know the computer is offline.
    fn defer_page(&self, id: &AccountId, missed_before: bool) -> bool {
        if missed_before && self.network().reading().state != State::Offline {
            return false;
        }
        self.resets().note(id, |seen| {
            seen.unread = Some(Problem::NotLoaded);
            seen.look = 0;
            seen.no_offers = false;
        });
        true
    }

    /// Looks for offers when it's time to, and uses one or asks the person when it's time for
    /// that.
    async fn look_after(&self, id: &AccountId, at_limit: bool, bin: &str) {
        let notes = self.resets();
        let _turn = notes.turn.lock().await;
        if self.allow_subscriptions().is_err() {
            return;
        }
        let Some(row) = self.account(id).await.filter(|row| {
            row.provider == ProviderKind::Claude
                && crate::trail::local_enrollment(row, self.host_id())
                && row.readiness != AccountReadiness::SignedOut
                && !vapor_providers::interrupted::account_held(row)
                && !duplicate_readiness(&row.readiness)
        }) else {
            return;
        };
        let (now, seen) = (Self::now_secs(), notes.seen(id));
        let week = week(row.usage.as_ref(), now);
        let has_week = row
            .usage
            .as_ref()
            .is_some_and(|usage| usage.weekly.is_some());
        if seen.awaiting_week && has_week {
            settle(self, &key(RESULT, id));
            notes.note(id, |seen| seen.awaiting_week = false);
        }
        let nearly_empty = as_good_as_full(&week, row.active_sessions, now);
        let missed_before = seen.unread == Some(Problem::NotLoaded);
        let offline = self.network().reading().state == State::Offline;
        // A previous failure can first become relevant while the computer is offline.
        if (missed_before && offline) || (at_limit && seen.waiting_for_page()) {
            return;
        }
        // Claude can add a reset between looks. A session limit can outdate an empty list.
        if (seen.look <= now && (!at_limit || seen.unread.is_some()))
            || (at_limit && seen.no_offers)
            || (!at_limit && nearly_empty && !seen.nearly_empty && seen.unread.is_none())
        {
            if offline {
                return;
            }
            let ends = self.usage_notes().offer(id, now).and_then(|(ends, _)| ends);
            let found = self.look(&row, bin).await;
            let (look, unread) = match &found {
                Ok(offers) => match offers.first() {
                    Some(offer) if !offer.known => {
                        seen.retry_page(Problem::OtherWords, offer.ends, now)
                    }
                    Some(_) => (now + LOOK_EVERY, None),
                    None => (now + HOUR, None),
                },
                Err(Stop::Page(problem)) => {
                    self.usage_notes().leave(id);
                    if *problem == Problem::NotLoaded && self.defer_page(id, missed_before) {
                        return;
                    }
                    match problem {
                        Problem::SignedOut => (retry_at(now, ends, HOUR), Some(*problem)),
                        _ => seen.retry_page(*problem, ends, now),
                    }
                }
                Err(_) => (retry_at(now, ends, TRY_AGAIN), seen.unread),
            };
            notes.note(id, |seen| {
                (seen.look, seen.nearly_empty) = (look, nearly_empty);
                seen.no_offers = found.as_ref().is_ok_and(Vec::is_empty);
                seen.unread = unread;
            });
            if let Ok(offers) = found {
                self.show_offers(id, offers).await;
            }
        }
        let seen = notes.seen(id);
        if matches!(seen.unread, Some(Problem::Blocked(_))) {
            return self.remind_blocked(&row, now);
        }
        let Some((ends, by_vapor)) = self.usage_notes().offer(id, now) else {
            if has_week && week.used.0 < 5_000 {
                settle(self, &key(RESULT, id));
            }
            let matters = due(
                row.provider,
                &week,
                row.active_sessions,
                None,
                now,
                utc_offset,
            );
            match seen.unread.filter(|_| matters) {
                None => settle(self, &key(ASK, id)),
                Some(problem) => self.ask_once(&key(ASK, id), None, unsure(&row, problem)),
            }
            return;
        };
        let due = || {
            let sessions = row.active_sessions;
            due(row.provider, &week, sessions, ends, now, utc_offset)
        };
        if !at_limit && !due() {
            return settle(self, &key(ASK, id));
        }
        if self.has_tried(id, ends, now) {
            // A restart can leave only the note written before the press.
            let result = key(RESULT, id);
            if let Some(at) = pending_since(&self.reset_journal(), &id.0, ends)
                && at > seen.pressed_at
                && let Ok(db) = self.vapor_store()
                && let Ok(last) = db.newest_notification(&result)
                && last.is_none_or(|item| item.life.updated < Timestamp::from_secs(at))
            {
                tell(self, &result, unverified(&row));
            }
            return settle(self, &key(ASK, id));
        }
        let why = if let Some(problem) = seen.unread {
            Stop::Page(problem)
        } else if !by_vapor {
            Stop::Page(Problem::OtherWords)
        } else if let Err(why) = self.may_claim(&row) {
            why
        } else if seen.claim > now {
            return;
        } else {
            // A successful look can be followed by another failed read before the press.
            match self.claim(&row, None, bin, missed_before).await {
                Ok(())
                | Err(
                    Stop::NotDue
                    | Stop::CheckLater
                    | Stop::Page(Problem::NoOffer | Problem::Tried | Problem::Blocked(_)),
                ) => return,
                Err(why) => {
                    if !matches!(why, Stop::Page(_)) {
                        notes.note(id, |seen| seen.claim = retry_at(now, ends, TRY_AGAIN));
                    }
                    why
                }
            }
        };
        self.ask_once(&key(ASK, id), ends, ask(&row, ends, why, now));
    }

    /// The queue remembers the answer for this offer across restarts.
    fn ask_once(&self, key: &str, ends: Option<u64>, mut content: Content) {
        let expires = ends.map(Timestamp::from_secs);
        if let Some(request) = &mut content.request {
            request.expires = expires;
        }
        if let Ok(db) = self.vapor_store()
            && let Ok(Some(last)) = db.newest_notification(key)
            && last
                .life
                .resolution
                .is_some_and(|r| r.reason == Reason::Answered)
        {
            let same = match last.content.request.and_then(|r| r.expires) {
                Some(end) => expires.is_some_and(|at| same_end(end, at)),
                // As in the claim journal, allow a week to tell undated offers apart.
                None => {
                    last.content.title == content.title
                        && Self::now_secs().saturating_sub(last.life.updated.millis() / 1000)
                            < 7 * DAY
                }
            };
            if same {
                return;
            }
        }
        tell(self, key, content);
    }

    /// A disabled reset may never have appeared among the offers Vapor can claim.
    fn remind_blocked(&self, row: &AccountRecord, now: u64) {
        let id = &row.id;
        let seen = self.resets().seen(id);
        let key = key(ASK, id);
        let Some(end) = seen.blocked_end() else {
            return settle(self, &key);
        };
        if now < last_call(end, utc_offset) || now >= end || self.has_tried(id, Some(end), now) {
            return settle(self, &key);
        }
        let why = Stop::Page(Problem::Blocked(Some(end)));
        self.ask_once(&key, Some(end), ask(row, Some(end), why, now));
    }

    /// The offers on claude.ai for the account of this login.
    async fn look(&self, row: &AccountRecord, bin: &str) -> Result<Vec<Offer>, Stop> {
        let login = self.signed_in(row, bin).await.ok_or(Stop::NoAnswer)?;
        let look = |visit: &Visit<'_>| visit.look();
        let offers = self.visit(&row.id, login.org, VISIT_WITHIN, look).await;
        offers.map_err(Stop::Page)
    }

    async fn show_offers(&self, id: &AccountId, offers: Vec<Offer>) {
        let now = Self::now_secs();
        let first = offers.first();
        let by_vapor =
            first.is_some_and(|offer| offer.known && !self.has_tried(id, offer.ends, now));
        let ends: Vec<_> = offers.into_iter().map(|offer| offer.ends).collect();
        let some = !ends.is_empty();
        self.usage_notes().bank(id, Banked { ends, by_vapor });
        let changed = {
            let mut ledger = self.ledger().write().await;
            let usage = ledger.get_account(id).and_then(|row| row.usage.clone());
            let usage = usage.filter(|usage| usage.earned_reset_available != some);
            usage.and_then(|mut usage| {
                usage.earned_reset_available = some;
                ledger.update_account_usage(id, usage)
            })
        };
        if let Some(row) = changed {
            self.emit_event(PoolEvent::AccountUpdated(row));
        }
        crate::home::touch(self);
    }

    /// Claims a reset of this login for a person, or for a session's wrapper at a limit, once
    /// it has the turn.
    pub(crate) async fn claim_claude_reset(
        &self,
        row: AccountRecord,
        by: ClaimRequester,
        turn_within: Duration,
    ) -> ClaimResetResponse {
        let (state, account_id) = (self.clone(), row.id.clone());
        // A claim goes on when whoever asked for it is gone.
        let claimed = crate::spawn_background(async move {
            let turn = tokio::time::timeout(turn_within, state.resets().turn.lock());
            let _turn = turn.await.map_err(|_| Stop::Busy)?;
            let missed = state.resets().seen(&row.id).unread == Some(Problem::NotLoaded);
            state
                .claim(&row, Some(by), &claude_auth::bin(), missed)
                .await
        });
        let stop = claimed.await.unwrap_or(Err(Stop::NoAnswer)).err();
        let reason = stop.map(|why| match why {
            Stop::Page(Problem::SignedOut) => sign_in::instructions(&account_id),
            _ => format!("{why}."),
        });
        ClaimResetResponse {
            account_id,
            provider: ProviderKind::Claude,
            status: match stop {
                None => ClaimResetStatus::Submitted,
                Some(Stop::Page(Problem::NoOffer)) => ClaimResetStatus::NotOffered,
                Some(
                    Stop::NoAnswer
                    | Stop::CheckLater
                    | Stop::Page(Problem::NoBrowser | Problem::SignedOut),
                ) => ClaimResetStatus::Unavailable,
                Some(_) => ClaimResetStatus::NotClaimed,
            },
            reason,
            reason_code: None,
            claim_url: stop.map(|_| USAGE_PAGE.into()),
            source: "native:claude-browser".into(),
        }
    }

    /// Whether Vapor may use a reset of this login without the person.
    fn may_claim(&self, row: &AccountRecord) -> Result<(), Stop> {
        if !self.claims_resets() {
            Err(Stop::Off)
        } else if !unattended_allowed(row) {
            Err(Stop::OnHold)
        } else {
            Ok(())
        }
    }

    /// Uses a reset, for whoever asked for it. The caller has the turn.
    async fn claim(
        &self,
        row: &AccountRecord,
        asked: Option<ClaimRequester>,
        bin: &str,
        missed_before: bool,
    ) -> Result<(), Stop> {
        self.allow_subscriptions().map_err(|_| Stop::Off)?;
        self.reset_browser().ok_or(Stop::Page(Problem::NoBrowser))?;
        let (id, now) = (&row.id, Self::now_secs());
        let claiming = self.claiming(id);
        let enrolled = {
            let ledger = self.ledger().read().await;
            let current = ledger.get_account(id).ok_or(Stop::NoAnswer)?;
            if current.provider != row.provider
                || current.config_dir != row.config_dir
                || current.label != row.label
            {
                return Err(Stop::NoAnswer);
            }
            current.clone()
        };
        let row = &enrolled;
        if vapor_providers::interrupted::account_held(row) {
            return Err(Stop::OnHold);
        }
        let ends = self.usage_notes().offer(id, now).map(|(ends, _)| ends);
        let journal = self.reset_journal();
        let by = asked.unwrap_or(ClaimRequester::Unattended);
        let person = by == ClaimRequester::Person;
        let within = if person { PERSON_WITHIN } else { VISIT_WITHIN };
        let (login, before, verified_at) = if person && !needs_reading(&journal, &id.0) {
            let login = self.signed_in(row, bin).await.ok_or(Stop::NoAnswer)?;
            (login, row.usage.clone(), None)
        } else {
            if !person {
                self.may_claim(row)?;
                if ends.is_none() {
                    return Err(Stop::Page(Problem::NoOffer));
                }
                // A session can ask between two scheduled looks.
                let seen = self.resets().seen(id);
                if seen.waiting_for_page() || self.network().reading().state == State::Offline {
                    return Err(Stop::CheckLater);
                }
                if let Some(problem) = seen.unread.filter(|_| seen.look > now) {
                    return Err(Stop::Page(problem));
                }
            }
            // The pool's numbers can be minutes old, and a reset can't be taken back.
            let (login, report) = self.read_login(row, bin).await.ok_or(Stop::NoAnswer)?;
            let now = Self::now_secs();
            let week = report
                .snapshot
                .weekly
                .as_ref()
                .filter(|week| {
                    report.reset_meter_verified && week.resets_at_secs.is_none_or(|at| at > now)
                })
                .ok_or(Stop::NoAnswer)?;
            if !person {
                let (client, sessions, ends) = (row.provider, row.active_sessions, ends.flatten());
                // A session at its limit asks for what is worth less to others.
                let wanted =
                    asked.is_some() && pays(client, week, Claims::Asked, ends, sessions, now);
                if !wanted && !due(client, week, sessions, ends, now, utc_offset) {
                    return Err(Stop::NotDue);
                }
                // The person may have turned claims off during the usage check.
                self.may_claim(row)?;
                if self.network().reading().state == State::Offline {
                    return Err(Stop::CheckLater);
                }
            }
            let verified_at = report.snapshot.observed_at_secs;
            (login, Some(report.snapshot), Some(verified_at))
        };
        self.allow_subscriptions().map_err(|_| Stop::Off)?;
        let press = move |visit: &Visit<'_>| visit.claim(&journal, ends, by, verified_at);
        let pressed = self.visit(id, login.org.clone(), within, press).await;
        let pressed_at = Self::now_secs();
        let confirmed_at = match pressed {
            Ok(claim) => claim.confirmed.then_some(pressed_at),
            Err(problem) => {
                if problem == Problem::NoOffer {
                    self.show_offers(id, Vec::new()).await;
                    self.resets().note(id, |seen| seen.look = 0);
                } else if !person && problem != Problem::Tried {
                    self.usage_notes().leave(id);
                    if problem == Problem::NotLoaded && self.defer_page(id, missed_before) {
                        return Err(Stop::CheckLater);
                    }
                    self.resets().note(id, |seen| {
                        (seen.look, seen.unread) =
                            seen.retry_page(problem, ends.flatten(), pressed_at);
                    });
                    if matches!(problem, Problem::Blocked(_)) {
                        self.remind_blocked(row, pressed_at);
                    }
                }
                return Err(Stop::Page(problem));
            }
        };
        eprintln!(
            "vapord: pressed \"Reset for free\" on claude.ai for {}",
            id.0
        );
        self.usage_notes().spend(id);
        // The next look says what is there after this one.
        self.resets().note(id, |seen| {
            seen.look = 0;
            seen.pressed_at = pressed_at;
        });
        settle(self, &key(ASK, id));
        crate::home::touch(self);
        let (state, bin) = (self.clone(), bin.to_owned());
        let attempt = Attempt {
            login,
            before,
            pressed_at,
            confirmed_at,
        };
        crate::spawn_background(async move {
            // Sessions wait for the new numbers, which come some time after the press.
            let _claiming = claiming;
            state.confirm(&enrolled, &attempt, &bin).await;
        });
        Ok(())
    }

    /// Claude Code can still show the old week for a while after a successful press.
    async fn confirm(&self, row: &AccountRecord, attempt: &Attempt, bin: &str) {
        let result = key(RESULT, &row.id);
        let scope = if attempt.confirmed_at.is_some() {
            ResetScope::Both
        } else {
            ResetScope::Weekly
        };
        let mut evidence = None;
        let mut reading = None;
        for wait in READ_AFTER {
            // With a receipt, take the first reading but don't make sessions
            // wait for Claude Code to catch up with the page.
            if wait > 0 && attempt.confirmed_at.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(wait)).await;
            if !self.claim_current(row).await {
                return;
            }
            let Some((login, report)) = self.read_login(row, bin).await else {
                continue;
            };
            if login != attempt.login {
                return;
            }
            let after = report.snapshot;
            if !report.reset_meter_verified || after.observed_at_secs < attempt.pressed_at {
                continue;
            }
            let Some(change) = attempt
                .before
                .as_ref()
                .and_then(|before| reset_evidence(before, &after, Self::now_secs(), scope))
            else {
                continue;
            };
            evidence = Some(change);
            if change == MeterChange::Reset {
                reading = Some(after);
                break;
            }
        }
        if !self.claim_current(row).await {
            return;
        }
        if reading.is_none() {
            reading = self.read_since(&row.id, attempt, scope).await;
        }
        let missing = reading.is_none();
        let mut usage = if let Some(reading) = reading {
            reading
        } else if let Some(observed_at_secs) = attempt.confirmed_at {
            if self
                .signed_in(row, bin)
                .await
                .is_some_and(|login| login != attempt.login)
            {
                return;
            }
            // The receipt is a fresh observation for waiting sessions. Replace the
            // old full meters without inventing a percentage for the new week.
            UsageSnapshot {
                observed_at_secs,
                ..Default::default()
            }
        } else if evidence == Some(MeterChange::NoDrop) {
            let title = format!("The free reset of {} did nothing", name(row));
            let body = format!(
                "Vapor pressed \"Reset for free\", and the week isn't back. Vapor doesn't try again. \
                 Look at {USAGE_PAGE}."
            );
            return tell(self, &result, item(Some(&row.id), title, body, None));
        } else {
            return tell(self, &result, unverified(row));
        };
        usage.earned_reset_available = self
            .usage_notes()
            .offer(&row.id, Self::now_secs())
            .is_some();
        match self.finish_reset(row, Some(usage)).await {
            Ok(true) if missing => {
                let title = "The reset was claimed. Vapor couldn't read the new numbers yet.";
                let content = Content {
                    body: None,
                    ..item(Some(&row.id), title.into(), String::new(), None)
                };
                tell(self, &result, content);
                self.resets()
                    .note(&row.id, |seen| seen.awaiting_week = true);
            }
            Ok(true) => settle(self, &result),
            Ok(false) => {}
            Err(error) => eprintln!("vapord: could not save a claimed reset: {error}"),
        }
    }

    /// The numbers that the pool has read since the press, if they show the new week.
    async fn read_since(
        &self,
        id: &AccountId,
        attempt: &Attempt,
        scope: ResetScope,
    ) -> Option<UsageSnapshot> {
        let (before, after) = (attempt.before.as_ref()?, self.account(id).await?.usage?);
        let change = reset_evidence(before, &after, Self::now_secs(), scope);
        let new = after.observed_at_secs >= attempt.pressed_at;
        (new && change == Some(MeterChange::Reset)).then_some(after)
    }

    /// Does something on claude.ai as the account of this login.
    async fn visit<T: Send + 'static>(
        &self,
        id: &AccountId,
        org: String,
        within: Duration,
        visit: impl FnOnce(&Visit<'_>) -> Result<T, Problem> + Send + 'static,
    ) -> Result<T, Problem> {
        let browser = self.reset_browser().ok_or(Problem::NoBrowser)?;
        let (login, seats) = (id.0.clone(), Arc::clone(&self.resets().seats));
        let others: Vec<_> = {
            let ledger = self.ledger().read().await;
            let ids = ledger.accounts().map(|row| row.id.0.clone());
            ids.filter(|other| *other != login).collect()
        };
        let done = crate::blocking::run(move || {
            let browser = browser();
            visit(&Visit {
                browser: browser.as_ref(),
                login: &login,
                others: &others,
                org: &org,
                seats: &seats,
                now: Self::now_secs(),
                utc_offset,
                until: browser.now() + within,
            })
        });
        let stopped = Problem::Unclear("Vapor's look at claude.ai stopped");
        done.await.unwrap_or(Err(stopped))
    }

    /// An organization can have more than one login.
    async fn signed_in(&self, row: &AccountRecord, bin: &str) -> Option<Login> {
        #[cfg(test)]
        if let Some(stand_in) = &*lock(&self.resets().stand_in) {
            return Some(tests::login((stand_in.reading)().0));
        }
        let folder = local_profile(self, row).await?;
        let status = crate::trail::claude_status(bin, &folder).await?;
        Some(Login {
            org: status["orgId"].as_str()?.to_owned(),
            payer: crate::probe::payer(&status)?,
        })
    }

    /// The same with what Claude Code says about the limits. Nothing when someone signed in to
    /// another account meanwhile.
    async fn read_login(
        &self,
        row: &AccountRecord,
        bin: &str,
    ) -> Option<(Login, ClaudeUsageReport)> {
        #[cfg(test)]
        if let Some(stand_in) = &*lock(&self.resets().stand_in) {
            let (org, report) = (stand_in.reading)();
            return Some((tests::login(org), report));
        }
        let login = self.signed_in(row, bin).await?;
        let folder = row.config_dir.as_deref();
        let read = crate::probe::probe_claude_usage_native(bin, folder, Self::now_secs());
        let report = read.await.ok()?;
        (self.signed_in(row, bin).await? == login).then_some((login, report))
    }

    /// Whether the last look and the last claim left the way free for the next press.
    pub(crate) fn may_press(&self, id: &AccountId, now: u64) -> bool {
        let seen = self.resets().seen(id);
        seen.claim <= now && seen.unread.is_none()
    }

    fn has_tried(&self, id: &AccountId, ends: Option<u64>, now: u64) -> bool {
        tried(&self.reset_journal(), &id.0, ends, now)
    }

    fn reset_journal(&self) -> PathBuf {
        self.state_dir().join("claude-resets.json")
    }

    /// Another account has signed in to this login, or the login is gone.
    pub(crate) fn forget_offers(&self, id: &AccountId) {
        lock(&self.resets().logins).remove(id);
        self.usage_notes().bank(id, Banked::default());
    }

    pub(crate) fn forget_resets(&self, id: &AccountId) {
        self.forget_offers(id);
        lock(&self.resets().sign_ins).remove(id);
        settle(self, &key(codex::ASK, id));
        settle(self, &key(codex::RESULT, id));
        settle(self, &key(ASK, id));
        settle(self, &key(RESULT, id));
    }
}

/// An explicit approval lets Vapor claim the reset for the person.
pub(crate) fn answered(state: &DaemonState, key: &str, action: &str) {
    if action != YES {
        return;
    }
    if let Some(id) = key.strip_prefix(codex::ASK) {
        return codex::approve(state, AccountId(id.into()));
    }
    let Some(id) = key.strip_prefix(ASK) else {
        return;
    };
    let id = AccountId(id.into());
    let state = state.clone();
    crate::spawn_background(async move {
        let Some(row) = state.account(&id).await else {
            return;
        };
        let person = ClaimRequester::Person;
        let answer = state.claim_claude_reset(row.clone(), person, 2 * VISIT_WITHIN);
        let answer = answer.await;
        crate::events_v2::record_reset_claimed_by_person(&state, &answer);
        if let Some(why) = answer.reason {
            let title = format!("Vapor couldn't claim the free reset of {}", name(&row));
            let body = format!("{why} You can claim it on {USAGE_PAGE}.");
            tell(
                &state,
                &self::key(RESULT, &id),
                item(Some(&id), title, body, None),
            );
        }
    });
}

#[cfg(test)]
mod tests;
