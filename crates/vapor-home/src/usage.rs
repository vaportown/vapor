// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What is left of every login, in the order in which Vapor uses them.
//!
//! The heading gives each client’s remaining quota and the forecast when it fits
//! (`usage/head.rs`). A login has one row (`usage/rows.rs`). Empty logins of a client that
//! stand next to each other share one, and Enter shows each of them. On a login, Enter shows
//! what can be done with it. What gets the login going again comes first.
//!
//! The curve of all logins together stands above the rows, or beside them, with the forecast in
//! words. In a low pane it takes the rows of the logins that matter least, until someone opens
//! the list. Then every login comes first.
//!
//! The last row adds a login and opens the settings, which take the place of the logins.

#[cfg(feature = "desktop")]
mod desktop;
#[cfg(feature = "desktop")]
pub use desktop::{Recovery, RecoveryKey, RecoveryMenu};
mod head;
mod rows;

use crate::controls::{ChoiceRows, pill_rows};
use crate::cursor::{Field, Typed};
use crate::curve;
use crate::defaults;
use crate::fit::{self, Token};
use crate::forecast::{self, Lasts, until, when};
use crate::layout::is_blank;
use crate::picker::{self, Hit};
use crate::run::Event;
use crate::settings::{self, Chosen, Item, List};
use crate::tiles;
use crate::view::{
    CellWidth, Code, Cx, Did, Foot, From, Head, Join, Key, Line, Part, Piece, Tap, Then, Tone,
    Which, age, flow,
};
use std::sync::{Arc, OnceLock, mpsc::Sender};
use vapor_core::usage_outlook::{ENOUGH, LATE, series};
use vapor_proto::home::{
    Change, Changed, Client, FIVE_HOURS, Files, Home, HomeReply, HomeRequest, Login, LoginAct,
    LoginState, Outlook, Refusal, Secs, Session, SessionState, TokenRate, Trend, Window,
};
use vapor_proto::pool_governor::LimitException;
use vapor_proto::settings::{Setting, Settings};
use vapor_proto::{
    BasisPoints, ExclusiveSlotState, HarnessQuotaHistory, QuotaMarkKind, QuotaWindowName,
};

pub(crate) const COMPACT: &str = "compact-usage";
/// Cells for a trend, a five-cell value, and the unit.
const RATE_WIDTH: u16 = 15;
/// The same in a row that has to have a curve as well, with the gap between them.
const BRIEF: u16 = 13;
/// Minimum width for the chart and its labels beside rates.
const CHART: u16 = 12;
const INTERVALS: [&str; 3] = ["hr", "day", "wk"];

/// From this width on, the curve of all logins stands beside their rows. These keep this many
/// cells then, with a few empty ones after them. The rest has room for the forecast in words.
const WIDE: u16 = TABLE + GAP + WORDS;
const TABLE: u16 = 48;
const GAP: u16 = 3;
/// From this width on, the columns have names.
const NAMED: u16 = 27;
/// Rows of the curve above the logins, at least and at most.
const CURVE: (usize, usize) = (2, 6);
/// Beside the logins it has this many before the token rates get any, and more in a long list.
const BESIDE: (usize, usize) = (4, 10);
/// Cells for the forecast in words at the right of that curve, from this width on.
const WORDS: u16 = 19;
const SPLIT: u16 = 44;
/// Cells before the words of a fact.
const LABEL: usize = 12;
const SEPARATE: &str = "Keep separate";
const HOUR: Secs = 3_600;
const DAY: Secs = 24 * HOUR;
const WEEK: Secs = 7 * DAY;

#[derive(Debug, Default)]
pub struct Usage {
    /// The row with the highlight, and where it was, in case the login goes away.
    at: Row,
    index: usize,
    /// What that row shows under it.
    step: Option<Step>,
    /// Each empty login of this client has a row of its own for now.
    spread: Option<Client>,
    /// The list has the whole screen, because a small one has no room for more.
    whole: bool,
    /// It had that before the login in it was opened, so Esc goes back to the whole list.
    listed: bool,
    /// The highlighted pill of that row. Without one it is the first.
    on: Option<Act>,
    /// The highlighted item of the settings. Without one it is the first.
    item: &'static str,
    new_sessions: Option<defaults::Menu>,
    /// What the daemon saved since it sent these settings. Its next state comes a moment later,
    /// because the screen stands still while somebody presses keys.
    saved: Option<(Settings, Chosen)>,
    /// What the daemon hasn't answered yet.
    waits: Vec<HomeRequest>,
    history: Option<History>,
}

#[derive(Debug)]
struct Month {
    line: String,
    exceptions: Vec<LimitException>,
}

impl Month {
    fn from_history(history: HarnessQuotaHistory) -> Option<Self> {
        let limits = history.session_limits?;
        let mut line = limits.line(30);
        // Weight each login week once. A model can reset separately within that week.
        let period = history.since_secs..=history.generated_at_secs;
        let (mut total, mut weeks) = (0_u64, 0_u64);
        for mark in history.marks {
            if mark.kind == QuotaMarkKind::Reset
                && mark.window == Some(QuotaWindowName::Weekly)
                && mark.group.is_none()
                && period.contains(&mark.observed_at_secs)
                && let Some(used) = mark.used_before.filter(|used| *used <= BasisPoints::FULL)
            {
                total += u64::from(used.0);
                weeks += 1;
            }
        }
        if weeks > 0 {
            let percent = (total + 50 * weeks) / (100 * weeks);
            line.push_str(&format!(". Weeks ended {percent}% used"));
        }
        Some(Self {
            line,
            exceptions: limits.exceptions,
        })
    }
}

#[derive(Debug)]
struct History {
    read: fn() -> Option<HarnessQuotaHistory>,
    wake: Sender<Event>,
    answer: Option<Arc<OnceLock<Option<Month>>>>,
}

impl History {
    fn refresh(&mut self) {
        if self
            .answer
            .as_ref()
            .is_some_and(|answer| answer.get().is_none())
        {
            return;
        }
        let answer = Arc::new(OnceLock::new());
        self.answer = Some(answer.clone());
        let (read, wake) = (self.read, self.wake.clone());
        std::thread::spawn(move || {
            let _ = answer.set(read().and_then(Month::from_history));
            let _ = wake.send(Event::Learned);
        });
    }

    fn month(&self) -> Option<&Month> {
        self.answer.as_ref()?.get()?.as_ref()
    }
}

/// A row that can have the highlight.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Row {
    Login(String),
    /// Adds a login, and opens the settings.
    #[default]
    Last,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// What can be done with the login.
    Menu,
    Claim,
    Share,
    Separate,
    /// The daemon's words when sessions still use the login.
    Remove(Option<String>),
    /// The clients that a login can be added for.
    Add,
    /// What Vapor does by itself.
    Settings,
}

/// What a pill does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Act {
    Show(Step),
    Do(LoginAct),
    Add(Client),
    /// The next session runs on this login.
    Start,
    /// Leaves a question, with these words.
    Leave(&'static str),
}

impl Act {
    /// A changed sign-in can put another action under the pointer before a tap arrives.
    fn tap_key(&self, index: usize) -> String {
        match self {
            Self::Do(LoginAct::SignInPrivately) => "private".into(),
            Self::Do(LoginAct::MakeActive) => "active".into(),
            Self::Do(LoginAct::SetDefault) => "default".into(),
            Self::Do(LoginAct::SignIn) => "sign-in".into(),
            _ => index.to_string(),
        }
    }
}

// ---- What a login says ----

/// The same name as in the queue.
pub fn name(login: &Login, all: &[Login]) -> String {
    let others = all
        .iter()
        .filter(|other| other.id != login.id && other.client == login.client)
        .map(|other| other.name.as_str());
    vapor_core::usage_outlook::login_name(login.client, &login.name, others)
}

/// The whole address. A login without one has a name.
fn address(login: &Login) -> String {
    match login.name.contains('@') {
        true => login.name.clone(),
        false => name(login, &[]),
    }
}

/// The limit for the week, or for the month if that is what the plan has.
fn week(login: &Login) -> Option<&Window> {
    let mut windows = login.windows.iter();
    windows.find(|window| {
        window.only.is_none() && window.families.is_empty() && !window.is_five_hours()
    })
}

fn five_hours(login: &Login) -> Option<&Window> {
    login
        .windows
        .iter()
        .find(|w| w.families.is_empty() && w.name == FIVE_HOURS)
}

/// The limit in the login's row. Without a week it is the one for five hours.
fn limit(login: &Login) -> Option<&Window> {
    week(login).or_else(|| five_hours(login))
}

/// When that limit starts over. Where the five hours are empty as well, work goes on after the
/// later one of the two.
fn back(login: &Login) -> Option<Secs> {
    let limit = limit(login)?;
    let five = five_hours(login).filter(|five| five.left == 0 && limit.left == 0);
    let also = five.and_then(|five| five.resets).unwrap_or(0);
    limit.resets.map(|at| at.max(also))
}

/// The five-hour limit, when only that keeps the login from work.
pub(crate) fn short_limit(login: &Login) -> Option<&Window> {
    let more = week(login).is_none_or(|week| week.left > 0);
    five_hours(login).filter(|five| five.left == 0 && more && login.state == LoginState::Empty)
}

/// A session reached a limit that neither the week nor the five hours show. Then nobody knows
/// when it ends.
pub(crate) fn unread_limit(login: &Login) -> bool {
    let more = week(login).is_none_or(|week| week.left > 0);
    login.state == LoginState::Empty && more && short_limit(login).is_none()
}

/// Vapor can use the login, or keeps it for missions.
const fn is_usable(login: &Login) -> bool {
    matches!(login.state, LoginState::Ready | LoginState::Kept)
}

/// The age of a reading that a newer one should have replaced. Nothing changes on a login that
/// nothing can use.
pub(crate) fn late(login: &Login, now: Secs) -> Option<String> {
    let old = |read: &Secs| now.saturating_sub(*read) > LATE;
    let used = is_usable(login) || login.state == LoginState::Empty;
    let read = login.read.filter(old).filter(|_| used)?;
    Some(age(now, read))
}

/// Tenths of a percent in an hour. Nobody plans with more digits than this.
pub(crate) fn rate(tenths: u32) -> String {
    match tenths {
        0 => "none".into(),
        1..10 => "<1%/h".into(),
        _ => format!("{}%/h", (u64::from(tenths) + 5) / 10),
    }
}

/// A free reset: one that waits for the person, or the last week of one that Vapor claims. Its
/// last day has to be in view, also on a phone.
fn offer(login: &Login, width: usize, cx: &Cx) -> Option<String> {
    if login.claims_itself {
        let ends = login.claim_by.filter(|at| *at < cx.now + WEEK)?;
        return Some(format!("Free reset {}", until(ends, cx.now, cx.utc_offset)));
    }
    let by = login.claim_by.map(|at| {
        let when = when(at, cx.now, cx.utc_offset);
        let within = when
            .strip_prefix("in ")
            .map(|time| format!("within {time}"));
        within.unwrap_or_else(|| format!("by {when}"))
    });
    (login.to_claim > 0).then(|| match by {
        Some(by) => {
            let long = format!("Free reset, use it {by}");
            if long.width() <= width {
                long
            } else {
                format!("Free reset {by}")
            }
        }
        None => "Free reset on offer".into(),
    })
}

