// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The forecast line, and the logins under it in the order in which Vapor uses them.
//!
//! A login has one row: what is left, when that resets, and how fast it goes, or why nothing
//! can use it. In a pane with rows to spare it also has its five hours and a curve of its week.
//! Enter shows what can be done with it. What gets the login going again comes first.
//!
//! The last row adds a login and opens the settings, which take the place of the logins.

use crate::curve;
use crate::fit::Token;
use crate::forecast::{self, Lasts, about, until, when};
use crate::layout::is_blank;
use crate::run::Event;
use crate::settings::{self, Chosen, Item, List};
use crate::tiles;
use crate::view::{
    CellWidth, Code, Cx, Did, Foot, From, Head, Key, Line, Part, Piece, Stick, Tap, Then, Tone,
    age, cut, wrap,
};
use std::sync::{Arc, OnceLock, mpsc::Sender};
use vapor_core::ranking::RESERVE_ENDS_SECS;
use vapor_core::usage_outlook::{LATE, series};
use vapor_proto::home::{
    Change, Changed, Client, FIVE_HOURS, Files, Home, HomeReply, HomeRequest, Login, LoginAct,
    LoginState, Outlook, Refusal, Secs, Session, SessionState, Window,
};
use vapor_proto::pool_governor::LimitException;
use vapor_proto::settings::Settings;
use vapor_proto::{BasisPoints, HarnessQuotaHistory, QuotaMarkKind, QuotaWindowName};

/// A curve needs this many cells to say more than a bar, and a bar needs this many.
const CURVE: usize = 14;
const BAR: usize = 5;
/// A name has at least this many cells, so that the graphs of most lists line up.
const NAME: usize = 14;
const PERCENT: usize = 5;
/// From this width on, the curve of all logins stands beside a table of them. It has as many
/// rows as there are logins.
const WIDE: u16 = 80;
const TABLE: u16 = 46;
const BESIDE: u16 = 51;
const FEWEST: usize = 4;
/// Rows of the curve above the logins, at most.
const TALLEST: usize = 8;
/// Cells before what stands under a login.
const INDENT: u16 = 2;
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
    /// The list has the whole screen, because a small one has no room for more.
    whole: bool,
    /// The highlighted pill of that row. Without one it is the first.
    on: Option<Act>,
    /// The highlighted item of the settings. Without one it is the first.
    item: &'static str,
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
    Hold,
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
    Hold(Until),
    Add(Client),
    /// The next session runs on this login.
    Start,
    /// Leaves a question, with these words.
    Leave(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Until {
    AnHour,
    Morning,
    Resumed,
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

fn week(login: &Login) -> Option<&Window> {
    login.windows.first().filter(|window| window.only.is_none())
}

fn five_hours(login: &Login) -> Option<&Window> {
    login.windows.iter().find(|w| w.name == FIVE_HOURS)
}

/// The five-hour limit, when only that keeps the login from work.
fn short_limit(login: &Login) -> Option<&Window> {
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
fn late(login: &Login, now: Secs) -> Option<String> {
    let old = |read: &Secs| now.saturating_sub(*read) > LATE;
    let used = is_usable(login) || login.state == LoginState::Empty;
    let read = login.read.filter(old).filter(|_| used)?;
    Some(age(now, read))
}

/// Tenths of a percent in an hour. Nobody plans with more digits than this.
fn rate(tenths: u32) -> String {
    match tenths {
        0 => "none".into(),
        1..10 => "<1%/h".into(),
        _ => format!("{}%/h", (tenths + 5) / 10),
    }
}

/// The last word of a login's row: its speed, or why there is none.
fn last_word(login: &Login, now: Secs) -> (String, Tone) {
    let word = match &login.state {
        LoginState::SignedOut => return ("sign in".into(), Tone::Low),
        LoginState::OnHold { .. } => "on hold",
        LoginState::Parked => "parked",
        LoginState::Empty if short_limit(login).is_some() => "5h limit",
        LoginState::Empty if unread_limit(login) => "at limit",
        LoginState::Empty => "empty",
        LoginState::Unknown if login.trouble.is_some() => "see why",
        LoginState::Unknown => "not read",
        LoginState::Kept => "missions",
        LoginState::Ready => match (late(login, now), login.speed) {
            (Some(age), _) => return (format!("{age} old"), Tone::Dim),
            (_, None) => {
                let read = login.read.map(|at| match age(now, at).as_str() {
                    "now" => "read now".to_owned(),
                    ago => format!("{ago} ago"),
                });
                return (read.unwrap_or_default(), Tone::Dim);
            }
            (_, Some(0)) => "idle",
            (_, Some(tenths)) => return (rate(tenths), Tone::Text),
        },
    };
    (word.into(), Tone::Dim)
}

/// A free reset: one that waits for the person, or the last week of one that Vapor claims. Its
/// last day has to be in view, also on a phone.
fn offer(login: &Login, cx: &Cx) -> Option<String> {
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
            let fits = long.width() + usize::from(INDENT) <= usize::from(cx.width);
            if fits {
                long
            } else {
                format!("Free reset {by}")
            }
        }
        None => "Free reset on offer".into(),
    })
}

