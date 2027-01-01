// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! A bar shows what is left of a login, and a few words say what comes next for it. Its speed
//! and its working agents stand at the right edge. Every column keeps its place while values
//! change. Short panes use the same order and spell out the agent count on each row.
//!
//! ```text
//! Login                             Rate Agents
//! Cld ale ━━╾───── empty ~4pm       12%/h        4
//!     kim ━━━━━━━━ next up                       0
//!     2×0 ──────── ready Thu 9am                 0
//! ```

use super::head::{half, without_hour};
use super::{back, five_hours, is_usable, late, limit, rate, short_limit, unread_limit, week};
use crate::fit::{self, Token};
use crate::forecast::{self, Lasts, Limit};
use crate::view::{Cx, Line, Piece, Stick, Tone};
use vapor_proto::home::{Changed, Client, ClientUse, Login, LoginState, Secs};

/// Under this share, the five hours have a row of their own.
const SHORT: u8 = 15;
const WEEK: Secs = 7 * 24 * 3_600;
/// The cells for the words about a login.
const LONG: u8 = 15;

// What has the lowest rank gives way first. The count and the reason why a login can't take
// work stay as long as possible.
/// `empty ~Sat 11am` becomes `empty Sat`.
const STATUS: u8 = 4;
const RATE: u8 = 7;
const CLIENT: u8 = 11;
/// What is left as a number takes the place of the bar and the status.
const BRIEF: u8 = 15;
const COUNT_ONLY: u8 = 16;
const COUNT: u8 = 17;
/// The cells of the bar, from 12 on. When something else gives way, it can use those again.
const BAR: [(u8, u16); 15] = [
    (1, 10),
    (2, 8),
    (3, 6),
    (STATUS, 10),
    (5, 8),
    (6, 6),
    (RATE, 10),
    (8, 8),
    (9, 6),
    (10, 4),
    (CLIENT, 6),
    (12, 4),
    (13, 3),
    (14, 2),
    (BRIEF, 0),
];

/// The client's name in this many cells: in full, in six, or in three.
pub(crate) const fn client(client: Client, cells: usize) -> &'static str {
    match (cells, client) {
        (11.., client) => client.name(),
        (6.., Client::Claude) => "Claude",
        (6.., Client::Codex) => "Codex",
        (4.., Client::Grok) => "Grok",
        (_, Client::Grok) => "Grk",
        (6.., Client::Antigravity) => "Antgrv",
        (6.., Client::OpenCode) => "OpnCde",
        (_, Client::Claude) => "Cld",
        (_, Client::Codex) => "Cdx",
        (_, Client::Antigravity) => "Agy",
        (_, Client::OpenCode) => "Opn",
    }
}

/// The cells of the client's icon, or of its name, in a list of this width.
const fn tag(width: u16, cx: &Cx) -> u16 {
    match width {
        31.. if cx.pictures => 2,
        31.. => 3,
        _ => 0,
    }
}

/// Cells before what stands under a login, so that it begins where the three letters do.
pub(super) const fn indent(width: u16, cx: &Cx) -> u16 {
    match tag(width, cx) {
        0 => 0,
        cells => cells + 1,
    }
}

/// Nothing is left of the login's week. Several of a client in a row share one, unless a free
/// reset waits for the person.
pub(super) fn is_empty(login: &Login) -> bool {
    let gone = week(login).is_some_and(|week| week.left == 0);
    login.state == LoginState::Empty && gone && (login.to_claim == 0 || login.claims_itself)
}

/// Vapor would pick this login next.
fn is_next(login: &Login, clients: &[ClientUse]) -> bool {
    let mut own = clients.iter().filter(|of| of.client == login.client);
    own.any(|of| of.next.as_ref() == Some(&login.id))
}