/// What is left, and what stops the login. One fact stands alone, and several are sentences.
fn summary(login: &Login, all: &[Login], cx: &Cx) -> String {
    let when = |at| when(at, cx.now, cx.utc_offset);
    let until = |at| format!(" {}", until(at, cx.now, cx.utc_offset));
    let (limit, week) = (limit(login), week(login));
    let late = late(login, cx.now);
    let left = limit.map(|limit| {
        let ago = late.as_ref().map(|age| format!(" {age} ago"));
        let resets = match limit.resets {
            Some(at) => format!(", resets {}", when(at)),
            None if limit.left == 100 && week.is_some() => {
                ", and the week starts at its first use".into()
            }
            None => String::new(),
        };
        format!("{}% left{}{resets}", limit.left, ago.unwrap_or_default())
    });
    let expires = || {
        let limit = limit.filter(|limit| limit.left > 0)?;
        Some(format!("{}% expires {}", limit.left, when(limit.resets?)))
    };
    let says = match &login.state {
        LoginState::Ready => {
            let outlook = limit.map(|window| forecast::limit(login, window, cx.now).lasts);
            let forecast = match outlook {
                Some(lasts @ Lasts::Until(at)) if at > cx.now => {
                    lasts.word(cx.now).map(|time| format!("Empty in {time}"))
                }
                Some(Lasts::PastReset) if limit.is_some_and(|window| window.resets.is_some()) => {
                    Some("Should last until reset".into())
                }
                _ => None,
            };
            [left, forecast]
        }
        LoginState::Kept => {
            let last = "Missions keep the last 10%, and a session uses it only after you press \
                        Enter in it";
            [left, Some(last.into())]
        }
        LoginState::Empty => {
            let rest = week.map(|week| format!("{}% of the week is left", week.left));
            match short_limit(login) {
                Some(five) => {
                    let end = five.resets.map(until).unwrap_or_default();
                    [Some(format!("At its 5-hour limit{end}")), rest]
                }
                None if unread_limit(login) => [Some("A session reached a limit".into()), rest],
                None => {
                    let end = back(login).map(until);
                    let read = late.as_ref().map(|age| format!("Read {age} ago"));
                    [Some(format!("Empty{}", end.unwrap_or_default())), read]
                }
            }
        }
        LoginState::SignedOut => [Some("Signed out".into()), expires()],
        LoginState::OnHold { until: end, reason } => {
            // [usage.login] The meter can be full while Vapor skips the login.
            let end = end.map_or_else(|| " until you choose Resume".into(), until);
            let mut why =
                format!("Vapor skips this login for new sessions and automatic switches{end}");
            let reason = reason.trim().trim_end_matches('.');
            if !reason.is_empty() {
                why.push_str(&format!(". The reason was “{reason}”"));
            }
            [Some(why), left]
        }
        LoginState::Parked => {
            let why = match login.antigravity.and_then(|agy| agy.slot) {
                Some(ExclusiveSlotState::Switching) => "Changing the shared sign-in".into(),
                Some(ExclusiveSlotState::Parked) => {
                    let mut active = all.iter().filter(|other| {
                        other.antigravity.and_then(|agy| agy.slot)
                            == Some(ExclusiveSlotState::Active)
                            && (is_usable(other) || other.state == LoginState::Empty)
                    });
                    let who = match (active.next(), active.next()) {
                        (Some(other), None) => format!("{} uses", address(other)),
                        _ => "Waiting for".into(),
                    };
                    format!(
                        "{who} the shared sign-in. Sign in privately to use both logins at once"
                    )
                }
                _ => "Waiting for the shared sign-in".into(),
            };
            [left, Some(why)]
        }
        LoginState::Unknown if login.trouble.is_some() => [None, None],
        LoginState::Unknown => [Some("Vapor hasn't read it yet".into()), None],
    };
    // As long as a reading is new, a later one that failed changes nothing.
    let matters = late.is_some() || login.state == LoginState::Unknown;
    let why = login.trouble.clone().filter(|_| matters);
    let says: Vec<_> = says.into_iter().chain([why]).flatten().collect();
    match says.len() {
        ..=1 => says.concat(),
        _ => says.join(". ") + ".",
    }
}

/// Show the number of open sessions when it differs from the number of working agents.
fn details(login: &Login, home: &Home, cx: &Cx, width: usize) -> Vec<Line> {
    let count = rows::count_label(login);
    let mut used = count.width();
    let mut lines = vec![Line::new("", vec![count])];
    let sessions = login
        .agents
        .filter(|n| *n != login.sessions)
        .map(|_| match login.sessions {
            1 => "1 open session".to_owned(),
            n => format!("{n} open sessions"),
        });
    let speed = login.speed.filter(|_| late(login, cx.now).is_none());
    let (recent, usual) = match (speed, login.usual_speed) {
        (None, _) => (None, None),
        (Some(0), None) => (Some("No usage in 3h".into()), None),
        (Some(0), Some(0)) => (Some("No usage in 2 days".into()), None),
        (Some(recent), usual) => (
            Some(format!("{} over 3h", rate(recent))),
            usual.map(|n| format!("{} over 2 days", rate(n))),
        ),
    };
    for value in [sessions, recent, usual].into_iter().flatten() {
        if used + 3 + value.width() <= width {
            let row = lines.last_mut().unwrap();
            used += 3 + value.width();
            row.left.push(Piece::new(Tone::Dim, " · "));
            row.left.push(Piece::new(Tone::Quiet, value));
        } else {
            used = value.width();
            lines.extend(words(Tone::Quiet, &value, width));
        }
    }
    if let Some(agy) = login.antigravity {
        let sign_in = match agy.slot {
            None => Some("Private sign-in"),
            Some(ExclusiveSlotState::Active) => Some("Shared sign-in"),
            _ => None,
        };
        for label in [sign_in, agy.default.then_some("Antigravity default")]
            .into_iter()
            .flatten()
        {
            lines.extend(words(Tone::Quiet, label, width));
        }
    }
    lines.extend(words(
        Tone::Text,
        &summary(login, &home.usage.logins, cx),
        width,
    ));
    lines
}

fn files(login: &Login) -> Option<Files> {
    login.uses.as_ref().map(|uses| uses.files)
}

/// The login whose instructions and tools the others can share, or its folder.
fn first(login: &Login, home: &Home) -> Option<String> {
    let first = login.uses.as_ref()?.first.as_ref()?;
    let all = &home.usage.logins;
    let its = all.iter().find(|other| other.id == *first);
    Some(its.map_or_else(|| first.clone(), |its| name(its, all)))
}

/// The names of the logins that share what this one has.
fn sharers(login: &Login, home: &Home) -> Vec<String> {
    let all = &home.usage.logins;
    let shares = |other: &&Login| {
        let uses = other.uses.as_ref();
        uses.is_some_and(|u| u.files == Files::Shared && u.first.as_ref() == Some(&login.id))
    };
    let sharers = all.iter().filter(shares);
    sharers.map(|sharer| name(sharer, all)).collect()
}

/// Whose instructions and tools a session on this login has.
fn uses(login: &Login, home: &Home) -> Option<String> {
    let uses = login.uses.as_ref()?;
    let mut says = match first(login, home).filter(|_| uses.files == Files::Shared) {
        Some(first) => format!("the instructions and tools of {first}"),
        None => "its own instructions and tools".into(),
    };
    if uses.waits {
        says.push_str(" once no session runs here");
    }
    if uses.files == Files::Separate {
        says.push_str(". Shared guidance is off. No session moves here or away.");
    }
    Some(says)
}

/// What a login that was added in the last day shares, with the one thing to press.
fn shares(login: &Login, room: usize, cx: &Cx) -> Vec<Line> {
    let added = |change: &Change| change.what == Changed::Added && cx.now < change.at + DAY;
    let has_first = login.uses.as_ref().is_some_and(|uses| uses.first.is_some());
    let shares = has_first && files(login) == Some(Files::Shared);
    if !shares || !login.changed.as_ref().is_some_and(added) {
        return Vec::new();
    }
    let (long, short) = ("Uses your instructions and tools", "Uses your instructions");
    let tap = format!("separate {}", login.id);
    let pill = Piece::tap(Tone::Text, format!(" {SEPARATE} "), tap);
    let arrow = Piece::new(Tone::Dim, "↳ ");
    let used = arrow.width() + 1 + pill.width();
    let fits = |says: &&str| says.width() + used <= room;
    match [long, short].into_iter().find(fits) {
        Some(says) => {
            let says = Piece::new(Tone::Dim, format!("{says} "));
            vec![Line::new("", vec![arrow, says, pill])]
        }
        None => {
            let says = Line::new("", vec![arrow, Piece::new(Tone::Dim, short)]);
            let thumbs = cx.narrow() && cx.room.is_none();
            let mut lines = vec![says];
            lines.extend(pill_rows(vec![pill], room + 2, thumbs));
            lines
        }
    }
}

/// The words that a step asks with.
fn question(step: &Step, login: &Login, home: &Home) -> String {
    match step {
        Step::Menu | Step::Add | Step::Settings => String::new(),
        Step::Share => {
            let mut question = match first(login, home) {
                Some(first) => format!(
                    "Use the instructions and tools of {first}? Vapor saves {}’s files in before-sharing.",
                    name(login, &home.usage.logins)
                ),
                None => return "Allow shared guidance and automatic switches here?".into(),
            };
            if files(login) == Some(Files::Separate) {
                question.push_str(" Shared guidance and automatic switches resume.");
            }
            question
        }
        Step::Separate => {
            let then = match sharers(login, home).as_slice() {
                _ if files(login) == Some(Files::Shared) => {
                    " It gets its own instructions and tools back.".to_owned()
                }
                [] => String::new(),
                [one] => format!(" {one} gets its own instructions and tools back."),
                more => {
                    let more = series(more);
                    format!(" {more} get their own instructions and tools back.")
                }
            };
            format!(
                "Keep {} separate? Shared guidance and automatic switches stop here.{then}",
                name(login, &home.usage.logins)
            )
        }
        Step::Claim => {
            let lost = week(login).map(|week| week.left).filter(|left| *left > 0);
            let lost = lost.map(|left| format!(", and the {left}% that is left is gone"));
            let lost = lost.unwrap_or_default();
            format!("Claim a reset? The week goes back to 100%{lost}.")
        }
        Step::Remove(None) => {
            let who = address(login);
            format!("Remove {who}? Its sign-in and settings folder stay on this machine.")
        }
        Step::Remove(Some(why)) => why.clone(),
    }
}

/// What else there is to know. A curve says all about the five hours.
fn facts(login: &Login, home: &Home, has_curve: bool, width: usize, cx: &Cx) -> Vec<Line> {
    let when = |at| when(at, cx.now, cx.utc_offset);
    let ago = |at| match age(cx.now, at).as_str() {
        "now" => "a moment ago".to_owned(),
        age => format!("{age} ago"),
    };
    let mut facts: Vec<(&str, String, Tone)> = Vec::new();
    if login.by_name {
        let says = "each token can cost money, because this login shows no limits. No session \
                    starts or moves here by itself.";
        facts.push(("Cost", says.into(), Tone::Text));
    }
    let others = login.windows.iter().skip(limit(login).is_some().into());
    for window in others
        .filter(|window| !(has_curve && window.families.is_empty() && window.name == FIVE_HOURS))
    {
        let resets = window.resets.map(|at| format!(", resets {}", when(at)));
        let left = match window.left {
            0 => "empty".into(),
            left => format!("{left}% left"),
        };
        facts.push((
            window.name.as_str(),
            left + &resets.unwrap_or_default(),
            Tone::Text,
        ));
        if !window.families.is_empty()
            && !window.is_five_hours()
            && let Some(recent) = window.speed
            && late(login, cx.now).is_none()
            && (recent > 0 || window.usual_speed.is_some_and(|u| u > 0))
        {
            let says = match (recent, window.usual_speed) {
                (_, None) => format!("{} over 3h", rate(recent)),
                (_, Some(usual)) => {
                    let (recent, usual) = (rate(recent), rate(usual));
                    format!("{recent} over 3h, {usual} over 2 days")
                }
            };
            facts.push(("Claude rate", says, Tone::Quiet));
        }
    }
    if login.to_claim > 0 {
        let first = match login.to_claim {
            1 => "",
            _ => ", the first one",
        };
        let by = login.claim_by;
        let by = by.map(|at| format!("{first} {}", until(at, cx.now, cx.utc_offset)));
        let itself = match login.claims_itself {
            true => ". Vapor claims it when this login is empty.",
            false => "",
        };
        let says = format!("{}{}{itself}", login.to_claim, by.unwrap_or_default());
        facts.push(("Free reset", says, Tone::Text));
    }
    let read = login.read.map_or_else(|| "not yet".into(), ago);
    let why = login.trouble.as_ref().map(|why| format!(". {why}."));
    let tone = if why.is_some() { Tone::Text } else { Tone::Dim };
    facts.push(("Read", read + &why.unwrap_or_default(), tone));
    if let Some(at) = login.sign_in_expires {
        facts.push(("Sign-in", format!("expires {}", when(at)), Tone::Text));
    }
    if let Some(says) = uses(login, home) {
        facts.push(("Uses", says, Tone::Text));
    }
    if let Some(change) = &login.changed {
        let what = match change.what {
            Changed::Added => "Added",
            Changed::Held => "Paused",
            Changed::Resumed => "Resumed",
            Changed::SignedIn => "Signed in",
        };
        let by = match &change.by {
            None => "you".into(),
            Some(id) => match home.session(id) {
                Some(session) => format!("the session {}", session.title),
                None => "a session".into(),
            },
        };
        facts.push((what, format!("{}, by {by}", ago(change.at)), Tone::Dim));
    }
    let rows = facts.into_iter().flat_map(|(label, says, tone)| {
        let rows = phrases(&says, width.saturating_sub(LABEL)).into_iter();
        let labels = std::iter::once(label.to_owned()).chain(std::iter::repeat(String::new()));
        labels.zip(rows).map(move |(label, (row, join))| {
            let label = Piece::new(Tone::Dim, format!("{label:<LABEL$}"));
            let row = Line::new("", vec![label, Piece::new(tone, row)]);
            row.joined(join).labelled(1)
        })
    });
    rows.collect()
}

/// The sessions that run on this login, in rows like those of their own list.
fn sessions(login: &Login, home: &Home, width: u16, cx: &Cx) -> Vec<Line> {
    let on_it = |session: &&Session| {
        session.login.as_ref() == Some(&login.id) && session.state != SessionState::Closed
    };
    let sessions: Vec<_> = home.sessions.iter().filter(on_it).collect();
    let row = |session: &&Session| {
        let sign = Token::of(tiles::sign(session, home)).cells(1);
        let title = Token::title(Tone::Text, &*session.title, 24);
        let age = Token::new(Tone::Dim, age(cx.now, session.updated));
        let mut right = Vec::new();
        if cx.pictures {
            right.push(tiles::client_mark(session.client).or(5, ""));
        }
        right.extend([tiles::model_word(session, home), age.cells(4).ends()]);
        (vec![sign, title], right)
    };
    let rows: Vec<_> = sessions.iter().map(row).collect();
    let rows = fit::table(rows, width).into_iter().zip(sessions);
    let rows = rows.map(|(line, session)| Line {
        tap: Some(Tap(format!("open {}", session.id))),
        ..line
    });
    rows.collect()
}