/// What is left, and what stops the login. One fact stands alone, and several are sentences.
fn summary(login: &Login, cx: &Cx) -> String {
    let when = |at| when(at, cx.now, cx.utc_offset);
    let until = |at| format!(" {}", until(at, cx.now, cx.utc_offset));
    let week = week(login);
    let late = late(login, cx.now);
    let left = week.map(|week| {
        let ago = late.as_ref().map(|age| format!(" {age} ago"));
        let resets = match week.resets {
            Some(at) => format!(", resets {}", when(at)),
            None if week.left == 100 => ", and the week starts at its first use".into(),
            None => String::new(),
        };
        format!("{}% left{}{resets}", week.left, ago.unwrap_or_default())
    });
    let expires = || {
        let week = week.filter(|week| week.left > 0)?;
        Some(format!("{}% expires {}", week.left, when(week.resets?)))
    };
    let says = match &login.state {
        LoginState::Ready => {
            let empty = week.and_then(|week| match forecast::limit(login, week, cx.now).lasts {
                Lasts::Until(at) if at > cx.now => Some(at),
                _ => None,
            });
            let empty = empty.map(|at| {
                let about = about(at, cx.now, cx.utc_offset);
                let word = if about.starts_with("in ") {
                    ""
                } else {
                    "about "
                };
                format!(", empty {word}{about}")
            });
            [left.map(|left| left + &empty.unwrap_or_default()), None]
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
                    let end = week.and_then(|week| week.resets).map(until);
                    let read = late.as_ref().map(|age| format!("Read {age} ago"));
                    [Some(format!("Empty{}", end.unwrap_or_default())), read]
                }
            }
        }
        LoginState::SignedOut => [Some("Signed out".into()), expires()],
        LoginState::OnHold { until: end, reason } => {
            let end = end.map_or_else(|| " until you resume it".into(), until);
            let why = match reason.trim().trim_end_matches('.') {
                "" => String::new(),
                why => format!(": {why}"),
            };
            [Some(format!("On hold{end}{why}")), expires()]
        }
        LoginState::Parked => {
            let one = "allows one sign-in at a time, and another one is active";
            [left, Some(format!("{} {one}", login.client.name()))]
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
        says.push_str(". No session moves here or away.");
    }
    Some(says)
}

/// What a login that was added in the last day shares, with the one thing to press.
fn shares(login: &Login, width: u16, cx: &Cx) -> Vec<Line> {
    let added = |change: &Change| change.what == Changed::Added && cx.now < change.at + DAY;
    let has_first = login.uses.as_ref().is_some_and(|uses| uses.first.is_some());
    let shares = has_first && files(login) == Some(Files::Shared);
    if !shares || !login.changed.as_ref().is_some_and(added) {
        return Vec::new();
    }
    let room = usize::from(width.saturating_sub(INDENT));
    let says = "Uses the instructions and tools of your first";
    let says = format!("{says} {} login", login.client.name());
    let tap = format!("separate {}", login.id);
    let pill = Piece::tap(Tone::Text, format!(" {SEPARATE} "), tap);
    if says.width() + 1 + pill.width() <= room {
        let says = Piece::new(Tone::Dim, says + " ");
        return vec![Line::new("", vec![says, pill])];
    }
    let mut lines = words(Tone::Dim, &says, room);
    lines.extend(in_rows(vec![pill], room, cx));
    lines
}