/// How much the row of these logins matters where not all of them fit. The lowest comes first.
pub(super) fn level(group: &[Login], clients: &[ClientUse]) -> u8 {
    let Some(login) = group.first() else {
        return u8::MAX;
    };
    match login.state {
        _ if group.iter().any(|login| login.agents() > 0) => 0,
        _ if is_next(login, clients) => 1,
        // The person can do something about these.
        LoginState::SignedOut | LoginState::Unknown => 2,
        LoginState::Empty if !is_empty(login) => 2,
        LoginState::Ready => 3,
        LoginState::Kept | LoginState::OnHold { .. } | LoginState::Parked => 4,
        LoginState::Empty => 5,
    }
}

/// The five hours of a login that can work, when they end before their reset or have little
/// left. At the limit itself, the login's own row says it and until when.
fn tight(login: &Login, now: Secs) -> Option<Limit<'_>> {
    // Without a week, the login's own row shows them.
    let five = week(login).and(five_hours(login));
    let five = five.filter(|_| is_usable(login))?;
    let limit = forecast::limit(login, five, now);
    (five.left < SHORT || matches!(limit.lasts, Lasts::Until(_))).then_some(limit)
}

/// The rows of a group in the list: its own, and one for a tight five hours.
pub(super) fn count(group: &[Login], now: Secs) -> usize {
    match group {
        [login] => 1 + usize::from(tight(login, now).is_some()),
        _ => 1,
    }
}

/// Why work can't go to a login, in at most eight cells, or how old its reading is.
fn reason(login: &Login, now: Secs) -> Option<(String, Tone)> {
    let (word, tone) = match login.state {
        LoginState::SignedOut => ("sign in", Tone::Low),
        LoginState::OnHold { .. } => ("paused", Tone::Caution),
        LoginState::Parked
            if login.antigravity.and_then(|agy| agy.slot)
                == Some(vapor_proto::ExclusiveSlotState::Switching) =>
        {
            ("changing", Tone::Quiet)
        }
        LoginState::Parked => ("standby", Tone::Quiet),
        LoginState::Kept => ("missions", Tone::Quiet),
        LoginState::Empty if short_limit(login).is_some() => ("5h limit", Tone::Caution),
        LoginState::Empty if unread_limit(login) => ("at limit", Tone::Caution),
        LoginState::Empty => ("empty", Tone::Low),
        LoginState::Unknown if login.trouble.is_some() => ("see why", Tone::Caution),
        LoginState::Unknown => ("not read", Tone::Quiet),
        LoginState::Ready => {
            return late(login, now).map(|age| (format!("{age} old"), Tone::Caution));
        }
    };
    Some((word.into(), tone))
}

/// What comes next for a login. The words need at most 15 cells, and the short ones nine.
#[derive(Debug)]
struct Status {
    tone: Tone,
    long: String,
    short: String,
}

impl Status {
    fn new(tone: Tone, [long, short]: [String; 2]) -> Self {
        Self { tone, long, short }
    }

    fn none() -> Self {
        Self::new(Tone::Dim, Default::default())
    }