/// Both limits of a login with their curves, what else there is to know, and its sessions.
fn more(login: &Login, home: &Home, cx: &Cx) -> Vec<Line> {
    let width = usize::from(cx.width);
    let mut lines = Vec::new();
    // A lower preview has lower curves, and less space between them.
    let (rows, gap) = if cx.rows >= 40 {
        ((9, 6), 2)
    } else {
        ((5, 3), 1)
    };
    let day = curve::day(login, rows.1, cx);
    let has_day = !day.is_empty() && five_hours(login).is_some();
    let curves = [
        (week(login), curve::week(login, rows.0, cx)),
        (five_hours(login), day),
    ];
    let blank = |rows| std::iter::repeat_with(Line::blank).take(rows);
    let mut space = 1;
    for (window, curve) in curves {
        let Some(window) = window.filter(|_| !curve.is_empty()) else {
            continue;
        };
        lines.extend(blank(space));
        let name = Piece::new(Tone::Text, window.name.as_str());
        let left = Piece::new(Tone::Text, format!("{}%", window.left));
        lines.push(Line::new("", vec![name]).right(vec![left]));
        lines.extend(curve);
        space = gap;
    }
    lines.extend(blank(space));
    lines.extend(facts(login, home, has_day, width, cx));
    let sessions = sessions(login, home, cx.width, cx);
    if !sessions.is_empty() {
        lines.push(Line::blank());
        lines.extend(sessions);
    }
    lines
}

// ---- What can be done ----

/// What can be done with a login. What gets it going again comes first.
fn menu(login: &Login, now: Secs) -> Vec<Act> {
    #[cfg(feature = "desktop")]
    if let Some(actions) = projected_menu(login, now) {
        return actions;
    }
    source_menu(login, now)
}

#[cfg(feature = "desktop")]
fn projected_menu(login: &Login, now: Secs) -> Option<Vec<Act>> {
    use vapor_core::presentation::{LoginOption, login_menu};
    Some(
        login_menu(login, late(login, now).is_some())?
            .map(|choice| match choice {
                LoginOption::Read => Act::Do(LoginAct::ReadAgain),
                LoginOption::Private => Act::Do(LoginAct::SignInPrivately),
                LoginOption::SignIn => Act::Do(LoginAct::SignIn),
                LoginOption::Resume => Act::Do(LoginAct::Resume),
                LoginOption::Activate => Act::Do(LoginAct::MakeActive),
                LoginOption::ReviewReset => Act::Show(Step::Claim),
                LoginOption::Start => Act::Start,
                LoginOption::SetDefault => Act::Do(LoginAct::SetDefault),
                LoginOption::ReviewSeparation => Act::Show(Step::Separate),
                LoginOption::ReviewSharing => Act::Show(Step::Share),
                LoginOption::ReviewRemoval => Act::Show(Step::Remove(None)),
            })
            .collect(),
    )
}

fn source_menu(login: &Login, now: Secs) -> Vec<Act> {
    let signed_out = login.state == LoginState::SignedOut;
    let slot = login.antigravity.and_then(|agy| agy.slot);
    let parked = slot == Some(ExclusiveSlotState::Parked)
        && matches!(login.state, LoginState::Parked | LoginState::SignedOut);
    let default = login.antigravity.is_some_and(|agy| !agy.default)
        && slot.is_none_or(|slot| slot == ExclusiveSlotState::Active)
        && (login.state == LoginState::Ready
            || login.state == LoginState::Unknown && login.trouble.is_none());
    let unsure = login.state == LoginState::Unknown || late(login, now).is_some();
    let files = files(login);
    let separate = files == Some(Files::Separate);
    let has_first = login.uses.as_ref().is_some_and(|uses| uses.first.is_some());
    let first = match login.state {
        _ if slot == Some(ExclusiveSlotState::Switching) => Act::Do(LoginAct::ReadAgain),
        _ if parked => Act::Do(LoginAct::SignInPrivately),
        LoginState::SignedOut => Act::Do(LoginAct::SignIn),
        LoginState::OnHold { .. } => Act::Do(LoginAct::Resume),
        LoginState::Parked if login.antigravity.is_none() => Act::Do(LoginAct::MakeActive),
        LoginState::Empty if login.to_claim > 0 => Act::Show(Step::Claim),
        _ if login.by_name => Act::Start,
        _ if unsure || login.trouble.is_some() => Act::Do(LoginAct::ReadAgain),
        LoginState::Ready if separate => Act::Start,
        _ => Act::Do(LoginAct::ReadAgain),
    };
    let rest = [
        (parked, Act::Do(LoginAct::MakeActive)),
        (default, Act::Do(LoginAct::SetDefault)),
        // Vapor starts none here by itself.
        (
            login.by_name || separate && login.state == LoginState::Ready,
            Act::Start,
        ),
        (true, Act::Do(LoginAct::ReadAgain)),
        (login.to_claim > 0 && !signed_out, Act::Show(Step::Claim)),
        (login.sign_in_expires.is_some(), Act::Do(LoginAct::SignIn)),
        (files.is_some() && !separate, Act::Show(Step::Separate)),
        (
            separate || files == Some(Files::Own) && has_first,
            Act::Show(Step::Share),
        ),
        (true, Act::Show(Step::Remove(None))),
    ];
    let mut menu = Vec::with_capacity(1 + rest.len());
    menu.push(first);
    for (may, act) in rest {
        if may && act != menu[0] {
            menu.push(act);
        }
    }
    menu
}

/// The text in rows that end at a comma, so a number stays beside what it says. Where that
/// takes more rows, it breaks at any space.
fn phrases(text: &str, width: usize) -> Vec<(String, Join)> {
    let rows = flow(text, width, 0);
    let mut parts: Vec<String> = Vec::new();
    for part in text.split_inclusive(", ") {
        match parts.last_mut() {
            Some(row) if row.width() + part.trim_end().width() <= width => row.push_str(part),
            _ => parts.push(part.into()),
        }
    }
    let parts = parts.iter().enumerate();
    let parts: Vec<_> = parts
        .map(|(n, row)| (row.trim_end().to_owned(), Join::nth(n)))
        .collect();
    let fits = parts.iter().all(|(row, _)| row.width() <= width);
    if fits && parts.len() == rows.len() && !text.contains('\n') {
        parts
    } else {
        rows
    }
}

/// Text in rows of their own.
fn words(tone: Tone, text: &str, width: usize) -> Vec<Line> {
    let rows = phrases(text, width).into_iter();
    let rows = rows.filter(|_| !text.is_empty());
    rows.map(|(row, join)| Line::new("", vec![Piece::new(tone, row)]).joined(join))
        .collect()
}

// ---- The list ----

/// The forecast for all logins, in rows of this many cells. What happens first comes first, and
/// a part that needs more than these rows goes as a whole. Nothing, when the heading says it or
/// there is no curve that these words explain.
fn dates(home: &Home, (cells, most): (u16, usize), cx: &Cx) -> Vec<Line> {
    let usage = &home.usage;
    if cells == 0 || usage.curve.is_none() || usage.clients.is_empty() {
        return Vec::new();
    }
    let Some(says) = forecast::for_logins(usage, cx.now, cx.utc_offset) else {
        return Vec::new();
    };
    let first = match usage.outlook {
        Outlook::NoneUsable => Tone::Low,
        _ => Tone::Title,
    };
    let tones = std::iter::once(first).chain(std::iter::repeat(Tone::Quiet));
    let fits = |text: &str| text.width() <= usize::from(cells);
    let parts: Vec<_> = match fits(&says) {
        true => vec![says.as_str()],
        false => match says.rsplit_once(", ") {
            Some((before, last)) if fits(before) => vec![before, last],
            _ => says.split(", ").collect(),
        },
    };
    let mut rows = Vec::new();
    for (part, tone) in parts.into_iter().zip(tones) {
        // In two rows it reads as it does above the curve, so no short word stands alone.
        let cells = if fits(part) { cells } else { cells.min(WORDS) };
        let part = words(tone, part, cells.into());
        if rows.len() + part.len() > most {
            break;
        }
        rows.extend(part);
    }
    rows
}

/// Name what the curve measures. Only call it weekly if no monthly
/// allowance contributes. Flag restrictions on switching. [usage.line]
fn chart_labels(home: &Home, width: usize) -> [String; 2] {
    let counted = home.usage.clients.iter().filter(|c| c.left.is_some());
    let count = counted.clone().count();
    let weekly = !home
        .usage
        .logins
        .iter()
        .filter_map(week)
        .any(|w| w.name == "Month");
    let quota = match (count > 1, weekly, width) {
        (true, true, 26..) => "Combined weekly quota left",
        (true, _, 19..) => "Combined quota left",
        (true, _, 10..) => "Total left",
        (_, true, 17..) => "Weekly quota left",
        (_, _, 10..) => "Quota left",
        _ => "Left",
    };
    let on = |key| home.settings.row(key).map(|row| row.on);
    let switches = match (on(Setting::SwitchLogins), on(Setting::OtherClients)) {
        _ if count <= 1 => String::new(),
        (Some(true), Some(true)) => {
            let shares = |client| {
                home.usage
                    .logins
                    .iter()
                    .any(|l| l.client == client && files(l) != Some(Files::Separate))
            };
            let mut separate = counted.filter(|c| !shares(c.client));
            match (separate.clone().count(), separate.next()) {
                (0, _) => String::new(),
                (n, _) if count - n <= 1 => "Clients separate".into(),
                (1, Some(c)) => {
                    let name = rows::client(c.client, width.saturating_sub(" separate".len()));
                    format!("{name} separate")
                }
                _ => "Some stay separate".into(),
            }
        }
        (Some(false), _) | (_, Some(false)) => "No client switches".into(),
        _ => String::new(),
    };
    [quota.into(), switches]
}

fn caption(home: &Home, cells: u16) -> String {
    let width = usize::from(cells);
    let [quota, switches] = chart_labels(home, width);
    if !switches.is_empty() && quota.width() + 3 + switches.width() <= width {
        format!("{quota} · {switches}")
    } else {
        quota
    }
}

fn combined(home: &Home, cells: u16) -> Line {
    Line::new("", vec![Piece::new(Tone::Quiet, caption(home, cells))])
}

/// The tokens of the last hour, day, and week, in rows of this many cells. Rate changes have no
/// good or bad direction, so only the remaining capacity uses color.
fn token_rates(home: &Home, (cells, most): (u16, usize)) -> Vec<Line> {
    let rates = home.usage.rates.filter(|_| cells >= RATE_WIDTH);
    let rates = rates.into_iter().flatten().zip(INTERVALS).take(most);
    rates
        .map(|(rate, unit)| Line::new("", token_rate(rate, unit, false)))
        .collect()
}

/// `▼ 1.73M tok/day`, or the brief `▼ 1.73M/day`.
fn token_rate(rate: TokenRate, unit: &str, brief: bool) -> Vec<Piece> {
    let sign = match rate.trend {
        Some(Trend::Record) => "★",
        Some(Trend::Up) => "▲",
        Some(Trend::Down) => "▼",
        Some(Trend::Same) => "=",
        None => " ",
    };
    let value = compact_tokens(rate.tokens);
    let per = match brief {
        true => format!("/{unit}"),
        false => format!(" tok/{unit:<3}"),
    };
    vec![
        Piece::new(Tone::Text, format!("{sign} {value:>5}")),
        Piece::new(Tone::Dim, per),
    ]
}

/// Three significant digits at most. Round before choosing the unit at 1,000.
fn compact_tokens(tokens: u64) -> String {
    let mut n = tokens as f64;
    for unit in ["", "k", "M", "B", "T", "P", "E"] {
        if n < 999.5 {
            return if unit.is_empty() || n >= 99.95 {
                format!("{n:.0}{unit}")
            } else if n >= 9.995 {
                format!("{n:.1}{unit}")
            } else {
                format!("{n:.2}{unit}")
            };
        }
        n /= 1000.0;
    }
    unreachable!("a u64 has at most 20 digits")
}

/// There is a curve, or there will be one after a few hours.
fn has_curve(home: &Home) -> bool {
    home.usage.curve.is_some() || matches!(home.usage.outlook, Outlook::TooSoon { .. })
}

/// The curve of all logins in this many rows, and the days under it. Until there is one, a few
/// words say what is missing.
fn drawn(home: &Home, (cells, high): (u16, usize), cx: &Cx) -> Vec<Line> {
    let refill = forecast::refill(&home.usage, cx.now);
    let mut rows: Vec<_> = match &home.usage.curve {
        Some(curve) => curve::all(curve, (cells, high as u16), cx.utc_offset, refill)
            .into_iter()
            .map(|piece| Line::new("", vec![piece]))
            .collect(),
        None => too_soon(home, cells),
    };
    rows.resize_with(high + 1, Line::blank);
    rows
}