/// The words that a step asks with.
fn question(step: &Step, login: &Login, name: &str, home: &Home) -> String {
    match step {
        Step::Menu | Step::Add | Step::Settings => String::new(),
        Step::Share => match first(login, home) {
            Some(first) => format!(
                "Use the instructions and tools of {first}? Vapor keeps what {name} has of its own \
                 in the folder before-sharing, and sessions can move here and away."
            ),
            None => "Let sessions move here and away?".into(),
        },
        Step::Separate => {
            let stays = "No session moves here or away then";
            let then = match sharers(login, home).as_slice() {
                _ if files(login) == Some(Files::Shared) => {
                    format!("{stays}, and it gets its own instructions and tools back.")
                }
                [] => format!("{stays}."),
                [one] => format!("{stays}, and {one} gets its own instructions and tools back."),
                more => {
                    let more = series(more);
                    format!("{stays}, and {more} get their own instructions and tools back.")
                }
            };
            format!("Keep {name} separate? {then}")
        }
        Step::Hold => "A hold keeps new sessions off this login.".into(),
        Step::Claim => {
            let lost = week(login).map(|week| week.left).filter(|left| *left > 0);
            let lost = lost.map(|left| format!(", and the {left}% that is left is gone"));
            let lost = lost.unwrap_or_default();
            format!("Claim a reset? The week goes back to 100%{lost}.")
        }
        Step::Remove(None) => {
            format!("Remove {name}? Its sign-in and settings folder stay on this machine.")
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
    let mut facts: Vec<(&str, String)> = Vec::new();
    let others = login.windows.iter().skip(week(login).is_some().into());
    for window in others.filter(|window| !(has_curve && window.name == FIVE_HOURS)) {
        let resets = window.resets.map(|at| format!(", resets {}", when(at)));
        let left = match window.left {
            0 => "empty".into(),
            left => format!("{left}% left"),
        };
        facts.push((window.name.as_str(), left + &resets.unwrap_or_default()));
    }
    if let Some(recent) = login.speed {
        let says = match (recent, login.usual_speed) {
            (0, None) => "none in 3 hours".into(),
            (0, Some(0)) => "none in two days".into(),
            (_, None) => format!("{} over 3 hours", rate(recent)),
            (_, Some(usual)) => {
                let (recent, usual) = (rate(recent), rate(usual));
                format!("{recent} over 3 hours, {usual} over two days")
            }
        };
        facts.push(("Speed", says));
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
        facts.push(("Free reset", says));
    }
    let read = login.read.map_or_else(|| "not yet".into(), ago);
    let why = login.trouble.as_ref().map(|why| format!(". {why}."));
    facts.push(("Read", read + &why.unwrap_or_default()));
    if let Some(at) = login.sign_in_expires {
        facts.push(("Sign-in", format!("expires {}", when(at))));
    }
    if let Some(says) = uses(login, home) {
        facts.push(("Uses", says));
    }
    if let Some(change) = &login.changed {
        let what = match change.what {
            Changed::Added => "Added",
            Changed::Held => "Held",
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
        facts.push((what, format!("{}, by {by}", ago(change.at))));
    }
    let rows = facts.into_iter().flat_map(|(label, says)| {
        let rows = wrap(&says, width.saturating_sub(LABEL), 0).into_iter();
        let labels = std::iter::once(label.to_owned()).chain(std::iter::repeat(String::new()));
        labels.zip(rows).map(|(label, row)| {
            let label = Piece::new(Tone::Dim, format!("{label:<LABEL$}"));
            Line::new("", vec![label, Piece::new(Tone::Text, row)])
        })
    });
    rows.collect()
}

/// The sessions that run on this login.
fn sessions(login: &Login, home: &Home, width: usize, cx: &Cx) -> Vec<Line> {
    let on_it = |session: &&Session| {
        session.login.as_ref() == Some(&login.id) && session.state != SessionState::Closed
    };
    let row = |session: &Session| {
        let title = Piece::new(Tone::Text, format!(" {}", session.title));
        let age = age(cx.now, session.updated);
        let right = if width >= 60 {
            format!("{:<14}{age:>4}", tiles::model(session))
        } else {
            age
        };
        Line {
            tap: Some(Tap(format!("open {}", session.id))),
            right: vec![Piece::new(Tone::Dim, right)],
            ..Line::new("", vec![Piece::state(session.state), title])
        }
    };
    home.sessions.iter().filter(on_it).map(row).collect()
}

// ---- What can be done ----

/// What can be done with a login. What gets it going again comes first.
fn menu(login: &Login, now: Secs) -> Vec<Act> {
    let (held, signed_out) = match login.state {
        LoginState::OnHold { .. } => (true, false),
        LoginState::SignedOut => (false, true),
        _ => (false, false),
    };
    let unsure = login.state == LoginState::Unknown || late(login, now).is_some();
    let files = files(login);
    let separate = files == Some(Files::Separate);
    let has_first = login.uses.as_ref().is_some_and(|uses| uses.first.is_some());
    let first = match login.state {
        LoginState::SignedOut => Act::Do(LoginAct::SignIn),
        LoginState::OnHold { .. } => Act::Do(LoginAct::Resume),
        LoginState::Parked => Act::Do(LoginAct::MakeActive),
        LoginState::Empty if login.to_claim > 0 => Act::Show(Step::Claim),
        _ if unsure || login.trouble.is_some() => Act::Do(LoginAct::ReadAgain),
        LoginState::Ready if separate => Act::Start,
        _ => Act::Show(Step::Hold),
    };
    let rest = [
        // Vapor starts none here by itself.
        (separate && login.state == LoginState::Ready, Act::Start),
        (!held && !signed_out, Act::Show(Step::Hold)),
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
    let rest = rest.into_iter().filter(|(may, act)| *may && *act != first);
    let rest: Vec<_> = rest.map(|(_, act)| act).collect();
    [vec![first], rest].concat()
}

/// The next 9am on the wall that is at least an hour away.
fn morning(now: Secs, utc_offset: i32) -> Secs {
    let hours = |n: i64| n * HOUR.cast_signed();
    let from = now.cast_signed() + hours(1);
    let nine = hours(9) - i64::from(utc_offset);
    (from + (nine - from).rem_euclid(hours(24))).cast_unsigned()
}

/// Pills beside each other, in as many rows as they need. The space before the first word and
/// the one after the last stand in the margins. A thumb needs an empty row above each.
fn in_rows(pills: Vec<Piece>, width: usize, cx: &Cx) -> Vec<Line> {
    let thumbs = cx.narrow() && cx.room.is_none();
    let mut rows: Vec<(usize, Line)> = Vec::new();
    for pill in pills {
        let wide = pill.width();
        match rows.last_mut() {
            Some((used, line)) if *used + wide <= width => {
                line.left.extend([Piece::new(Tone::Text, "  "), pill]);
                *used += 2 + wide;
            }
            _ => rows.push((wide, Line::new("", vec![pill]))),
        }
    }
    let above = |line| [thumbs.then(Line::blank), Some(line)].into_iter().flatten();
    rows.into_iter().flat_map(|(_, line)| above(line)).collect()
}

/// Text in rows of their own.
fn words(tone: Tone, text: &str, width: usize) -> Vec<Line> {
    let rows = wrap(text, width, 0).into_iter();
    let rows = rows.filter(|_| !text.is_empty());
    rows.map(|row| Line::new("", vec![Piece::new(tone, row)]))
        .collect()
}

// ---- The list ----

/// Cells of the things in a login's row, from left to right.
#[derive(Debug, Clone, Copy)]
struct Cells {
    name: usize,
    /// The bar or the curve, when there is room for one.
    graph: usize,
    /// Space before the reset. A phone has no room for resets.
    before: Option<usize>,
    /// The reset, and the last word at the right edge.
    times: usize,
}

impl Cells {
    /// Of the whole row.
    fn width(&self) -> u16 {
        u16::try_from(self.name + self.graph + PERCENT + self.times).unwrap_or(u16::MAX)
    }

    fn of(width: u16, longest: usize, curves: bool) -> Self {
        let width = usize::from(width);
        let (before, times) = match width {
            44.. => (Some(2), 19),
            34.. => (Some(1), 17),
            _ => (None, 9),
        };
        let rest = width.saturating_sub(PERCENT + times);
        let least = if curves && rest >= NAME + CURVE {
            CURVE
        } else {
            BAR
        };
        let name = match rest.checked_sub(least) {
            Some(most) if most >= NAME => (longest + 1).clamp(NAME, most),
            _ => rest,
        };
        Self {
            name,
            graph: rest - name,
            before,
            times,
        }
    }

    /// A name, a graph, what is left, when that resets, and the last word.
    fn row(
        &self,
        (name, tone): (&str, Tone),
        graph: Option<Piece>,
        left: Option<(u8, Tone)>,
        resets: Option<Secs>,
        (last, last_tone): (String, Tone),
        cx: &Cx,
    ) -> Vec<Piece> {
        let name = cut(name, self.name.saturating_sub(1));
        let gap = " ".repeat(self.name.saturating_sub(name.width()));
        let (percent, percent_tone) = left.unzip();
        let percent = percent.map_or_else(String::new, |left| format!("{left}%"));
        let room = self.times.saturating_sub(last.width());
        let resets = self.before.zip(resets).and_then(|(before, at)| {
            let mut forms = [when, about].into_iter();
            let after = usize::from(!last.is_empty());
            forms.find_map(|form| {
                let words = " ".repeat(before) + &form(at, cx.now, cx.utc_offset);
                Some(words).filter(|words| words.width() + after <= room)
            })
        });
        let resets = resets.unwrap_or_default();
        vec![
            Piece::new(tone, name + &gap),
            graph.unwrap_or_else(|| Piece::new(Tone::Text, " ".repeat(self.graph))),
            Piece::new(
                percent_tone.unwrap_or(Tone::Dim),
                format!("{percent:>PERCENT$}"),
            ),
            Piece::new(Tone::Dim, format!("{resets:<room$}")),
            Piece::new(last_tone, last),
        ]
    }

    /// The row of a login, and a second one with its five hours where there is room.
    fn login(&self, login: &Login, name: &str, two: bool, cx: &Cx) -> Vec<Line> {
        let usable = is_usable(login);
        // Keep the label beside the percentage it describes, even with only one row.
        let kept_five = five_hours(login).filter(|five| {
            let held = |w: &Window| w.resets.is_none_or(|at| at > cx.now + RESERVE_ENDS_SECS);
            login.state == LoginState::Kept
                && held(five)
                && week(login).is_some_and(|w| !held(w) || five.left < w.left)
        });
        let all = kept_five.filter(|_| !two).or_else(|| week(login));
        let cells = u16::try_from(self.graph).unwrap_or(0);
        let has_curve = two && self.graph >= CURVE;
        let bar = all.filter(|_| cells > 0 && !has_curve);
        let bar = bar.map(|week| Piece::Bar {
            left: week.left,
            cells,
            pace: week
                .resets
                .filter(|_| usable && week.name != FIVE_HOURS)
                .map(|at| {
                    let rest = at.saturating_sub(cx.now).min(WEEK);
                    u8::try_from(rest * 100 / WEEK).unwrap_or(100)
                }),
        });
        let curve = has_curve.then(|| curve::small(login, (cells, 2)));
        let mut graphs = curve.unwrap_or_default().into_iter().chain(bar);
        let tone = if usable { Tone::Text } else { Tone::Dim };
        let mut last = last_word(login, cx.now);
        if login.state == LoginState::Kept && all.is_some() {
            let limit = if !two && kept_five.is_some() {
                "5h "
            } else {
                ""
            };
            last.0 = format!("{limit}for {}", last.0);
        }
        let second_label = (two && kept_five.is_some()).then(|| std::mem::take(&mut last.0));
        let first = self.row(
            (name, Tone::Text),
            graphs.next(),
            all.map(|week| (week.left, tone)),
            short_limit(login).or(all).and_then(|window| window.resets),
            last,
            cx,
        );
        if !two {
            return vec![Line::new("", first)];
        }
        let five = five_hours(login).filter(|five| five.left < 100);
        // A model with a week of its own stops before the others.
        let own = login.windows.iter().filter(|window| window.only.is_some());
        let own = own.min_by_key(|window| window.left);
        let own = own.filter(|own| all.is_none_or(|all| own.left < all.left));
        let own = own.map_or_else(String::new, |own| {
            let family = own.only.map_or("", |family| family.name());
            match own.left {
                0 => format!("{family} empty"),
                left => format!("{family} {left}%"),
            }
        });
        let second = self.row(
            (five.map_or("", |_| FIVE_HOURS), Tone::Dim),
            graphs.next(),
            five.map(|five| (five.left, Tone::Dim)),
            five.and_then(|five| five.resets),
            (second_label.unwrap_or(own), Tone::Dim),
            cx,
        );
        vec![Line::new("", first), Line::new("", second)]
    }
}

/// How much of the list the pane has room for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// One row for each login. In a wide column, the curve of all of them stands beside.
    One { beside: bool },
    /// Two rows and an empty one for each login, under a curve with this many rows.
    Two { curve: usize },
}

impl Form {
    /// The fullest one that fits, with this many rows under the logins. That depends on how many
    /// logins there are and never on how they are doing, so nothing moves by itself.
    fn of(home: &Home, last: usize, cx: &Cx) -> Self {
        let logins = &home.usage.logins;
        let known = home.usage.curve.is_some();
        let offers = logins.iter().filter(|login| offer(login, cx).is_some());
        let shares = logins.iter().map(|login| shares(login, cx.width, cx).len());
        // The forecast and an empty row stand above the logins.
        let rows = 2 + 3 * logins.len() + offers.count() + shares.sum::<usize>() + last;
        let spare = cx.room.and_then(|room| usize::from(room).checked_sub(rows));
        if known && cx.width >= WIDE && logins.len() >= FEWEST {
            return Self::One { beside: true };
        }
        match spare.filter(|_| !logins.is_empty()) {
            // The curve also needs a row for the days and an empty one.
            Some(spare) => Self::Two {
                curve: match spare.saturating_sub(2) {
                    rows if known && rows >= FEWEST => rows.min(TALLEST),
                    _ => 0,
                },
            },
            None => Self::One { beside: false },
        }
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

    fn rows(home: &Home) -> Vec<Row> {
        let logins = home.usage.logins.iter();
        let logins = logins.map(|login| Row::Login(login.id.clone()));
        logins.chain([Row::Last]).collect()
    }

    /// Looks for the highlighted login again. If it is gone, its neighbour takes over.
    fn find(&mut self, home: &Home) {
        let rows = Self::rows(home);
        if let Some(index) = rows.iter().position(|row| *row == self.at) {
            self.index = index;
        } else {
            self.go(home, self.index);
        }
    }

    fn go(&mut self, home: &Home, index: usize) {
        let mut rows = Self::rows(home);
        self.index = index.min(rows.len() - 1);
        let to = rows.swap_remove(self.index);
        if to != self.at {
            self.at = to;
            self.show(None);
        }
    }

    fn show(&mut self, step: Option<Step>) {
        self.step = step;
        self.on = None;
    }

    /// Shows what can be done with the highlighted login.
    fn unfold(&mut self, cx: &Cx) {
        if let Some(history) = &mut self.history {
            history.refresh();
        }
        self.show(Some(Step::Menu));
        self.whole = cx.room.is_none();
    }

    /// Back to the short list.
    fn close(&mut self) {
        self.show(None);
        self.whole = false;
    }

    /// The login that the highlight is on.
    fn chosen<'a>(&self, home: &'a Home) -> Option<&'a Login> {
        let Row::Login(id) = &self.at else {
            return None;
        };
        home.usage.logins.iter().find(|login| login.id == *id)
    }

    /// The pills of the last row.
    fn last(&self, home: &Home) -> Vec<Act> {
        if self.at == Row::Last && self.step == Some(Step::Add) {
            return [Client::Claude, Client::Codex, Client::Antigravity]
                .map(Act::Add)
                .into();
        }
        // An earlier daemon doesn't know these settings.
        let known = !home.settings.rows.is_empty();
        let settings = known.then_some(Act::Show(Step::Settings));
        [Act::Show(Step::Add)].into_iter().chain(settings).collect()
    }

    /// The pills of the highlighted row.
    fn pills(&self, home: &Home, cx: &Cx) -> Vec<Act> {
        let Some(login) = self.chosen(home) else {
            return self.last(home);
        };
        match &self.step {
            None | Some(Step::Add | Step::Settings) => Vec::new(),
            Some(Step::Menu) => menu(login, cx.now),
            Some(Step::Hold) => [Until::AnHour, Until::Morning, Until::Resumed]
                .map(Act::Hold)
                .into(),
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
    fn label(&self, act: &Act, login: &str, cx: &Cx) -> String {
        let waits = self.is_waiting(act, login);
        let words = match act {
            Act::Add(_) | Act::Do(LoginAct::SignIn | LoginAct::MakeActive) if waits => "Opening…",
            Act::Do(LoginAct::ReadAgain) if waits => "Reading…",
            Act::Do(LoginAct::ClaimReset) if waits => "Claiming…",
            Act::Show(Step::Hold) => "Hold…",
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
            Act::Do(LoginAct::MakeActive) => "Make active…",
            Act::Do(LoginAct::Share) => "Share",
            Act::Do(LoginAct::KeepSeparate) => SEPARATE,
            Act::Start => "New session",
            Act::Do(LoginAct::Remove { anyway: false }) => "Remove",
            Act::Do(LoginAct::Remove { anyway: true }) => "Remove anyway",
            Act::Show(Step::Menu) | Act::Do(LoginAct::Hold { .. }) => "",
            Act::Hold(Until::AnHour) => "For an hour",
            Act::Hold(Until::Resumed) => "Until you resume it",
            Act::Hold(Until::Morning) => {
                let nine = morning(cx.now, cx.utc_offset);
                return format!(" Until {} ", when(nine, cx.now, cx.utc_offset));
            }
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
        let pill = |(n, act)| {
            let tone = if on == Some(n) { Tone::On } else { tone };
            Piece::tap(
                tone,
                self.label(act, login, cx),
                format!("pill {n} {login}"),
            )
        };
        acts.iter().enumerate().map(pill).collect()
    }

    /// What the highlighted login shows under its row.
    fn under(&self, login: &Login, name: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        let Some(step) = &self.step else {
            return Vec::new();
        };
        let menu = *step == Step::Menu;
        // Beside a preview, that says the rest.
        let alone = menu && cx.beside.is_none();
        let room = usize::from(cx.width).saturating_sub(2);
        let mut lines = match (menu, alone) {
            (true, true) => words(Tone::Dim, &summary(login, cx), room),
            (true, false) => Vec::new(),
            (false, _) => words(Tone::Text, &question(step, login, name, home), room),
        };
        let id = Some(login.id.as_str());
        let pills = self.buttons(&self.pills(home, cx), id, Tone::Text, cx);
        lines.extend(in_rows(pills, room, cx));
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
            let sessions = sessions(login, home, room, cx);
            if !sessions.is_empty() {
                lines.push(Line::blank());
                lines.extend(sessions);
            }
        }
        lines
    }

    /// Every row of a login: one or two, a reset on offer, and what it shows when it is open.
    fn login(
        &self,
        login: &Login,
        name: &str,
        home: &Home,
        (cells, two): (Cells, bool),
        cx: &Cx,
    ) -> Vec<Line> {
        let here = self.at == Row::Login(login.id.clone());
        let unfolds = here && self.step.is_some();
        let mut lines = cells.login(login, name, two, cx);
        lines[0].marked = cx.focused && here;
        let offer = offer(login, cx);
        let offer = offer.map(|offer| Line::new("", vec![Piece::new(Tone::Text, offer)]));
        let under = if unfolds {
            self.under(login, name, home, cx)
        } else {
            shares(login, cells.width(), cx)
        };
        let under = offer.into_iter().chain(under);
        lines.extend(under.map(|line| Line {
            indent: INDENT,
            ..line
        }));
        for line in &mut lines {
            line.key.clone_from(&login.id);
            // An empty row belongs to the pill above it.
            if line.tap.is_none() && !is_blank(line) {
                line.tap = Some(Tap(format!("login {}", login.id)));
            }
        }
        // In the open list, a thumb has room.
        if two || unfolds || self.whole && cx.narrow() {
            lines.push(Line::blank());
        }
        lines
    }

    /// The row that adds a login and opens the settings.
    fn last_rows(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        let pills = self.buttons(&self.last(home), None, Tone::Dim, cx);
        let mut lines = in_rows(pills, cx.width.into(), cx);
        for line in &mut lines {
            line.key = "last".into();
        }
        if let Some(line) = lines.iter_mut().find(|line| !is_blank(line)) {
            line.marked = cx.focused && self.at == Row::Last;
        }
        lines
    }

    /// The settings with what the daemon has saved since.
    fn list(&self, home: &Home) -> List {
        let none = Chosen::default();
        let saved = self.saved.as_ref().map_or(&none, |(_, saved)| saved);
        List::of(&settings::ALL, &home.settings, saved)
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
        let list = self.list(home);
        let mut rows = Self::setting_rows(&list, cx);
        if let Some(at) = rows.at.get(self.item(&list.items)) {
            rows.lines[*at].marked = cx.focused;
        }
        rows.lines
    }

    /// Asks for the other value of a switch, or for this quality. The row shows it when the
    /// daemon has it.
    fn turn(&mut self, item: &Item) -> Did {
        let mut one = Chosen::default();
        one.turn(item);
        if one == Chosen::default() {
            return Did::Done;
        }
        self.ask(one.ask(std::slice::from_ref(item), false))
    }

    /// Like the list of the first run, but nothing waits for a button here.
    fn key_in_settings(&mut self, code: Code, home: &Home) -> Did {
        let items = self.list(home).items;
        let at = self.item(&items);
        let to = match code {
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
                return id.map_or(Did::Done, |id| Did::And(Then::StartOn(id)));
            }
            Act::Do(act) => act,
            Act::Hold(until) => LoginAct::Hold {
                until: match until {
                    Until::AnHour => Some(cx.now + HOUR),
                    Until::Morning => Some(morning(cx.now, cx.utc_offset)),
                    Until::Resumed => None,
                },
            },
        };
        let id = self.chosen(home).map(|login| login.id.clone());
        id.map_or(Did::Done, |id| self.ask(HomeRequest::Login { id, act }))
    }
}

impl Part for Usage {
    fn head(&self, _: &Home, _: &Cx) -> Option<Head> {
        if self.step == Some(Step::Settings) {
            // There is no button under them, so the heading says how they work.
            let now = Token::new(Tone::Dim, "Changes apply at once").or(10, "");
            let head = settings::head("Settings", "Esc close");
            return Some(head.left(vec![now]).tap("close"));
        }
        None
    }

    fn foot(&self, home: &Home, cx: &Cx) -> Foot {
        if self.step == Some(Step::Settings) {
            let list = self.list(home);
            let item = list.items.get(self.item(&list.items));
            let short = Self::setting_rows(&list, cx).short;
            return item.map_or_else(Foot::default, |item| item.foot(short, cx));
        }
        Foot::default()
    }

    fn lines(&self, home: &Home, cx: &Cx) -> Vec<Line> {
        if self.step == Some(Step::Settings) {
            return self.settings(home, cx);
        }
        let usage = &home.usage;
        let Some(says) = forecast::for_logins(usage, cx.now, cx.utc_offset) else {
            return Vec::new();
        };
        let says = forecast::within(says, usize::from(cx.width));
        let tone = match usage.outlook {
            Outlook::NoneUsable => Tone::Low,
            _ => Tone::Title,
        };
        let mut top = Line::new("usage", vec![Piece::new(tone, says)]);
        top.stick = Stick::Top;
        top.tap = self.whole.then(|| Tap("close".into()));
        let mut lines = vec![top, Line::blank()];

        let last = self.last_rows(home, cx);
        let form = Form::of(home, last.len(), cx);
        let two = matches!(form, Form::Two { .. });
        let beside = form == Form::One { beside: true };
        let width = if beside { TABLE } else { cx.width };
        let curve = |size| {
            let curve = usage.curve.iter();
            curve.flat_map(move |curve| curve::all(curve, size, cx.utc_offset))
        };
        if let Form::Two { curve: rows @ 1.. } = form {
            let rows = curve((cx.width, rows as u16));
            lines.extend(rows.map(|piece| Line::new("", vec![piece])));
            lines.push(Line::blank());
        }
        let logins = &usage.logins;
        let names: Vec<_> = logins.iter().map(|login| name(login, logins)).collect();
        let longest = names.iter().map(|name| name.width()).max().unwrap_or(0);
        let form = (Cells::of(width, longest, two), two);
        for (login, name) in logins.iter().zip(&names) {
            lines.extend(self.login(login, name, home, form, cx));
        }
        // What an open login says takes the place of the curve.
        if beside && (self.step.is_none() || self.at == Row::Last) {
            let size = (cx.width - BESIDE, logins.len() as u16);
            for (line, piece) in lines[1..].iter_mut().zip(curve(size)) {
                line.right = vec![piece];
            }
        }
        // These aren't actions of the login above them.
        if ![lines.last(), last.first()]
            .into_iter()
            .flatten()
            .any(is_blank)
        {
            lines.push(Line::blank());
        }
        lines.extend(last);
        lines
    }

    fn key(&mut self, key: Key, home: &Home, cx: &Cx) -> Did {
        if key.ctrl || key.alt {
            return Did::Pass;
        }
        if self.step == Some(Step::Settings) {
            return self.key_in_settings(key.code, home);
        }
        self.find(home);
        let last = Self::rows(home).len() - 1;
        let pills = self.pills(home, cx);
        let on = self.on(&pills);
        // A question goes back to the pill that asked it.
        let asks = !matches!(self.step, None | Some(Step::Menu | Step::Add));
        match key.code {
            Code::Up if self.index == 0 => return Did::Pass,
            Code::Down if self.index == last => return Did::Pass,
            Code::Up => self.go(home, self.index - 1),
            Code::Down => self.go(home, self.index + 1),
            Code::Home | Code::PageUp if self.whole => self.go(home, 0),
            Code::End | Code::PageDown if self.whole => self.go(home, last),
            Code::Enter => match pills.get(on) {
                Some(act) => return self.carry_out(act.clone(), home, cx),
                None => self.unfold(cx),
            },
            Code::Right if on + 1 < pills.len() => self.on = Some(pills[on + 1].clone()),
            Code::Right if self.step.is_some() => {}
            // In a wide pane, Right goes on to the sessions beside this.
            Code::Right if pills.is_empty() && !cx.tiles => self.unfold(cx),
            Code::Left if on > 0 => self.on = Some(pills[on - 1].clone()),
            Code::Left | Code::Esc if asks => {
                let from = self.step.take();
                self.step = Some(Step::Menu);
                self.on = from.map(|step| match step {
                    Step::Remove(_) => Act::Show(Step::Remove(None)),
                    step => Act::Show(step),
                });
            }
            Code::Left if self.step.is_some() => self.show(None),
            Code::Left | Code::Esc if self.step.is_some() || self.whole => self.close(),
            _ => return Did::Pass,
        }
        Did::Done
    }

    fn tap(&mut self, tap: &Tap, home: &Home, cx: &Cx) -> Did {
        let (what, of) = tap.0.split_once(' ').unwrap_or((&tap.0, ""));
        match what {
            "open" => {
                return Did::And(Then::Ask(HomeRequest::Open {
                    session: of.into(),
                    from: None,
                }));
            }
            "close" if self.step == Some(Step::Settings) => self.leave_settings(),
            "close" => self.close(),
            "separate" => {
                (self.at, self.step) = (Row::Login(of.into()), None);
                self.find(home);
                return self.carry_out(Act::Do(LoginAct::KeepSeparate), home, cx);
            }
            "login" => {
                let again = self.at == Row::Login(of.into()) && self.step.is_some();
                self.at = Row::Login(of.into());
                self.find(home);
                if again {
                    self.close();
                } else {
                    self.unfold(cx);
                }
            }
            "pill" => {
                let (n, id) = of.split_once(' ').unwrap_or((of, ""));
                let row = match id {
                    "" => Row::Last,
                    id => Row::Login(id.into()),
                };
                if row != self.at {
                    self.at = row;
                    self.show(None);
                    self.find(home);
                }
                let pills = self.pills(home, cx);
                let act = n.parse().ok().and_then(|n: usize| pills.get(n).cloned());
                self.on.clone_from(&act);
                return act.map_or(Did::Done, |act| self.carry_out(act, home, cx));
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

    fn enter(&mut self, from: From, home: &Home, _cx: &Cx) {
        match from {
            From::Above => self.go(home, 0),
            From::Below => self.go(home, usize::MAX),
        }
    }

    fn leave(&mut self) {
        self.close();
    }

    fn open(&self) -> bool {
        self.whole || self.step == Some(Step::Settings)
    }

    fn changed(&mut self, home: &Home, _cx: &Cx) {
        self.find(home);
        self.saved.take_if(|(was, _)| *was != home.settings);
        // The last login went away, or an earlier daemon answers.
        let gone = home.usage.outlook == Outlook::NotSetUp || home.settings.rows.is_empty();
        if gone && self.step == Some(Step::Settings) {
            self.close();
        }
    }

    fn preview(&self, key: &str, home: &Home, cx: &Cx) -> Vec<Line> {
        let logins = &home.usage.logins;
        let Some(login) = logins.iter().find(|login| login.id == key) else {
            return Vec::new();
        };
        let width = usize::from(cx.width);
        let title = Piece::new(Tone::Title, name(login, logins));
        let plan = login
            .plan
            .as_deref()
            .map(|plan| Piece::new(Tone::Dim, plan));
        let mut lines = vec![Line {
            tap: Some(Tap(format!("login {key}"))),
            ..Line::new("", vec![title]).right(plan.into_iter().collect())
        }];
        lines.extend(words(Tone::Dim, &summary(login, cx), width));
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
        let sessions = sessions(login, home, width, cx);
        if !sessions.is_empty() {
            lines.push(Line::blank());
            lines.extend(sessions);
        }
        for line in &mut lines {
            line.key = key.into();
        }
        lines
    }

    fn reply_to(&mut self, to: &HomeRequest, reply: HomeReply, home: &Home, _cx: &Cx) -> Did {
        self.waits.retain(|request| request != to);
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
            _ if here && !stays => self.close(),
            _ => {}
        }
        Did::Done
    }
}

#[cfg(test)]
fn usage_pane(width: u16, now: Secs) -> Cx {
    Cx {
        width,
        rows: 20,
        focused: true,
        now,
        utc_offset: 0,
        room: None,
        tall: false,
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
    for width in [40, 60, 80] {
        let lines = part.lines(&home, &usage_pane(width, thursday - 30 * HOUR));
        assert_eq!(lines[0].text(), "21% expires Thu 3pm");
    }
}

// Usage finding 7 and start finding 10. [usage.line] [usage.login]
#[test]
fn a_single_reading_shows_its_age_without_claiming_inactivity() {
    let mut home = crate::sample::quiet();
    home.usage.logins.truncate(1);
    home.usage.curve = None;
    home.usage.outlook = Outlook::TooSoon { left: 59 };
    let login = &mut home.usage.logins[0];
    (login.week, login.day, login.speed, login.usual_speed) = (None, None, None, None);
    let now = crate::sample::NOW;
    login.read = Some(now - 120);
    let part = Usage::default();
    for width in [40, 60, 80] {
        let cx = usage_pane(width, now);
        let lines = part.lines(&home, &cx);
        assert_eq!(lines[0].text(), "Usage last read 2m ago");
        assert!(lines[2].text().contains("2m ago"));
        let preview = part.preview(&home.usage.logins[0].id, &home, &cx);
        assert!(preview.iter().any(|line| line.text().contains("2m ago")));
        assert!(!preview.iter().any(|line| line.text().contains("Speed")));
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
    home.usage.outlook = Outlook::Depleted {
        at: noon,
        resets: Some(noon + 3 * HOUR),
        to_claim: 0,
    };
    for width in [40, 60, 80] {
        let cx = usage_pane(width, noon);
        let lines = Usage::default().lines(&home, &cx);
        assert_eq!(lines[0].text(), "Sessions paused until 3pm");
        assert!(lines[2].text().contains("5%"));
        assert!(lines[2].text().contains("for missions"));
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
        "Sessions pause 1pm, back 3pm"
    );
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