    /// When these logins are empty, how far they last, when the first one is back, or why
    /// they can't take work. A login that nothing uses and nothing stops has no words.
    fn of(group: &[Login], clients: &[ClientUse], cx: &Cx) -> Self {
        let Some(login) = group.first() else {
            return Self::none();
        };
        let resets = group.iter().filter_map(reset).min();
        if login.state == LoginState::Empty
            && let Some(at) = resets.filter(|at| *at > cx.now)
        {
            return Self::new(Tone::Text, returns(at, cx));
        }
        if let Some((short, tone)) = reason(login, cx.now) {
            let long = match login.state {
                LoginState::OnHold { .. } => {
                    let held = login.changed.as_ref().filter(|c| c.what == Changed::Held);
                    match held {
                        Some(c) if c.by.is_some() => "paused by agent",
                        Some(_) => "paused by you",
                        None => "paused in Vapor",
                    }
                    .into()
                }
                LoginState::Kept => format!("for {short}"),
                LoginState::Ready => format!("read {}", short.replace("old", "ago")),
                _ => short.clone(),
            };
            return Self::new(tone, [long, short]);
        }
        let same = |words: &str| [words.to_owned(), words.to_owned()];
        let works = login.agents() > 0 || login.speed.is_some_and(|speed| speed > 0);
        match limit(login).map(|window| forecast::limit(login, window, cx.now).lasts) {
            // The last reading says so before the client itself does.
            Some(Lasts::Empty(Some(at))) => Self::new(Tone::Text, returns(at, cx)),
            Some(Lasts::Empty(None)) => Self::new(Tone::Low, same("empty")),
            Some(Lasts::Until(at)) if works => Self::new(Tone::Text, estimate("empty", at, cx)),
            Some(Lasts::PastReset) if works => Self::new(Tone::Quiet, reaches(resets, cx)),
            _ if login.antigravity.is_some_and(|agy| agy.default) => {
                Self::new(Tone::Text, same("default"))
            }
            _ if is_next(login, clients) => Self::new(Tone::Text, same("next up")),
            _ if login.antigravity.is_some_and(|agy| agy.slot.is_none()) => {
                Self::new(Tone::Quiet, same("private"))
            }
            _ => Self::none(),
        }
    }

    /// The same for the five hours of a login. Their reset is so close that it needs no day.
    fn of_five(five: &Limit<'_>, cx: &Cx) -> Self {
        if let Lasts::Until(at) = five.lasts {
            return Self::new(Tone::Text, estimate("empty", at, cx));
        }
        let resets = five.window.resets.filter(|at| *at > cx.now);
        resets.map_or_else(Self::none, |at| {
            let at = forecast::clock(at, cx.now, cx.utc_offset);
            let at = at.rsplit(' ').next().unwrap_or_default();
            Self::new(Tone::Quiet, [format!("resets {at}"), at.to_owned()])
        })
    }

    /// Without a bar, the reading takes the place of these words.
    fn token(self, brief: Piece) -> Token {
        Token::new(self.tone, self.long)
            .cells(LONG.into())
            .or(STATUS, self.short)
            .cells(9)
            .or_piece(BRIEF, brief)
            .or(COUNT_ONLY, "")
    }
}

/// An estimated time, to the hour: `Sat 11am`, `4pm`, `in 44m`, or `3 Jan`.
fn roughly(at: Secs, cx: &Cx) -> String {
    match at.saturating_sub(cx.now) {
        WEEK.. => forecast::day(at, cx.utc_offset),
        _ => forecast::about(at, cx.now, cx.utc_offset),
    }
}

/// Keep the event even when the day and hour don't both fit.
pub(super) fn estimate(event: &str, at: Secs, cx: &Cx) -> [String; 2] {
    let time = roughly(at, cx);
    match time.strip_prefix("in ") {
        Some(minutes) => [format!("{event} {time}"), format!("{event} {minutes}")],
        None => {
            let short = if at.saturating_sub(cx.now) >= WEEK {
                format!("{} left", forecast::roughly(at - cx.now))
            } else {
                format!("{event} {}", half(without_hour(&time)))
            };
            [format!("{event} ~{time}"), short]
        }
    }
}

/// The short column has nine cells. Keep the event and the scheduled
/// day. A date more than a week away has room only for the date.
fn scheduled(verb: &str, at: Secs, label: &str, cx: &Cx) -> String {
    let time = roughly(at, cx);
    if at.saturating_sub(cx.now) >= WEEK {
        return time;
    }
    let day = |at| forecast::day(at, cx.utc_offset);
    let word = if let Some(minutes) = time.strip_prefix("in ") {
        minutes
    } else if day(at) == day(cx.now) {
        time.rsplit(' ').next().unwrap_or(&time)
    } else {
        without_hour(label)
    };
    let word = if word.len() > 3 { half(word) } else { word };
    format!("{verb} {word}")
}