/// What stands in the place of the curve until there is one.
fn too_soon(home: &Home, cells: u16) -> Vec<Line> {
    let hours = ENOUGH / HOUR;
    let clients = || home.usage.clients.iter();
    let mut rows = Vec::new();
    // The total is known even when one independent client is new.
    // Other clients already have rates and dates. [usage.line]
    let says = if let Outlook::TooSoon { left } = home.usage.outlook
        && clients().any(|c| {
            matches!(
                c.outlook,
                Outlook::Depleted { .. } | Outlook::OnPace { .. } | Outlook::Spare { .. }
            )
        }) {
        let balance = if cells >= 17 {
            format!("{left}% left overall")
        } else {
            format!("{left}% overall")
        };
        rows = words(Tone::Quiet, &balance, cells.into());
        let mut waiting = clients().filter(|c| matches!(c.outlook, Outlook::TooSoon { .. }));
        // An idle client with a measured rate but no reset can also lack a date.
        let measured = |client| {
            home.usage
                .logins
                .iter()
                .any(|l| l.client == client && l.speed.is_some())
        };
        let who = match (waiting.next(), waiting.next()) {
            (Some(c), None)
                if !measured(c.client) && c.client.name().width() + 6 <= cells.into() =>
            {
                c.client.name()
            }
            _ => "Chart",
        };
        format!("{who} needs {hours}h of readings")
    } else {
        format!("Chart and rates need {hours}h of readings")
    };
    // In several rows they are about equally long, as those of the forecast are.
    let cells = match says.width() <= cells.into() {
        true => cells,
        false => cells.min(WORDS),
    };
    rows.extend(words(Tone::Dim, &says, cells.into()));
    rows
}

/// These pieces from the left edge of this many cells.
fn padded(mut pieces: Vec<Piece>, cells: u16) -> Vec<Piece> {
    let used: usize = pieces.iter().map(Piece::width).sum();
    let rest = usize::from(cells).saturating_sub(used);
    pieces.push(Piece::new(Tone::Dim, " ".repeat(rest)));
    pieces
}

fn has_wait(home: &Home) -> bool {
    matches!(
        home.usage.outlook,
        Outlook::Depleted { .. } | Outlook::Empty { .. }
    )
}

/// The cells for words at the right of the curve above the logins, or none in a narrow column.
fn split(home: &Home, cx: &Cx) -> u16 {
    let least = match home.usage.rates {
        Some(_) => 36,
        None if has_wait(home) => 36,
        None => SPLIT,
    };
    if cx.width >= least { WORDS } else { 0 }
}

/// What stands above the logins in a column that has no room for it beside them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Above {
    Nothing,
    /// The curve in a single row with the tokens of a day, as in the lowest closed panel.
    Row,
    /// The curve in this many rows and the days under it, or the words in its place. An empty
    /// row can set them apart from the logins.
    Rows {
        high: usize,
        gap: bool,
    },
}

impl Above {
    /// The least curve that has all of this.
    const LOW: Self = Self::Rows {
        high: CURVE.0,
        gap: true,
    };

    /// All that this column can have there, from the highest to the lowest.
    fn forms(home: &Home, cx: &Cx) -> Vec<Self> {
        let rows = |high, gap| Self::Rows { high, gap };
        let (least, most) = CURVE;
        if cx.width >= WIDE || !has_curve(home) {
            Vec::new()
        } else if home.usage.curve.is_some() {
            let high = (least..=most).rev().map(|high| rows(high, true));
            high.chain([rows(least, false), Self::Row]).collect()
        } else {
            // The words need fewer rows without the token rates beside them.
            let own = too_soon(home, cx.width).len() - 1;
            let rates = home.usage.rates.is_some() && split(home, cx) > 0;
            let high = rates.then_some(Self::LOW).into_iter();
            high.chain([rows(own, true), rows(own, false)]).collect()
        }
    }

    fn rows(self) -> usize {
        match self {
            Self::Nothing => 0,
            Self::Row => 1,
            Self::Rows { high, gap } => high + 1 + usize::from(gap),
        }
    }

    const fn has_gap(self) -> bool {
        matches!(self, Self::Rows { gap: true, .. })
    }
}

/// The curve of all logins above their rows. The forecast and the token rates stand at its right
/// end, unless the column is too narrow for both.
fn above(high: usize, home: &Home, cx: &Cx) -> Vec<Line> {
    let words = match home.usage.curve {
        // The words in its place have rows of the whole width.
        None if high < CURVE.0 => 0,
        _ => split(home, cx),
    };
    // When a wait won't fit beside the chart, keep its start and end
    // together under it if the curve can spare the rows. [usage.line]
    if words == 0 && cx.width >= WORDS && has_wait(home) {
        let caption = dates(home, (cx.width, usize::MAX), cx);
        if high >= CURVE.0 + caption.len() {
            let mut rows = drawn(home, (cx.width, high - caption.len()), cx);
            rows.extend(caption);
            return rows;
        }
    }
    let most = high + 1;
    let mut says = dates(home, (words, most), cx);
    let rates = token_rates(home, (words, most - says.len()));
    let spare = most - says.len() - rates.len();
    if words > 0 && home.usage.curve.is_some() && spare > 0 {
        let labels = chart_labels(home, words.into()).into_iter().take(spare);
        for label in labels.filter(|s| !s.is_empty()) {
            says.push(Line::new("", vec![Piece::new(Tone::Quiet, label)]));
        }
    }
    says.extend(rates);
    let taken = if says.is_empty() { 0 } else { words + GAP };
    let mut says = says.into_iter();
    let rows = drawn(home, (cx.width - taken, high), cx).into_iter();
    rows.map(|line| match says.next() {
        Some(says) => line.right(padded(says.left, words)),
        None => line,
    })
    .collect()
}

/// The same curve at the right of these rows, between the forecast and the token rates. It adds
/// rows to a short list while the list has no more than `most`.
fn beside(lines: &mut Vec<Line>, most: usize, home: &Home, cx: &Cx) {
    let cells = cx.width - TABLE - GAP;
    if home.usage.curve.is_none() {
        // Nothing keeps a place for the curve, so the rates stand under the words.
        let mut rows = too_soon(home, cells);
        rows.push(Line::blank());
        rows.extend(token_rates(home, (cells, INTERVALS.len())));
        rows.truncate(most.max(lines.len()));
        return at_right(lines, rows, cells);
    }
    // The least curve and its days come before the words, and a good one before the rates.
    let room = most.max(lines.len()).saturating_sub(1);
    let mut says = dates(home, (cells, room.saturating_sub(CURVE.0)), cx);
    let rates = usize::from(home.usage.rates.is_some()) * INTERVALS.len();
    if (says.len() == 1 && room > CURVE.0 + 1) || room > says.len() + BESIDE.0 + rates {
        // Use the second caption row, or spare height beside a long list.
        says.push(combined(home, cells));
    }
    let rates = token_rates(home, (cells, room.saturating_sub(says.len() + BESIDE.0)));
    let around = says.len() + 1 + rates.len();
    let high = lines.len().max(most.min(around + CURVE.1));
    if high < around + CURVE.0 {
        return;
    }
    lines.resize_with(high, Line::blank);
    says.extend(drawn(home, (cells, (high - around).min(BESIDE.1)), cx));
    says.extend(rates);
    at_right(lines, says, cells);
}

/// These rows at the right of the list, in this many cells.
fn at_right(lines: &mut Vec<Line>, rows: Vec<Line>, cells: u16) {
    lines.resize_with(lines.len().max(rows.len()), Line::blank);
    for (line, row) in lines.iter_mut().zip(rows) {
        line.right = padded(row.left, cells);
    }
}

impl Usage {
    pub(crate) fn with_history(
        read: fn() -> Option<HarnessQuotaHistory>,
        wake: Sender<Event>,
    ) -> Self {
        Self {
            history: Some(History {
                read,
                wake,
                answer: None,
            }),
            ..Self::default()
        }
    }

