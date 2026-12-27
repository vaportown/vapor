// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Every reading keeps its column while values change. Short panes use the
//! same order and spell out the session count on each row.
//!
//! ```text
//!     Login        Left Forecast Resets   Rate Sessions
//! Cld ale  ━━╾────  21% ~1h 40m  Mon 11p 12%/h        4
//!     kim  ━━━━━━━ 100% next     Mon 1p               0
//!     2×0  ───────   0% empty    Thu 9a               0
//! ```

use super::{back, five_hours, is_usable, late, limit, rate, short_limit, unread_limit, week};
use crate::fit::{self, Token};
use crate::forecast::{self, Lasts, Limit};
use crate::view::{Cx, Line, Piece, Tone};
use vapor_proto::home::{Client, ClientUse, Login, LoginState, Secs};

/// Under this share, the five hours have a row of their own.
const SHORT: u8 = 15;
const DAY: Secs = 24 * 3_600;

// Keep the count and the reason a login can't take work as long as possible.
const MINUTES: u8 = 1;
const HALF: u8 = 3;
const SHORT_ID: u8 = 11;
const RATE: u8 = 12;
const RESET: u8 = 15;
const ID: u8 = 18;
const CLIENT: u8 = 19;
const BRIEF: u8 = 20;
const COUNT_ONLY: u8 = 21;
const COUNT: u8 = 22;
// After a column drops out, the bar can use its cells again.
const BAR: [(u8, u16); 14] = [
    (2, 14),
    (4, 12),
    (5, 10),
    (6, 8),
    (7, 6),
    (8, 4),
    (9, 3),
    (10, 2),
    (RATE, 6),
    (13, 4),
    (14, 3),
    (RESET, 8),
    (16, 4),
    (17, 0),
];

/// The client's name in this many cells: in full, in six, or in three.
pub(crate) const fn client(client: Client, cells: usize) -> &'static str {
    match (cells, client) {
        (11.., client) => client.name(),
        (6.., Client::Claude) => "Claude",
        (6.., Client::Codex) => "Codex",
        (6.., Client::Antigravity) => "Antgrv",
        (6.., Client::OpenCode) => "OpnCde",
        (_, Client::Claude) => "Cld",
        (_, Client::Codex) => "Cdx",
        (_, Client::Antigravity) => "Agy",
        (_, Client::OpenCode) => "Opn",
    }
}

/// The cells of the client's name in a list of this width.
const fn tag(width: u16) -> usize {
    match width {
        56.. => 6,
        31.. => 3,
        _ => 0,
    }
}