/// `ready Mon 7pm` and `ready Mon`, or `ready 7:30pm` and `ready 8pm` today.
pub(super) fn returns(at: Secs, cx: &Cx) -> [String; 2] {
    let time = forecast::when(at, cx.now, cx.utc_offset);
    let room = usize::from(LONG) - "ready ".len();
    let label = if time.len() > room {
        half(&time)
    } else {
        &time
    };
    // A two-digit hour with minutes needs one more cell on the next day.
    let long = if label.len() > room
        && let Some((day, hour)) = label.split_once(' ')
    {
        format!("ready {day:.2} {hour}")
    } else {
        format!("ready {label}")
    };
    [long, scheduled("ready", at, &time, cx)]
}

/// At this speed the login reaches its reset. Use the scheduled day,
/// since rounding to the nearest hour can change it. [usage.login]
fn reaches(resets: Option<Secs>, cx: &Cx) -> [String; 2] {
    let Some(at) = resets.filter(|at| *at > cx.now) else {
        return Default::default();
    };
    let time = forecast::when(at, cx.now, cx.utc_offset);
    let day = forecast::clock(at, cx.now, cx.utc_offset);
    let reset = if time.starts_with("in ") || !time.contains(' ') {
        &time
    } else {
        without_hour(&day)
    };
    [format!("resets {reset}"), scheduled("reset", at, &day, cx)]
}

pub(super) fn speed(login: &Login, now: Secs) -> Option<String> {
    login
        .speed
        .filter(|s| *s > 0 && login.state == LoginState::Ready && late(login, now).is_none())
        .map(rate)
}

fn count_tone(n: u64) -> Tone {
    if n == 0 { Tone::Dim } else { Tone::Text }
}

pub(super) fn count_label(login: &Login) -> Piece {
    let n = u64::from(login.agents());
    Piece::new(count_tone(n), labeled(n, login.agents.is_some()))
}

fn labeled(n: u64, agents: bool) -> String {
    let noun = if agents { "agent" } else { "session" };
    let plural = if n == 1 { "" } else { "s" };
    format!("{n} {noun}{plural}")
}

/// The time work can resume takes precedence over the ordinary reset when the
/// five-hour limit alone is empty.
pub(super) fn reset(login: &Login) -> Option<Secs> {
    if unread_limit(login) {
        return None;
    }
    match short_limit(login) {
        Some(five) => five.resets,
        None => back(login),
    }
}

pub(super) fn reset_tone(login: &Login) -> Tone {
    if login.state == LoginState::Empty {
        Tone::Text
    } else {
        Tone::Quiet
    }
}

/// What is left of a login, or why nothing can use it, for a place without a bar.
pub(super) fn brief(login: &Login, now: Secs) -> Token {
    Token::of(brief_reading(login, now))
}

fn brief_reading(login: &Login, now: Secs) -> Piece {
    if let Some((word, tone)) = reason(login, now) {
        return Piece::new(tone, word);
    }
    let left = limit(login).map(|limit| format!("{}%", limit.left));
    Piece::new(Tone::Text, left.unwrap_or_default())
}

/// A bar of this much, in this color.
fn bar(left: u8, tone: Tone) -> Token {
    let piece = |cells| match cells {
        0 => Piece::new(Tone::Dim, ""),
        cells => Piece::Bar { left, cells, tone },
    };
    BAR.into_iter()
        .fold(Token::of(piece(12)), |bar, (rank, cells)| {
            bar.or_piece(rank, piece(cells))
        })
}

fn rate_cell(tone: Tone, value: impl Into<String>) -> Token {
    Token::new(tone, value).cells(5).ends().or(RATE, "")
}

fn count_cell(group: &[Login], columns: bool, agents: bool) -> Token {
    let value = |l: &Login| if agents { l.agents() } else { l.sessions };
    let count: u64 = group.iter().map(value).map(u64::from).sum();
    let tone = count_tone(count);
    if columns {
        Token::new(tone, count.to_string()).cells(if agents { 6 } else { 8 })
    } else {
        Token::new(tone, labeled(count, agents)).cells(if agents { 9 } else { 11 })
    }
    .ends()
    .or(COUNT, "")
}