    /// The logins of each row, from top to bottom. Empty ones of a client share a row until
    /// Enter spreads them.
    fn groups<'a>(&self, home: &'a Home) -> Vec<&'a [Login]> {
        let folds = |login: &Login| {
            let open = self.step.is_some() && self.is_at(login);
            rows::is_empty(login) && self.spread != Some(login.client) && !open
        };
        let same = |a: &Login, b: &Login| a.client == b.client && folds(a) && folds(b);
        home.usage.logins.chunk_by(same).collect()
    }

    /// The logins of the row with this key.
    fn in_row<'a>(&self, key: &str, home: &'a Home) -> &'a [Login] {
        let has = |group: &&[Login]| group.iter().any(|login| login.id == key);
        self.groups(home).into_iter().find(has).unwrap_or_default()
    }

    fn is_at(&self, login: &Login) -> bool {
        matches!(&self.at, Row::Login(id) if *id == login.id)
    }

    /// The rows that the panel has, and none where nobody says how many.
    fn room(&self, cx: &Cx) -> usize {
        let room = cx.room.or(self.whole.then_some(cx.rows));
        room.map_or(0, usize::from)
    }

    /// The rows of the logins, and of what stands under them: a reset on offer, and what a new
    /// login shares.
    fn login_rows(&self, home: &Home, cx: &Cx) -> (usize, usize) {
        let groups = self.groups(home);
        let own = groups.iter().map(|group| rows::count(group, cx.now));
        let cells = usize::from(cx.width.saturating_sub(rows::indent(cx.width, cx)));
        let under = home.usage.logins.iter().map(|login| {
            usize::from(offer(login, 0, cx).is_some()) + shares(login, cells, cx).len()
        });
        (own.sum(), under.sum())
    }

    /// What stands above the closed list. The number of logins says how high it is. Two of them
    /// can have a tight five hours as well before anything moves.
    fn closed(&self, home: &Home, cx: &Cx) -> Above {
        let (own, under) = self.login_rows(home, cx);
        let logins = &home.usage.logins;
        let has_curve = home.usage.curve.is_some();
        let list = under
            + match has_curve {
                true => own.max(logins.len() + 2),
                // The words are there for a few hours only, and take what the list leaves.
                false => own + 1,
            };
        let used = list + 1 + self.last_rows(home, false, cx).len();
        let room = self.room(cx);
        let fits = |above: &Above| above.has_gap() && above.rows() + used <= room;
        if let Some(above) = Above::forms(home, cx).into_iter().find(fits) {
            return above;
        }
        // The list keeps a row for each client, one for the highlight, and the one that opens
        // the rest. No login makes room for words.
        let clients = logins.chunk_by(|a, b| a.client == b.client).count();
        let least = Above::Rows {
            high: CURVE.0,
            gap: false,
        };
        match has_curve && cx.width < WIDE && room >= least.rows() + clients + 2 {
            true => least,
            false => Above::Nothing,
        }
    }

    /// What stands above the list once someone has opened it, and whether an empty row under
    /// each login has room for a thumb. The logins come first, and the curve has the rows that
    /// they leave. Only a list that scrolls anyway begins with a low one.
    fn opened(&self, home: &Home, cx: &Cx) -> (Above, bool) {
        let (own, under) = self.login_rows(home, cx);
        let groups = self.groups(home).len();
        // The names of the columns, and what comes after the logins.
        let rest = |apart: bool| {
            let last = self.button_rows(&Self::usual(home), None, apart, cx).len();
            let empty = if apart { groups.saturating_sub(1) } else { 1 };
            usize::from(cx.width >= NAMED) + under + empty + last
        };
        let forms = Above::forms(home, cx);
        let is_low = |above: &Above| above.rows() <= Above::LOW.rows();
        let find = |own: usize, apart: bool, may: fn(&Above) -> bool| {
            let used = rest(apart) + own;
            let fits = |above: &&Above| may(above) && above.rows() + used <= self.most(**above, cx);
            Some((*forms.iter().find(fits)?, apart))
        };
        // As in the closed list, a tight five hours on two logins moves nothing above them. Only
        // a low curve takes those rows, too.
        let usual = own.max(home.usage.logins.len() + 2);
        let thumbs = self.whole && cx.narrow();
        let form = find(usual, thumbs, |above| above.has_gap())
            .or_else(|| find(usual, false, |above| above.has_gap()))
            .or_else(|| find(own, false, is_low));
        if let Some(form) = form {
            return form;
        }
        // Without any curve, a list that needs one more row for a tight five hours scrolls.
        let rows = usize::from(cx.rows);
        let fits = |own: usize, apart: bool| rest(apart) + own <= rows;
        if fits(groups, false) {
            return (Above::Nothing, thumbs && fits(usual, true));
        }
        let low = |above: &Above| is_low(above) && 3 * above.rows() <= rows;
        let form = forms.into_iter().find(low);
        (form.unwrap_or(Above::Nothing), thumbs)
    }

    /// The rows for the list and this above it. With a low curve, a list that has the whole
    /// screen can take all of them. A higher one leaves the other parts their rows.
    fn most(&self, above: Above, cx: &Cx) -> usize {
        match self.whole && above.rows() <= Above::LOW.rows() {
            true => cx.rows.into(),
            false => self.room(cx),
        }
    }

    /// The rows of what stands above the logins.
    fn above(&self, above: Above, home: &Home, cx: &Cx) -> Vec<Line> {
        let mut lines = match above {
            Above::Nothing => Vec::new(),
            Above::Row => self.compact(
                home,
                &Cx {
                    rows: 1,
                    focused: false,
                    ..*cx
                },
            ),
            Above::Rows { high, .. } => self::above(high, home, cx),
        };
        // In a narrow pane the spare line can name the chart above it.
        if let Above::Rows { gap: true, .. } = above
            && cx.width >= WORDS
            && split(home, cx) == 0
            && home.usage.curve.is_some()
        {
            lines.insert(0, combined(home, cx.width));
        }
        for line in &mut lines {
            // The list is open, so a tap on them leads nowhere.
            (line.key, line.tap) = (String::new(), None);
        }
        lines.resize_with(above.rows(), Line::blank);
        lines
    }

    /// The most rows that the list may take while nobody has opened it or a login. Headings of
    /// three rows stand only where every login has a row, so the screen needs no shorter form.
    fn limit(&self, home: &Home, cx: &Cx) -> Option<usize> {
        let opened = self.whole || self.step.is_some() || self.spread.is_some();
        let least = if cx.tall { None } else { Some(0) };
        let room = cx.room.map(usize::from).or(least);
        let room = room.filter(|_| !opened)?;
        Some(room.saturating_sub(self.closed(home, cx).rows()))
    }

    /// The pane has no room for every row, so a closed list leaves some out.
    fn is_short(&self, home: &Home, cx: &Cx) -> bool {
        let rows = |group: &&[Login]| rows::count(group, cx.now);
        let logins: usize = self.groups(home).iter().map(rows).sum();
        let used = self.closed(home, cx).rows() + logins + self.last_rows(home, false, cx).len();
        used > usize::from(cx.room.unwrap_or_default())
    }

    /// The logins that have a row, and how many have none. Where a closed list has no room for
    /// all of them, the highlighted one stays, then one for each client, and then those that
    /// matter most.
    fn shown<'a>(&self, home: &'a Home, cx: &Cx) -> (Vec<&'a [Login]>, usize) {
        let groups = self.groups(home);
        let rows = |n: &usize| rows::count(groups[*n], cx.now);
        let all: usize = (0..groups.len()).map(|n| rows(&n)).sum();
        let Some(room) = self.limit(home, cx).filter(|room| *room < all) else {
            return (groups, 0);
        };
        let level = |group: &[Login]| rows::level(group, &home.usage.clients);
        let is_first = |n: usize| {
            let client = groups[n][0].client;
            let own = (0..groups.len()).filter(|n| groups[*n][0].client == client);
            own.min_by_key(|n| level(groups[*n])) == Some(n)
        };
        let marked = |n: usize| cx.focused && groups[n].iter().any(|login| self.is_at(login));
        let mut order: Vec<_> = (0..groups.len()).collect();
        order.sort_by_cached_key(|n| (!marked(*n), !is_first(*n), level(groups[*n])));
        // The last row says how many more there are.
        let least = usize::from((0..groups.len()).any(marked));
        let room = room.saturating_sub(1).max(least);
        // These need no more than a row each. What else stands under one of them comes before
        // the row of another login.
        let first = order
            .iter()
            .filter(|n| marked(**n) || is_first(**n))
            .count();
        let fits = |many: &usize| {
            let used: usize = order[..*many].iter().map(rows).sum();
            *many <= room && (*many <= first || used <= room)
        };
        let many = (0..=order.len()).rev().find(fits).unwrap_or_default();
        order.truncate(many);
        order.sort_unstable();
        let shown: Vec<_> = order.into_iter().map(|n| groups[n]).collect();
        let count: usize = shown.iter().map(|group| group.len()).sum();
        (shown, home.usage.logins.len() - count)
    }

    /// The logins without a row, from the one that matters most.
    fn hidden<'a>(&self, home: &'a Home, cx: &Cx) -> Vec<&'a Login> {
        let (shown, _) = self.shown(home, cx);
        let has_row = |of: &Login| {
            shown
                .iter()
                .any(|group| group.iter().any(|l| l.id == of.id))
        };
        let logins = home.usage.logins.iter();
        let mut hidden: Vec<_> = logins.filter(|login| !has_row(login)).collect();
        let level = |of: &Login| rows::level(std::slice::from_ref(of), &home.usage.clients);
        hidden.sort_by_key(|login| level(login));
        hidden
    }

    /// The highlight is on the row that says how many more logins there are.
    fn on_more(&self, home: &Home, cx: &Cx) -> bool {
        self.at == Row::Last && self.shown(home, cx).1 > 0
    }

    /// The row with the highlight, counted from the top.
    fn place(&self, home: &Home, cx: &Cx) -> Option<usize> {
        let (shown, _) = self.shown(home, cx);
        match self.at {
            Row::Last => Some(shown.len()),
            Row::Login(_) => {
                let has = |group: &&[Login]| group.iter().any(|login| self.is_at(login));
                shown.iter().position(has)
            }
        }
    }

    /// Looks for the highlighted login again. If it is gone, its neighbour takes over.
    fn find(&mut self, home: &Home, cx: &Cx) {
        match self.place(home, cx) {
            Some(index) => self.index = index,
            None => self.go(home, cx, self.index),
        }
    }

    fn go(&mut self, home: &Home, cx: &Cx, index: usize) {
        let (shown, _) = self.shown(home, cx);
        let index = index.min(shown.len());
        if self.place(home, cx) != Some(index) {
            self.at = match shown.get(index) {
                Some(group) => Row::Login(group[0].id.clone()),
                None => Row::Last,
            };
            self.show(None);
        }
        self.index = self.place(home, cx).unwrap_or(index);
    }

    fn show(&mut self, step: Option<Step>) {
        self.step = step;
        self.new_sessions = None;
        self.on = None;
    }

    /// Gives every login a row. The highlight goes to the first one that had none.
    fn show_all(&mut self, home: &Home, cx: &Cx) {
        let (shown, _) = self.shown(home, cx);
        let mut groups = self.groups(home).into_iter();
        let hidden = groups.find(|group| !shown.iter().any(|of| of[0].id == group[0].id));
        if let Some(group) = hidden {
            self.at = Row::Login(group[0].id.clone());
        }
        self.show(None);
        self.whole = true;
        self.find(home, cx);
    }

    /// Shows what can be done with the highlighted login, or each of several empty ones.
    fn unfold(&mut self, home: &Home, cx: &Cx) {
        if self.on_more(home, cx) {
            return self.show_all(home, cx);
        }
        if self.spread.is_none() {
            self.listed = self.whole;
        }
        self.whole |= self.is_short(home, cx);
        if let [first, _, ..] = self.marked(home) {
            self.spread = Some(first.client);
            self.at = Row::Login(first.id.clone());
            self.show(None);
            return self.find(home, cx);
        }
        // A low pane has no rows for what a login says, unless they stand in a preview.
        self.whole |= !cx.tall && cx.beside.is_none();
        if let Some(history) = &mut self.history {
            history.refresh();
        }
        self.show(Some(Step::Menu));
        if let Some(login) = self.chosen(home).filter(|l| l.antigravity.is_some()) {
            self.on = menu(login, cx.now).into_iter().next();
        }
    }

    /// Back to the short list.
    fn close(&mut self) {
        self.show(None);
        (self.whole, self.listed) = (false, false);
        self.spread = None;
    }

    /// One layer back: from an open login to the empty ones around it or to the whole list,
    /// if it was opened from there, and in the end to the short list.
    fn back(&mut self) {
        match (self.step.is_some(), self.spread) {
            (true, spread) if spread.is_some() || self.listed => self.show(None),
            (false, Some(_)) if self.listed => self.spread = None,
            _ => self.close(),
        }
    }

    /// The logins of the highlighted row: one, or several empty ones.
    fn marked<'a>(&self, home: &'a Home) -> &'a [Login] {
        let mut groups = self.groups(home).into_iter();
        let here = groups.find(|group| group.iter().any(|login| self.is_at(login)));
        here.unwrap_or_default()
    }

    /// The login that the highlight is on, when it's only one.
    fn chosen<'a>(&self, home: &'a Home) -> Option<&'a Login> {
        match self.marked(home) {
            [login] => Some(login),
            _ => None,
        }
    }

    /// The pills of the last row.
    fn last(&self, home: &Home) -> Vec<Act> {
        if self.at == Row::Last && self.step == Some(Step::Add) {
            return Client::subscriptions()
                .map(|(client, _)| Act::Add(client))
                .collect();
        }
        Self::usual(home)
    }

    fn usual(home: &Home) -> Vec<Act> {
        // An earlier daemon doesn't know these settings.
        let known = !home.settings.rows.is_empty();
        let settings = known.then_some(Act::Show(Step::Settings));
        [Act::Show(Step::Add)].into_iter().chain(settings).collect()
    }

    /// The pills of the highlighted row.
    fn pills(&self, home: &Home, cx: &Cx) -> Vec<Act> {
        let login = match self.marked(home) {
            [] if self.on_more(home, cx) => return Vec::new(),
            [] => return self.last(home),
            [login] => login,
            _ => return Vec::new(),
        };
        match &self.step {
            None | Some(Step::Add | Step::Settings) => Vec::new(),
            Some(Step::Menu) => menu(login, cx.now),
            Some(Step::Claim) => vec![Act::Do(LoginAct::ClaimReset), Act::Leave("Not now")],
            Some(Step::Share) => vec![Act::Do(LoginAct::Share), Act::Leave("Not now")],
            Some(Step::Separate) => vec![Act::Do(LoginAct::KeepSeparate), Act::Leave("Not now")],
            Some(Step::Remove(why)) => {
                let anyway = why.is_some();
                vec![Act::Do(LoginAct::Remove { anyway }), Act::Leave("Keep")]
            }
        }
    }

    /// The highlighted one of these pills. One that went away leaves the highlight to the first.
    fn on(&self, pills: &[Act]) -> usize {
        let on = |act: &Act| Some(act) == self.on.as_ref();
        pills.iter().position(on).unwrap_or(0)
    }

    /// The daemon hasn't finished what this pill asked for.
    fn is_waiting(&self, act: &Act, login: &str) -> bool {
        self.waits.iter().any(|request| match (request, act) {
            (HomeRequest::Login { id, act: asked }, Act::Do(act)) => id == login && asked == act,
            (HomeRequest::AddLogin { client }, Act::Add(of)) => client == of,
            _ => false,
        })
    }

    /// The words of a pill on the row of this login, or on the last row.
    fn label(&self, act: &Act, login: &str) -> String {
        let waits = self.is_waiting(act, login);
        let words = match act {
            Act::Add(_)
            | Act::Do(
                LoginAct::SignIn
                | LoginAct::MakeActive
                | LoginAct::SignInPrivately
                | LoginAct::SetDefault,
            ) if waits => "Opening…",
            Act::Do(LoginAct::ReadAgain) if waits => "Reading…",
            Act::Do(LoginAct::ClaimReset) if waits => "Claiming…",
            Act::Show(Step::Claim) => "Claim a reset…",
            Act::Show(Step::Share) => "Share…",
            Act::Show(Step::Separate) => "Keep separate…",
            Act::Show(Step::Remove(_)) => "Remove…",
            Act::Show(Step::Add) => "Add a login…",
            Act::Show(Step::Settings) => "Settings",
            Act::Do(LoginAct::Resume) => "Resume",
            Act::Do(LoginAct::ReadAgain) => "Read again",
            Act::Do(LoginAct::ClaimReset) => "Claim it",
            Act::Do(LoginAct::SignIn) => "Sign in again…",
            Act::Do(LoginAct::SignInPrivately) => "Sign in privately…",
            Act::Do(LoginAct::SetDefault) => "Set default…",
            Act::Do(LoginAct::MakeActive) => "Make active…",
            Act::Do(LoginAct::Share) => "Share",
            Act::Do(LoginAct::KeepSeparate) => SEPARATE,
            Act::Start => "New session",
            Act::Do(LoginAct::Remove { anyway: false }) => "Remove",
            Act::Do(LoginAct::Remove { anyway: true }) => "Remove anyway",
            Act::Show(Step::Menu) | Act::Do(LoginAct::Hold { .. }) => "",
            Act::Add(client) => client.name(),
            Act::Leave(words) => *words,
        };
        format!(" {words} ")
    }

    /// The pills of the row of this login, or of the last row. The highlighted one is filled.
    fn buttons(&self, acts: &[Act], login: Option<&str>, tone: Tone, cx: &Cx) -> Vec<Piece> {
        let here = match &self.at {
            Row::Login(id) => login == Some(id.as_str()),
            Row::Last => login.is_none(),
        };
        let on = (cx.focused && here).then(|| self.on(acts));
        let login = login.unwrap_or_default();
        let pill = |(n, act): (usize, &Act)| {
            let tone = if on == Some(n) { Tone::On } else { tone };
            if matches!(act, Act::Show(Step::Settings)) {
                // The two buttons need 27 cells with F4. Keep them together on a phone.
                let label = if cx.width >= 27 {
                    crate::controls::SETTINGS_BUTTON.to_owned()
                } else {
                    self.label(act, login)
                };
                return Piece::tap(tone, label, crate::controls::SETTINGS);
            }
            Piece::tap(
                tone,
                self.label(act, login),
                format!("pill {} {login}", act.tap_key(n)),
            )
        };
        acts.iter().enumerate().map(pill).collect()
    }

    fn menu_indent(cx: &Cx) -> u16 {
        let width = if cx.width >= WIDE { TABLE } else { cx.width };
        let indent = rows::indent(width, cx);
        if cx.narrow() { indent.min(2) } else { indent }
    }

    /// These pills in rows, each with an empty one above it if they are for thumbs.
    fn button_rows(&self, acts: &[Act], login: Option<&str>, thumbs: bool, cx: &Cx) -> Vec<Line> {
        let (tone, width) = match login {
            Some(_) => (Tone::Text, cx.width.saturating_sub(Self::menu_indent(cx))),
            None => (Tone::Dim, cx.width),
        };
        // The first and last spaces stand in the margins.
        pill_rows(
            self.buttons(acts, login, tone, cx),
            usize::from(width) + 2,
            thumbs,
        )
    }

    /// What the highlighted login shows under its row.
    fn under(&self, login: &Login, width: u16, home: &Home, cx: &Cx) -> Vec<Line> {
        let Some(step) = &self.step else {
            return Vec::new();
        };
        let menu = *step == Step::Menu;
        // Beside a preview, that says the rest.
        let alone = menu && cx.beside.is_none();
        let room = usize::from(width);
        let mut lines = Vec::new();
        if alone {
            lines.push(head::who(login, width));
            lines.extend(details(login, home, cx, room));
        } else if !menu {
            lines.extend(words(Tone::Text, &question(step, login, home), room));
        }
        let id = Some(login.id.as_str());
        lines.extend(self.button_rows(&self.pills(home, cx), id, cx.narrow(), cx));
        for line in &mut lines {
            line.asks = !menu;
        }
        if menu && let Some(month) = self.history.as_ref().and_then(History::month) {
            lines.push(Line::blank());
            lines.extend(words(Tone::Text, &month.line, room));
            for limit in &month.exceptions {
                let id = limit.task_id.as_deref();
                let title = id
                    .and_then(|id| home.session(id))
                    .map(|session| session.title.as_str())
                    .unwrap_or(id.unwrap_or(&limit.session_id));
                let outcome = Piece::new(Tone::Dim, format!("{}  ", limit.outcome.words()));
                let title = Piece::new(Tone::Text, title);
                let ago = Piece::new(Tone::Dim, age(cx.now, limit.seen_at_secs));
                let mut line = Line::new("", vec![outcome, title]).right(vec![ago]);
                line.tap = id.map(|id| Tap(format!("open {id}")));
                lines.push(line);
            }
        }
        if alone {
            lines.push(Line::blank());
            lines.extend(facts(login, home, false, room, cx));
            // While the other parts are there, the list of all sessions names the login. Only a
            // list that has the column to itself hears of no limit.
            let hides = self.whole && cx.room.is_none();
            let sessions = hides.then(|| sessions(login, home, width, cx));
            if let Some(sessions) = sessions.filter(|rows| !rows.is_empty()) {
                lines.push(Line::blank());
                lines.extend(sessions);
            }
        }
        lines
    }

    /// Every row of these logins: their own, a reset on offer, and what a login shows when it
    /// is open. The rows of the list have this width. An empty one can keep the next login
    /// `apart`.
    fn group(
        &self,
        group: &[Login],
        (mut lines, width): (Vec<Line>, u16),
        apart: bool,
        home: &Home,
        cx: &Cx,
    ) -> Vec<Line> {
        let [login, others @ ..] = group else {
            return lines;
        };
        let here = group.iter().any(|login| self.is_at(login));
        if let Some(first) = lines.first_mut() {
            first.marked = cx.focused && here;
        }
        let unfolds = here && self.step.is_some();
        if others.is_empty() {
            let indent = rows::indent(width, cx);
            let cells = usize::from(width.saturating_sub(indent)).saturating_sub(2);
            let offer = offer(login, cells, cx).map(|offer| {
                let words = [(Tone::Dim, "↳ "), (Tone::Text, offer.as_str())];
                let words = words.map(|(tone, words)| Piece::new(tone, words));
                Line::new("", words.into())
            });
            let mut under = |rows: Vec<Line>, indent| {
                lines.extend(rows.into_iter().map(|line| Line { indent, ..line }));
            };
            under(offer.into_iter().collect(), indent);
            if !unfolds {
                under(shares(login, cells + 2, cx), indent);
            } else {
                let indent = Self::menu_indent(cx);
                let width = cx.width.saturating_sub(indent);
                under(self.under(login, width, home, cx), indent);
            }
        }
        for line in &mut lines {
            line.key.clone_from(&login.id);
            // An empty row belongs to the pill above it.
            if line.tap.is_none() && !is_blank(line) {
                line.tap = Some(Tap(format!("login {}", login.id)));
            }
        }
        if unfolds || apart {
            lines.push(Line::blank());
        }
        lines
    }

    /// The row that adds a login and opens the settings.
    fn last_rows(&self, home: &Home, thumbs: bool, cx: &Cx) -> Vec<Line> {
        let mut lines = self.button_rows(&self.last(home), None, thumbs, cx);
        for line in &mut lines {
            line.key = "last".into();
        }
        if let Some(line) = lines.iter_mut().find(|line| !is_blank(line)) {
            line.marked = cx.focused && self.at == Row::Last;
        }
        if self.step == Some(Step::Add) {
            lines.extend(picker::setup_help(home, cx.width));
        }
        lines
    }

    /// The settings with what the daemon has saved since.
    fn list(&self, home: &Home) -> List {
        let none = Chosen::default();
        let saved = self.saved.as_ref().map_or(&none, |(_, saved)| saved);
        List::for_home(&settings::ALL, home, saved)
    }

    /// The highlighted item. One that went away leaves the highlight to the first.
    fn item(&self, items: &[Item]) -> usize {
        let on = |item: &Item| item.what.name() == self.item;
        items.iter().position(on).unwrap_or(0)
    }

    /// The rows of the settings. While they have the column to themselves and it is low, the last
    /// row of the screen has some of the sentences.
    fn setting_rows(list: &List, cx: &Cx) -> settings::Rows {
        let room = usize::from(cx.room.unwrap_or(cx.rows));
        list.rows(cx, room, cx.room.is_none())
    }

    fn settings(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        if let Some(menu) = &self.new_sessions {
            return menu.lines(home, cx);
        }
        let list = self.list(home);
        let mut rows = Self::setting_rows(&list, cx);
        if let Some(at) = rows.at.get(self.item(&list.items)) {
            rows.lines[*at].marked = cx.focused;
        }
        rows.lines
    }

    fn review(&mut self) -> Did {
        self.leave_settings();
        Did::And(Then::Tap(Which::Setup, Tap(settings::REVIEW.into())))
    }

    fn local_models(&mut self) -> Did {
        self.leave_settings();
        Did::And(Then::Tap(Which::Setup, Tap(settings::LOCAL_MODELS.into())))
    }

    /// Asks for the other value of a switch, or for this quality. The row shows it when the
    /// daemon has it.
    fn turn(&mut self, item: &Item) -> Did {
        match item.what {
            settings::What::NewSessions => {
                self.item = defaults::OPEN;
                self.new_sessions = Some(defaults::Menu::default());
                return Did::Done;
            }
            settings::What::Review => return self.review(),
            _ => {}
        }
        let mut one = Chosen::default();
        one.turn(item);
        if one == Chosen::default() {
            return Did::Done;
        }
        self.ask(one.ask(std::slice::from_ref(item), false))
    }

    fn menu_input(&mut self, home: &Home, code: Code, tap: Option<&str>) -> Did {
        match self
            .new_sessions
            .as_mut()
            .and_then(|menu| menu.input(home, code, tap))
        {
            None => {
                self.new_sessions = None;
                Did::Done
            }
            Some(Did::And(Then::Ask(req))) => self.ask(req),
            Some(did) => did,
        }
    }

    /// Like the list of the first run, but nothing waits for a button here.
    fn key_in_settings(&mut self, code: Code, home: &Home) -> Did {
        if self.new_sessions.is_some() {
            return self.menu_input(home, code, None);
        }
        let items = self.list(home).items;
        let at = self.item(&items);
        let to = match code {
            Code::Char('r' | 'R') => return self.review(),
            Code::Char('l' | 'L') => return self.local_models(),
            Code::Char('n' | 'N') => {
                return items
                    .iter()
                    .find(|i| i.what == settings::What::NewSessions)
                    .map_or(Did::Done, |item| self.turn(item));
            }
            Code::Enter | Code::Char(' ') => {
                return items.get(at).map_or(Did::Done, |item| self.turn(item));
            }
            Code::Esc => {
                self.leave_settings();
                return Did::Done;
            }
            // An arrow too many doesn't leave the list, because that closes it.
            Code::Left | Code::Right => return Did::Done,
            Code::Up => at.saturating_sub(1),
            Code::Down => at + 1,
            Code::Home | Code::PageUp => 0,
            Code::End | Code::PageDown => items.len(),
            _ => return Did::Pass,
        };
        if let Some(item) = items.get(to).or(items.last()) {
            self.item = item.what.name();
        }
        Did::Done
    }

    /// Back to the pill that opened them.
    fn leave_settings(&mut self) {
        self.show(None);
        self.on = Some(Act::Show(Step::Settings));
    }

    fn ask(&mut self, request: HomeRequest) -> Did {
        if self.waits.contains(&request) {
            return Did::Done;
        }
        self.waits.push(request.clone());
        Did::And(Then::Ask(request))
    }

    fn carry_out(&mut self, act: Act, home: &Home, cx: &Cx) -> Did {
        let act = match act {
            Act::Show(step) => {
                self.whole |= step == Step::Add && self.is_short(home, cx);
                self.show(Some(step));
                self.item = "";
                return Did::Done;
            }
            Act::Leave(_) => {
                self.show(Some(Step::Menu));
                return Did::Done;
            }
            Act::Add(client) => return self.ask(HomeRequest::AddLogin { client }),
            Act::Start => {
                let id = self.chosen(home).map(|login| login.id.clone());
                let prompt = |id| Then::Tap(Which::Prompt, Tap(Hit::Login(id).tap()));
                return id.map_or(Did::Done, |id| Did::And(prompt(id)));
            }
            Act::Do(act) => act,
        };
        let id = self.chosen(home).map(|login| login.id.clone());
        id.map_or(Did::Done, |id| self.ask(HomeRequest::Login { id, act }))
    }
}