/// Cells before what stands under a login, so that it begins where the three letters do.
pub(super) const fn indent(width: u16) -> u16 {
    match tag(width) {
        0 => 0,
        cells => cells as u16 + 1,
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
        _ if group.iter().any(|login| login.sessions > 0) => 0,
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

/// A stopped login gives its reason in the forecast column. The count belongs
/// to the login even when its latest reading is stale or it can't take work.
fn reason(login: &Login, now: Secs) -> Option<(String, Tone)> {
    let (word, tone) = match login.state {
        LoginState::SignedOut => ("sign in", Tone::Low),
        LoginState::OnHold { .. } => ("on hold", Tone::Caution),
        LoginState::Parked => ("waits", Tone::Quiet),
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

pub(super) fn speed(login: &Login, now: Secs) -> Option<String> {
    login
        .speed
        .filter(|s| *s > 0 && login.state == LoginState::Ready && late(login, now).is_none())
        .map(rate)
}

fn count_tone(n: u64) -> Tone {
    if n == 0 { Tone::Dim } else { Tone::Text }
}

pub(super) fn session_label(login: &Login) -> Piece {
    let n = u64::from(login.sessions);
    Piece::new(count_tone(n), session_count(n))
}

fn session_count(n: u64) -> String {
    match n {
        1 => "1 session".into(),
        _ => format!("{n} sessions"),
    }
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
        .fold(Token::of(piece(16)), |bar, (rank, cells)| {
            bar.or_piece(rank, piece(cells))
        })
}

fn percent(left: Option<u8>) -> Token {
    let words = left.map_or_else(String::new, |left| format!("{left}%"));
    Token::new(Tone::Text, words).cells(4).ends()
}

fn forecast(login: &Login, clients: &[ClientUse], now: Secs) -> (String, Tone) {
    if let Some(why) = reason(login, now) {
        return why;
    }
    if (login.sessions > 0 || login.speed.is_some_and(|s| s > 0))
        && let Some(window) = limit(login)
        && let Some(time) = forecast::limit(login, window, now).lasts.estimate(now)
    {
        return time;
    }
    if is_next(login, clients) {
        ("next".into(), Tone::Text)
    } else {
        (String::new(), Tone::Dim)
    }
}

fn resets(at: Option<Secs>, tone: Tone, cx: &Cx) -> Token {
    let resets = at.filter(|at| *at > cx.now);
    let form = |form: fn(Secs, &Cx) -> String| resets.map_or_else(String::new, |at| form(at, cx));
    Token::new(tone, form(exact))
        .cells(11)
        .or(MINUTES, form(rounded))
        .cells(8)
        .or(HALF, form(short))
        .cells(7)
        .or(RESET, "")
}

/// `Sat 6:42pm`, or `10:42pm` within a day.
fn exact(at: Secs, cx: &Cx) -> String {
    forecast::clock(at, cx.now, cx.utc_offset)
}

/// The same to the hour when it is more than a day away: `Sat 7pm`.
fn rounded(at: Secs, cx: &Cx) -> String {
    match at - cx.now {
        DAY.. => forecast::when(at, cx.now, cx.utc_offset),
        _ => exact(at, cx),
    }
}

fn short(at: Secs, cx: &Cx) -> String {
    let words = rounded(at, cx);
    // No month ends with this letter.
    words.strip_suffix('m').map_or(words.clone(), str::to_owned)
}

fn rate_cell(value: String, tone: Tone) -> Token {
    Token::new(tone, value).cells(5).ends().or(RATE, "")
}

fn sessions(group: &[Login], columns: bool) -> Token {
    let count: u64 = group.iter().map(|l| u64::from(l.sessions)).sum();
    let tone = count_tone(count);
    if columns {
        Token::new(tone, count.to_string()).cells(8)
    } else {
        Token::new(tone, session_count(count)).cells(11)
    }
    .ends()
    .or(COUNT, "")
}

fn headings() -> Vec<Token> {
    let label = |name: &str| Token::new(Tone::Dim, name);
    vec![
        Token::none(),
        // Keep one space after the code when the bar shrinks to two cells.
        // Once Rate gives way, the full heading fits again.
        label("Login")
            .or(SHORT_ID, "ID")
            .cells(4)
            .or(RATE, "Login")
            .or(ID, "ID"),
        Token::none().gap(""),
        label("Left").or(BRIEF, ""),
        label("Forecast").or(BRIEF, "Status").or(COUNT_ONLY, ""),
        label("Resets").or(RESET, ""),
        rate_cell("Rate".into(), Tone::Dim),
        label("Sessions").or(COUNT, ""),
    ]
}

/// Fit the headings with the readings. A column and its label give way together.
/// Without a spare row, spell out the count on every login instead.
pub(super) fn list(
    groups: &[&[Login]],
    clients: &[ClientUse],
    width: u16,
    columns: bool,
    cx: &Cx,
) -> (Option<Line>, Vec<(usize, Line)>) {
    let cells = tag(width);
    let mut rows = Vec::new();
    if columns {
        rows.push((headings(), Vec::new()));
    }
    let mut of = Vec::new();
    for (n, group) in groups.iter().enumerate() {
        let [login, others @ ..] = group else {
            continue;
        };
        let before = n.checked_sub(1).map(|before| groups[before][0].client);
        let name = match before {
            _ if cells == 0 => "",
            Some(before) if before == login.client => "",
            _ => client(login.client, cells),
        };
        let (letters, at) = if others.is_empty() {
            (crate::ends::code(login), reset(login))
        } else {
            (
                format!("{}×0", group.len()),
                group.iter().filter_map(back).min(),
            )
        };
        let left = limit(login).map(|limit| limit.left);
        // A held or signed-out login can have a full bar but cannot take work.
        let color = left
            .filter(|_| is_usable(login) || is_empty(login))
            .map_or(Tone::Dim, Tone::Remaining);
        let gauge = |left, tone| {
            let bar = bar(left, tone);
            // The Login heading leaves two cells after a three-letter code.
            if columns { bar.gap("") } else { bar }
        };
        // Fit the actual codes and counts. A group such as 10×0 and a
        // three-digit count both need more space than an ordinary row.
        let (word, tone) = forecast(login, clients, cx.now);
        rows.push((
            vec![
                if cx.pictures && !name.is_empty() {
                    crate::tiles::client_mark(login.client).cells(cells)
                } else {
                    Token::new(Tone::Quiet, name).cells(cells)
                }
                .or(CLIENT, ""),
                Token::new(Tone::Text, letters).cells(3),
                left.map_or_else(|| Token::none().gap(""), |left| gauge(left, color)),
                percent(left).or(BRIEF, ""),
                Token::new(tone, word)
                    .cells(8)
                    .or_piece(BRIEF, brief_reading(login, cx.now))
                    .or(COUNT_ONLY, ""),
                resets(at, reset_tone(login), cx),
                rate_cell(speed(login, cx.now).unwrap_or_default(), Tone::Quiet),
                sessions(group, columns),
            ],
            Vec::new(),
        ));
        of.push(n);
        let Some(five) = tight(login, cx.now).filter(|_| others.is_empty()) else {
            continue;
        };
        let left = five.window.left;
        let (word, tone) = five
            .lasts
            .estimate(cx.now)
            .unwrap_or((String::new(), Tone::Dim));
        rows.push((
            vec![
                Token::none(),
                Token::new(Tone::Quiet, "↳5h"),
                gauge(left, Tone::Remaining(left)),
                percent(Some(left)).or(BRIEF, ""),
                Token::new(tone, word)
                    .or_piece(BRIEF, Piece::new(Tone::Text, format!("{left}%")))
                    .or(COUNT_ONLY, ""),
                resets(five.window.resets, Tone::Quiet, cx),
            ],
            Vec::new(),
        ));
        of.push(n);
    }
    let mut fitted = fit::table(rows, width).into_iter();
    let header = if columns { fitted.next() } else { None }.map(|line| Line {
        stick: crate::view::Stick::Heading,
        ..line
    });
    (header, of.into_iter().zip(fitted).collect())
}