/// Both ends of a row in one, because the curve can stand at the right of it.
fn joined(mut left: Vec<Piece>, right: Vec<Piece>, width: u16) -> Line {
    if !right.is_empty() {
        let used: usize = left.iter().chain(&right).map(Piece::width).sum();
        let rest = usize::from(width).saturating_sub(used);
        left.push(Piece::new(Tone::Dim, " ".repeat(rest)));
        left.extend(right);
    }
    Line::new("", left)
}

/// Fit the headings with the readings. A column and its label give way together, and the one
/// for the rates has no label while there are none. Without a spare row,
/// spell out the count on every login instead.
pub(super) fn list(
    groups: &[&[Login]],
    clients: &[ClientUse],
    width: u16,
    columns: bool,
    cx: &Cx,
) -> (Option<Line>, Vec<(usize, Line)>) {
    let cells = usize::from(tag(width, cx));
    let mut rows = Vec::new();
    // Earlier daemons know only open sessions. Never add those to a
    // working agent count or display them under an Agents heading.
    let mut logins = groups.iter().copied().flatten();
    let agents = logins.clone().all(|login| login.agents.is_some());
    if columns {
        let rates = logins.any(|login| speed(login, cx.now).is_some());
        let title = if agents { "Agents" } else { "Sessions" };
        let count = Token::new(Tone::Dim, title).ends().or(COUNT, "");
        let rate = rate_cell(Tone::Dim, if rates { "Rate" } else { "" });
        rows.push((Vec::new(), vec![rate, count]));
    }
    let mut of = Vec::new();
    for (n, group) in groups.iter().enumerate() {
        let [login, others @ ..] = group else {
            continue;
        };
        let before = n.checked_sub(1).map(|before| groups[before][0].client);
        let client = match before {
            _ if cells == 0 => Token::none(),
            Some(before) if before == login.client => Token::none(),
            _ if cx.pictures => crate::tiles::client_mark(login.client),
            _ => Token::new(Tone::Quiet, client(login.client, cells)),
        };
        let letters = match others {
            [] => crate::ends::code(login),
            _ => format!("{}×0", group.len()),
        };
        let left = limit(login).map(|limit| limit.left);
        // A held or signed-out login can have a full bar but cannot take work.
        let color = left
            .filter(|_| is_usable(login) || is_empty(login))
            .map_or(Tone::Dim, Tone::Remaining);
        // Fit the actual codes and counts. A group such as 10×0 and a
        // three-digit count both need more space than an ordinary row.
        rows.push((
            vec![
                client.cells(cells).or(CLIENT, ""),
                Token::new(Tone::Text, letters).cells(3),
                left.map_or_else(Token::none, |left| bar(left, color)),
                Status::of(group, clients, cx).token(brief_reading(login, cx.now)),
            ],
            vec![
                rate_cell(Tone::Quiet, speed(login, cx.now).unwrap_or_default()),
                count_cell(group, columns, agents),
            ],
        ));
        of.push(n);
        let Some(five) = tight(login, cx.now).filter(|_| others.is_empty()) else {
            continue;
        };
        let left = five.window.left;
        rows.push((
            vec![
                Token::none(),
                Token::new(Tone::Quiet, "↳5h"),
                bar(left, Tone::Remaining(left)),
                Status::of_five(&five, cx).token(Piece::new(Tone::Text, format!("{left}%"))),
            ],
            Vec::new(),
        ));
        of.push(n);
    }
    // One cell between the two ends is enough, as between any other two columns.
    let mut rows = fit::table(rows, width + 1).into_iter();
    let header = if columns { rows.next() } else { None }.map(|line| {
        let label = vec![Piece::new(Tone::Dim, "Login")];
        Line {
            stick: Stick::Heading,
            ..joined(label, line.right, width)
        }
    });
    let rows = rows.map(|line| joined(line.left, line.right, width));
    (header, of.into_iter().zip(rows).collect())
}