impl Part for Usage {
    #[cfg(feature = "desktop")]
    fn desktop_recovery_menu<'a>(&self, home: &'a Home, now: Secs) -> Option<RecoveryMenu<'a>> {
        if picker::restricted(home)
            || !self.waits.is_empty()
            || self.new_sessions.is_some()
            || self.step.is_some()
        {
            return None;
        }
        Some(RecoveryMenu::new(home, now))
    }

    #[cfg(feature = "desktop")]
    fn desktop_recover(&mut self, home: &Home, now: Secs, offer: &Recovery) -> Option<Did> {
        let fresh = self.desktop_recovery_menu(home, now)?.offer(offer.key)?;
        (fresh == *offer).then(|| self.ask(fresh.request))
    }

    #[cfg(feature = "desktop")]
    fn desktop_preference(&self, home: &Home, key: Setting) -> Option<settings::Preference> {
        if picker::restricted(home)
            || !self.waits.is_empty()
            || self.new_sessions.is_some()
            || self.saved.as_ref().is_some_and(|(_, chosen)| {
                chosen.to.iter().any(|(&setting, &on)| {
                    home.settings.row(setting).is_none_or(|row| row.on != on)
                })
            })
        {
            return None;
        }
        self.list(home).preference(home, key)
    }

    #[cfg(feature = "desktop")]
    fn desktop_save(&mut self, home: &Home, offer: &settings::Preference) -> Option<Did> {
        let fresh = self.desktop_preference(home, offer.key)?;
        (fresh == *offer).then(|| self.turn(&fresh.item))
    }

    fn head(&self, home: &Home, cx: &Cx) -> Option<Head> {
        if picker::restricted(home) {
            return None;
        }
        if self.step == Some(Step::Settings) {
            if let Some(menu) = &self.new_sessions {
                return Some(settings::head(menu.title(), "Esc back").tap("close"));
            }
            // There is no button under them, so the heading says how they work.
            let now = Token::new(Tone::Dim, "Changes apply at once").or(10, "");
            let head = settings::head("Settings", "Esc close");
            return Some(head.left(vec![now]).tap("close"));
        }
        if home.usage.outlook == Outlook::NotSetUp {
            return picker::has_connections(home).then(|| {
                let none = Token::new(Tone::Dim, "No subscription logins").or(10, "No logins");
                Head::of(Which::Usage).right(vec![none])
            });
        }
        let head = Head::of(Which::Usage).right(head::clients(&home.usage, cx));
        let opened = self.whole || self.spread.is_some();
        Some(match opened {
            true => head.tap("close"),
            false if self.is_short(home, cx) => head.tap("more"),
            false => head,
        })
    }

    fn foot(&self, home: &Home, cx: &Cx) -> Foot {
        if picker::restricted(home) {
            return Foot::default();
        }
        if self.step == Some(Step::Settings) {
            if let Some(menu) = &self.new_sessions {
                return menu.foot(home, cx);
            }
            let list = self.list(home);
            let item = list.items.get(self.item(&list.items));
            let short = Self::setting_rows(&list, cx).short;
            return item.map_or_else(Foot::default, |item| item.foot(short, cx));
        }
        let enter = |does: &str| {
            let short = format!("↵ {does}");
            Token::new(Tone::Dim, format!("Enter {does}")).or(12, short)
        };
        let logins = self.marked(home);
        let right = match &self.step {
            Some(Step::Menu) => Token::new(Tone::Dim, "Esc close"),
            Some(_) => Token::new(Tone::Dim, "Esc back"),
            None => match logins {
                [] if self.on_more(home, cx) => enter("show all"),
                [] => {
                    let pills = self.last(home);
                    match pills.get(self.on(&pills)) {
                        Some(Act::Show(Step::Settings)) => enter("open"),
                        _ => enter("add a login"),
                    }
                }
                [_] => enter("details"),
                _ => enter("show each"),
            },
        };
        Foot {
            left: match logins {
                [] => head::hidden(self.hidden(home, cx), cx),
                logins => head::foot(logins, cx),
            },
            right: vec![right],
        }
    }

    /// [usage.line] The chart and rates share a tap target. When more would take rows away from
    /// sessions and missions, one row has the curve and the daily total. In a narrow pane, the
    /// total stands under the curve.
    fn compact(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let usage = &home.usage;
        let rows = usize::from(cx.rows.min(3));
        if rows == 0
            || picker::restricted(home)
            || usage.outlook == Outlook::NotSetUp && !picker::has_connections(home)
        {
            return Vec::new();
        }
        let rates = usage.rates.filter(|_| cx.width >= RATE_WIDTH);
        let usual = RATE_WIDTH + GAP;
        // In a single row that is narrow, shorter words leave room for the curve or the button.
        let narrow = BRIEF + curve::LEAST..usual + curve::LEAST;
        let brief = rows == 1 && narrow.contains(&cx.width);
        let beside = match rates {
            Some(_) if brief => cx.width - BRIEF,
            Some(_) => cx.width.saturating_sub(usual),
            None => cx.width,
        };
        let under = beside < CHART && rows > 1;
        let (cells, high) = match under {
            true => (cx.width, rows - 1),
            false => (beside, rows),
        };
        let left: Vec<Vec<Piece>> = match &usage.curve {
            Some(curve) if high > 1 && cells >= CHART => {
                let refill = forecast::refill(usage, cx.now);
                // The curve keeps at least half of the available width.
                let room = (cells / 2).min(cells - CHART).saturating_sub(2);
                let mut labels: Vec<_> = chart_labels(home, room.into())
                    .into_iter()
                    .filter(|s| !s.is_empty() && s.width() <= usize::from(room))
                    .map(|s| Line::new("", vec![Piece::new(Tone::Quiet, s)]))
                    .collect();
                // Keep the quota and switching rules. Use spare rows for the wait.
                if has_wait(home) && labels.len() < high {
                    labels.extend(dates(home, (room, high - labels.len()), cx));
                }
                let width = labels
                    .iter()
                    .map(|line| picker::width(&line.left))
                    .max()
                    .map_or(0, |w| w as u16 + 2);
                labels.resize_with(high, Line::blank);
                let rows = curve::all(curve, (cells - width, 2), cx.utc_offset, refill);
                rows.into_iter()
                    .zip(labels)
                    .map(|(row, label)| {
                        let mut pieces = padded(label.left, width);
                        pieces.push(row);
                        pieces
                    })
                    .collect()
            }
            Some(curve) => {
                if cells >= WORDS + 1 + curve::LEAST {
                    let label = caption(home, WORDS.max(cells / 2 - 1));
                    let taken = label.width() as u16 + 1;
                    let mut row = vec![Piece::new(Tone::Quiet, format!("{label} "))];
                    row.extend(curve::row(curve, cells - taken));
                    vec![row]
                } else {
                    vec![curve::row(curve, cells)]
                }
            }
            None => {
                let shows = vec![Piece::new(Tone::Changed, "Show usage")];
                // The button stays, and the sentence joins it where both have room.
                let mut both: Vec<_> = match has_curve(home) {
                    true => too_soon(home, cells)
                        .into_iter()
                        .map(|line| line.left)
                        .collect(),
                    false => Vec::new(),
                };
                match both.last_mut() {
                    Some(says) if high == 1 => {
                        says.push(Piece::new(Tone::Dim, " · "));
                        says.extend(shows.clone());
                    }
                    _ => both.push(shows.clone()),
                }
                let fits = |row: &Vec<Piece>| {
                    row.iter().map(Piece::width).sum::<usize>() <= usize::from(cells)
                };
                match both.len() <= high && both.iter().all(fits) {
                    true => both,
                    false => [shows].into_iter().filter(fits).collect(),
                }
            }
        };
        let rates: Vec<_> = match rates {
            Some(rates) if rows == INTERVALS.len() && !under => {
                rates.into_iter().zip(INTERVALS).collect()
            }
            Some(rates) => vec![(rates[1], INTERVALS[1])],
            None => Vec::new(),
        };
        let from = if under { left.len() } else { 0 };
        let height = left.len().max(from + rates.len()).max(1);
        let mut lines = vec![Line::new(COMPACT, Vec::new()); height];
        for (line, left) in lines.iter_mut().zip(left) {
            line.left = left;
        }
        for (line, (rate, unit)) in lines[from..].iter_mut().zip(rates) {
            line.right = token_rate(rate, unit, brief);
        }
        lines[0].marked = cx.focused;
        for line in &mut lines {
            line.tap = Some(Tap(COMPACT.into()));
        }
        lines
    }

    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        if picker::restricted(home) {
            return Vec::new();
        }
        if self.step == Some(Step::Settings) {
            return self.settings(home, cx);
        }
        let usage = &home.usage;
        if usage.outlook == Outlook::NotSetUp {
            // A connection needs no subscription. Adding one and changing settings
            // must remain available even when there are no usage meters.
            return if picker::has_connections(home) {
                self.last_rows(home, cx.narrow() && (self.whole || cx.room.is_none()), cx)
            } else {
                Vec::new()
            };
        }
        let wide = cx.width >= WIDE;
        let width = if wide { TABLE } else { cx.width };
        let limit = self.limit(home, cx);
        let (above, apart) = match self.whole || self.spread.is_some() {
            true => self.opened(home, cx),
            false => (self.closed(home, cx), false),
        };
        let mut last = self.last_rows(home, apart, cx);
        let (mut groups, more) = self.shown(home, cx);
        // The highlight brings the last row into view, and the first logins make room for it.
        let on_last = cx.focused && self.at == Row::Last && more == 0;
        if let Some(room) = limit.filter(|_| on_last) {
            let over = (groups.len() + last.len()).saturating_sub(room);
            groups.drain(..over.min(groups.len()));
        }
        let after = if on_last {
            last.len()
        } else {
            usize::from(more > 0)
        };
        // A heading can use a spare line, never the last visible login or action.
        let needed: usize = groups
            .iter()
            .map(|group| {
                let extra = match *group {
                    [login] => {
                        let cells = usize::from(width.saturating_sub(rows::indent(width, cx)));
                        usize::from(offer(login, cells, cx).is_some())
                            + shares(login, cells, cx).len()
                    }
                    _ => 0,
                };
                rows::count(group, cx.now) + extra
            })
            .sum();
        let columns = !groups.is_empty()
            && width >= NAMED
            && more == 0
            && limit.is_none_or(|room| needed + last.len() < room);
        let (header, rows) = rows::list(&groups, &usage.clients, width, columns, cx);
        let mut rows = rows.into_iter().peekable();
        let mut blocks = Vec::new();
        for (n, group) in groups.iter().enumerate() {
            let own = std::iter::from_fn(|| rows.next_if(|(of, _)| *of == n));
            let own = own.map(|(_, row)| row);
            let own: Vec<_> = own.collect();
            blocks.push((own.len(), self.group(group, (own, width), apart, home, cx)));
        }
        if let Some(room) = limit {
            let count: usize = blocks.iter().map(|(_, rows)| rows.len()).sum();
            let mut over = (count + after + usize::from(columns)).saturating_sub(room);
            // What the person can claim goes first, then a tight five hours, and no login does.
            for alone in [false, true] {
                for (own, rows) in blocks.iter_mut().rev() {
                    let least = if alone { 1 } else { *own };
                    let keep = rows.len().saturating_sub(over).max(least);
                    over -= rows.len() - keep;
                    rows.truncate(keep);
                }
            }
        }
        let blocks = blocks.into_iter().flat_map(|(_, rows)| rows);
        let mut lines: Vec<_> = header.into_iter().chain(blocks).collect();
        if more > 0 && !lines.is_empty() {
            let words = Piece::new(Tone::Dim, format!("↓ {more} more"));
            let mut line = Line::new("more", vec![words]);
            line.marked = cx.focused && self.at == Row::Last;
            line.tap = Some(Tap("more".into()));
            lines.push(line);
        }

        let above = match self.step {
            None => above,
            // What an open login says comes before the curve, which gets lower or goes.
            Some(_) => {
                // An empty row sets the last rows apart, unless one stands there already.
                let ends = [lines.last(), last.first()].into_iter().flatten();
                let empty = ends.filter(|line| is_blank(line)).count();
                let used = lines.len() + last.len() + 1 - empty;
                let forms = Above::forms(home, cx).into_iter();
                let mut forms = forms.skip_while(|form| *form != above);
                let fits = |form: &Above| form.rows() + used <= self.most(*form, cx);
                forms.find(fits).unwrap_or(Above::Nothing)
            }
        };
        // What the list may take without its last rows and the empty one before them.
        let most = self.room(cx).saturating_sub(above.rows() + last.len() + 1);
        // What an open login says takes the place of the curve beside the rows.
        let opens = self.step.is_some() && self.at != Row::Last;
        if wide && !opens && has_curve(home) {
            beside(&mut lines, most, home, cx);
        }
        let fits = |room| more == 0 && lines.len() + last.len() <= room;
        if on_last || limit.is_none_or(fits) {
            // These aren't actions of the login above them. A low pane has no row for that.
            let blank = |line: Option<&Line>| line.is_some_and(is_blank);
            match (blank(lines.last()), blank(last.first())) {
                (true, true) => drop(last.remove(0)),
                (false, false) if self.whole || lines.len() <= most => lines.push(Line::blank()),
                _ => {}
            }
            lines.extend(last);
        }
        lines.truncate(limit.unwrap_or(lines.len()));
        lines.splice(0..0, self.above(above, home, cx));
        lines
    }

    // [screen.select] The weekly amount uses the same editing and clipboard
    // behavior as a one-line search. Confirmation has no active field.
    fn field(&mut self) -> Option<&mut Field> {
        self.new_sessions.as_mut()?.field()
    }

    fn has_input(&self, home: &Home, _cx: &Cx) -> bool {
        !picker::restricted(home)
            && self
                .new_sessions
                .as_ref()
                .is_some_and(defaults::Menu::editing)
    }

    fn focus_input(&mut self, home: &Home, cx: &Cx) -> bool {
        if !picker::restricted(home)
            && let Some(field) = self.field()
        {
            field.tap_beside(&Cx { rows: 1, ..*cx });
            return true;
        }
        false
    }

    fn tap_at(&mut self, tap: &Tap, cell: u16, home: &Home, cx: &Cx) -> Did {
        if !picker::restricted(home)
            && self
                .field()
                .is_some_and(|f| f.tap_in("weekly", tap, cell, cx))
        {
            return Did::Done;
        }
        self.tap(tap, home, cx)
    }

    fn paste(&mut self, text: &str, home: &Home, _cx: &Cx) -> Did {
        if !picker::restricted(home) && self.new_sessions.as_mut().is_some_and(|m| m.paste(text)) {
            Did::Done
        } else {
            Did::Pass
        }
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        if picker::restricted(home) {
            return Did::Pass;
        }
        if let Some(field) = self.field()
            && field.key(key, &Cx { rows: 1, ..*cx }) != Typed::Pass
        {
            return Did::Done;
        }
        if key.ctrl || key.alt {
            return Did::Pass;
        }
        if self.step == Some(Step::Settings) {
            return self.key_in_settings(key.code, home);
        }
        self.find(home, cx);
        let last = self.shown(home, cx).0.len();
        let pills = self.pills(home, cx);
        let on = self.on(&pills);
        if !key.shift && matches!(key.code, Code::Up | Code::Down) && pills.len() > 1 {
            let id = match &self.at {
                Row::Login(id) => Some(id.as_str()),
                Row::Last => None,
            };
            let lines = self.button_rows(&pills, id, cx.narrow(), cx);
            if let Some(next) = ChoiceRows::new(&lines).step(key.code) {
                self.on = pills.get(next).cloned();
                return Did::Done;
            }
        }
        // A question goes back to the pill that asked it.
        let asks = !matches!(self.step, None | Some(Step::Menu | Step::Add));
        match key.code {
            Code::Up if self.index == 0 => return Did::Pass,
            Code::Down if self.index == last => return Did::Pass,
            Code::Up => self.go(home, cx, self.index - 1),
            Code::Down => self.go(home, cx, self.index + 1),
            Code::Home | Code::PageUp if self.whole => self.go(home, cx, 0),
            Code::End | Code::PageDown if self.whole => self.go(home, cx, last),
            Code::Enter => match pills.get(on) {
                Some(act) => return self.carry_out(act.clone(), home, cx),
                None => self.unfold(home, cx),
            },
            Code::Right if on + 1 < pills.len() => self.on = Some(pills[on + 1].clone()),
            Code::Right if self.step.is_some() => {}
            // In a wide pane, Right goes on to the sessions beside this.
            Code::Right if pills.is_empty() && !cx.tiles => self.unfold(home, cx),
            Code::Left if on > 0 => self.on = Some(pills[on - 1].clone()),
            Code::Left | Code::Esc if asks => {
                let from = self.step.take();
                self.step = Some(Step::Menu);
                self.on = from.map(|step| match step {
                    Step::Remove(_) => Act::Show(Step::Remove(None)),
                    step => Act::Show(step),
                });
            }
            Code::Left | Code::Esc
                if self.step.is_some() || self.whole || self.spread.is_some() =>
            {
                self.back();
            }
            _ => return Did::Pass,
        }
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        if picker::restricted(home) {
            return Did::Pass;
        }
        if self.step == Some(Step::Settings) && self.new_sessions.is_some() {
            let code = if tap.0 == "close" {
                Code::Esc
            } else {
                Code::Enter
            };
            return self.menu_input(home, code, Some(&tap.0));
        }
        let (what, of) = tap.0.split_once(' ').unwrap_or((&tap.0, ""));
        match what {
            "open" => {
                return Did::And(Then::Ask(HomeRequest::Open {
                    session: of.into(),
                    from: None,
                    need: None,
                }));
            }
            crate::controls::SETTINGS if !home.settings.rows.is_empty() => {
                self.at = Row::Last;
                return self.carry_out(Act::Show(Step::Settings), home, cx);
            }
            settings::REVIEW if self.step == Some(Step::Settings) => return self.review(),
            settings::LOCAL_MODELS if self.step == Some(Step::Settings) => {
                return self.local_models();
            }
            "close" if self.step == Some(Step::Settings) => self.leave_settings(),
            "close" => self.close(),
            "separate" => {
                (self.at, self.step) = (Row::Login(of.into()), None);
                self.find(home, cx);
                // The highlight is on another login if this one went away.
                let (id, act) = (of.to_owned(), LoginAct::KeepSeparate);
                return self.ask(HomeRequest::Login { id, act });
            }
            COMPACT => {
                self.close();
                self.whole = true;
                let groups = self.groups(home);
                let first = groups.iter().position(|group| is_usable(&group[0]));
                self.go(home, cx, first.unwrap_or_default());
            }
            "more" => self.show_all(home, cx),
            "login" => {
                let to = Row::Login(of.into());
                if self.at == to && self.step.is_some() {
                    self.back();
                } else {
                    self.show(None);
                    self.at = to;
                    // Nothing opens in the place of a login that went away.
                    match self.marked(home) {
                        [] => self.find(home, cx),
                        _ => self.unfold(home, cx),
                    }
                }
            }
            "pill" => {
                let (n, id) = of.split_once(' ').unwrap_or((of, ""));
                let row = match id {
                    "" => Row::Last,
                    id => Row::Login(id.into()),
                };
                if row != self.at {
                    self.show(None);
                    self.at = row;
                    self.find(home, cx);
                }
                let pills = self.pills(home, cx);
                let Some((_, act)) = pills
                    .into_iter()
                    .enumerate()
                    .find(|(i, act)| act.tap_key(*i) == n)
                else {
                    return Did::Done;
                };
                self.on = Some(act.clone());
                return self.carry_out(act, home, cx);
            }
            _ if self.step == Some(Step::Settings) => {
                let items = self.list(home).items;
                if let Some(item) = items.iter().find(|item| item.what.name() == what) {
                    self.item = item.what.name();
                    return self.turn(item);
                }
            }
            _ => {}
        }
        Did::Done
    }

    fn enter(&mut self, from: From, home: &Home, cx: &Cx) {
        match from {
            From::Tab if self.at != Row::Last => self.find(home, cx),
            From::Above | From::Tab => self.go(home, cx, 0),
            From::Below => self.go(home, cx, usize::MAX),
        }
    }

    fn leave(&mut self) {
        self.close();
    }

    fn open(&self) -> bool {
        self.whole || self.step == Some(Step::Settings)
    }

    fn changed(&mut self, home: &Home, cx: &Cx) {
        if picker::restricted(home) {
            self.close();
            self.saved = None;
            return;
        }
        self.find(home, cx);
        // A different login may have taken the shared sign-in since this menu opened.
        // Losing the highlighted action must never move Enter onto a sign-in.
        if self.step == Some(Step::Menu)
            && let Some(on) = &self.on
            && let Some(login) = self.chosen(home)
            && login.client == Client::Antigravity
            && !menu(login, cx.now).contains(on)
        {
            self.on = Some(Act::Do(LoginAct::ReadAgain));
        }
        self.saved.take_if(|(was, _)| *was != home.settings);
        // The last login and connection went away, or an earlier daemon answers.
        let gone = home.settings.rows.is_empty()
            || home.usage.outlook == Outlook::NotSetUp && !picker::has_connections(home);
        if gone && self.step == Some(Step::Settings) {
            self.close();
        }
    }

    fn inspected(&self) -> Option<&str> {
        match &self.at {
            Row::Login(id) if self.step == Some(Step::Menu) => Some(id),
            _ => None,
        }
    }

    fn preview_head(&self, key: &str, home: &Home, _cx: &Cx) -> Option<Head> {
        if picker::restricted(home) {
            return None;
        }
        let (title, plan) = match self.in_row(key, home) {
            [] => return None,
            [login] => (head::address(login, Tone::Title), head::plan(login)),
            logins @ [first, ..] => {
                let words = format!("{} empty logins", logins.len());
                (Token::new(Tone::Title, words), first.client.name().into())
            }
        };
        let head = Head::about(Head::of(Which::Usage).sign, vec![title]);
        let plan = Token::new(Tone::Quiet, plan).or(20, "");
        Some(head.right(vec![plan]).tap(format!("login {key}")))
    }

    fn preview(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        if picker::restricted(home) {
            return Vec::new();
        }
        let says = |login: &Login| details(login, home, cx, cx.width.into());
        let mut lines = match self.in_row(key, home) {
            [login] => [says(login), more(login, home, cx)].concat(),
            logins => {
                let each = logins.iter().map(|login| {
                    let mut who = head::who(login, cx.width);
                    who.tap = Some(Tap(format!("login {}", login.id)));
                    [vec![who], says(login)].concat()
                });
                each.collect::<Vec<_>>().join(&Line::blank())
            }
        };
        for line in &mut lines {
            line.key = key.into();
        }
        lines
    }

    fn reply_to(&mut self, to: &HomeRequest, reply: HomeReply, home: &Home, _cx: &Cx) -> Did {
        self.waits.retain(|request| request != to);
        if let HomeRequest::ChangeDefault { edit, .. } = to {
            let say = match reply {
                HomeReply::Done => defaults::result(home, edit, defaults::SavedIn::NewSessions),
                HomeReply::Refused { say, .. } => say,
                _ => return Did::Done,
            };
            return Did::And(Then::Say(say));
        }
        if let HomeRequest::Set { to, quality, .. } = to {
            if let HomeReply::Refused { say, .. } = reply {
                return Did::And(Then::Say(say));
            }
            let (_, saved) = self
                .saved
                .get_or_insert_with(|| (home.settings.clone(), Chosen::default()));
            saved.join(Chosen {
                quality: *quality,
                to: to.clone(),
            });
            return Did::Done;
        }
        let (row, here) = match to {
            HomeRequest::Login { id, .. } => (Row::Login(id.clone()), self.step.is_some()),
            // The settings can be open when an earlier answer comes.
            _ => (Row::Last, self.step == Some(Step::Add)),
        };
        let here = here && self.at == row;
        let act = match to {
            HomeRequest::Login { act, .. } => Some(act),
            _ => None,
        };
        // The person waits for the numbers, and they are on this row.
        let stays = act == Some(&LoginAct::ReadAgain);
        let shares = matches!(act, Some(LoginAct::Share | LoginAct::KeepSeparate));
        match reply {
            HomeReply::Refused { why, say } if here && why == Refusal::InUse => {
                self.show(Some(Step::Remove(Some(say))));
            }
            HomeReply::Refused { say, .. } => {
                if here && !stays && row != Row::Last {
                    self.show(Some(Step::Menu));
                }
                return Did::And(Then::Say(say));
            }
            // The login's page says what it uses.
            _ if here && shares => self.show(Some(Step::Menu)),
            _ if here && !stays => self.back(),
            _ => {}
        }
        Did::Done
    }
}

/// A pane with rows for one login and none for a curve.
#[cfg(test)]
fn usage_pane(width: u16, now: Secs) -> Cx {
    Cx {
        width,
        rows: 20,
        focused: true,
        now,
        utc_offset: 0,
        pictures: false,
        room: Some(3),
        tall: false,
        foot: true,
        tiles: false,
        beside: None,
    }
}

// Trial 69. [usage.line]
#[test]
fn the_weekly_line_keeps_the_same_points_at_every_width() {
    let mut home = crate::sample::quiet();
    let thursday = 1_797_519_600;
    home.usage.outlook = Outlook::Spare {
        percent: 21,
        expires: thursday,
        several: false,
    };
    let part = Usage::default();
    home.usage.clients.clear();
    for width in [40, 60, 80] {
        let head = part.head(&home, &usage_pane(width, thursday - 30 * HOUR));
        let says = head.unwrap().rows(width, false, false)[0].text();
        assert_eq!(says, "◔ Usage  21% expires Thu 3pm");
    }
}

// Usage finding 7 and start finding 10. [usage.line] [usage.login]
#[test]
fn a_single_reading_shows_its_age_without_claiming_inactivity() {
    let mut home = crate::sample::quiet();
    home.usage.logins.truncate(1);
    home.usage.curve = None;
    home.usage.clients.clear();
    home.usage.outlook = Outlook::TooSoon { left: 59 };
    let login = &mut home.usage.logins[0];
    (login.week, login.day, login.speed, login.usual_speed) = (None, None, None, None);
    let now = crate::sample::NOW;
    login.read = Some(now - 120);
    let part = Usage::default();
    for width in [40, 60, 80] {
        let cx = usage_pane(width, now);
        let head = part.head(&home, &cx).unwrap();
        let says = head.rows(width, false, false)[0].text();
        assert_eq!(says, "◔ Usage  Usage last read 2m ago");
        let row = part
            .lines(&home, &cx)
            .into_iter()
            .find(|line| line.key == home.usage.logins[0].id)
            .unwrap()
            .text();
        assert!(row.contains("59%") && !row.contains("%/h"), "{row}");
        let preview = part.preview(&home.usage.logins[0].id, &home, &cx);
        assert!(preview.iter().any(|line| line.text().contains("2m ago")));
        assert!(!preview.iter().any(|line| {
            let text = line.text();
            text.contains("%/h") || text.contains("No usage")
        }));
    }
}

// Finding 4. [usage.line] [usage.login]
#[test]
fn the_row_shows_what_missions_keep_and_the_line_says_when_sessions_resume() {
    let mut home = crate::sample::quiet();
    let noon = 12 * HOUR;
    home.usage.logins.truncate(1);
    let login = &mut home.usage.logins[0];
    login.state = LoginState::Kept;
    login.read = Some(noon - LATE - 1);
    login.windows[0].left = 5;
    login.windows[0].resets = Some(noon + 4 * HOUR);
    home.usage.clients.clear();
    home.usage.outlook = Outlook::Depleted {
        at: noon,
        resets: Some(noon + 3 * HOUR),
        to_claim: 0,
    };
    for width in [40, 60, 80] {
        let cx = usage_pane(width, noon);
        let part = Usage::default();
        let says = part.head(&home, &cx).unwrap().rows(width, false, false);
        assert_eq!(says[0].text(), "◔ Usage  Sessions paused until 3pm");
        let row = part
            .lines(&home, &cx)
            .into_iter()
            .find(|line| line.key == home.usage.logins[0].id)
            .unwrap()
            .text();
        assert!(row.contains("5%") && row.contains("missions"), "{row}");
    }
    home.usage.logins[0].state = LoginState::Ready;
    home.usage.logins[0].windows[0].left = 12;
    home.usage.outlook = Outlook::Depleted {
        at: noon + HOUR,
        resets: Some(noon + 3 * HOUR),
        to_claim: 0,
    };
    assert_eq!(
        forecast::for_logins(&home.usage, noon, 0).unwrap(),
        "Sessions may pause 1pm–3pm"
    );
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
