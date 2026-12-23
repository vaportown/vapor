// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the rows of the usage list say, from left to right.
//!
//! ```text
//! Cld ale ━━╾─────  21% ~1h40  Mon 11p   12%/h (4)
//!     kim ━━━━━━━━ 100% next   Mon 1p        ready
//!     2×0 ────────   0%        Thu 9a        empty
//! ```
//!
//! Every column keeps its cells while its numbers change. So the width of the pane alone says
//! which columns there are and how long their words are, and no reading moves anything.

use super::{back, five_hours, is_usable, late, limit, rate, short_limit, unread_limit, week};
use crate::fit::{self, Token};
use crate::forecast::{self, Lasts, Limit};
use crate::view::{Cx, Line, Piece, Tone};
use vapor_proto::home::{Client, ClientUse, Login, LoginState, Secs};

/// Under this share, what is left has the color of a warning.
const LOW: u8 = 25;
/// Under this share, the five hours have a row of their own.
const SHORT: u8 = 15;
const DAY: Secs = 24 * 3_600;

// What gives way in a narrower pane, from the first to the last. The bar does it in steps
// between the others.
const BAR: [(u8, u16); 7] = [(3, 14), (4, 12), (6, 10), (7, 8), (8, 6), (12, 5), (13, 0)];
/// The words of `4 live`.
const LIVE: u8 = 1;
/// The minutes of a reset that is more than a day away.
const MINUTES: u8 = 2;
/// The `m` of `11pm`.
const HALF: u8 = 5;
/// `Mon 11p` becomes `Mo11p`.
const TIGHT: u8 = 9;
/// How many sessions are live.
const COUNT: u8 = 10;
/// The word at the right end. One that says why a login stands still goes to the times.
const NOTE: u8 = 11;
const RESET: u8 = 14;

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

/// The three letters of a login. An earlier daemon sends none.
pub(super) fn code(login: &Login) -> String {
    if !login.code.is_empty() {
        return login.code.clone();
    }
    let letters = login.name.chars().filter(|c| c.is_alphanumeric());
    letters.take(3).collect::<String>().to_lowercase()
}

/// How much is left, as a color. The number says it, too.
pub(super) const fn tone(left: u8) -> Tone {
    match left {
        0 => Tone::Low,
        1..LOW => Tone::Caution,
        100.. => Tone::Good,
        _ => Tone::Text,
    }
}

/// The same in a row, where the word at its end says why nothing can be done with the login. So
/// one that is empty or stands still doesn't draw the eye.
const fn ink(left: Option<u8>) -> Tone {
    match left {
        None | Some(0) => Tone::Dim,
        Some(left) => tone(left),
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

/// What a row says after its bar and its percentage.
struct Says {
    lasts: (String, Tone),
    resets: Option<Secs>,
    note: Note,
}

enum Note {
    /// The speed, and how many sessions are live.
    Speed(String, u32),
    /// Nothing is wrong, or the numbers of the row say what is.
    Word(&'static str, Tone),
    /// Why the login stands still. A narrow pane shows this instead of the times.
    Why(String, Tone),
}

impl Says {
    fn of(login: &Login, next: bool, now: Secs) -> Self {
        let used = login.sessions > 0 || login.speed.is_some_and(|speed| speed > 0);
        let word =
            limit(login).and_then(|limit| forecast::limit(login, limit, now).lasts.word(now));
        let lasts = match word {
            Some(word) if used && is_usable(login) => {
                let tone = if word == "lasts" {
                    Tone::Dim
                } else {
                    Tone::Text
                };
                (word, tone)
            }
            _ if next => ("next".into(), Tone::Text),
            _ => (String::new(), Tone::Dim),
        };
        let resets = match short_limit(login) {
            Some(five) => five.resets,
            None => back(login),
        };
        Self {
            lasts,
            resets,
            note: Note::of(login, now),
        }
    }
}

impl Note {
    fn of(login: &Login, now: Secs) -> Self {
        let why = |word: &str, tone| Self::Why(word.into(), tone);
        match &login.state {
            LoginState::SignedOut => why("sign in", Tone::Low),
            LoginState::OnHold { .. } => why("on hold", Tone::Caution),
            LoginState::Parked => why("waits", Tone::Dim),
            LoginState::Kept => why("missions", Tone::Dim),
            LoginState::Empty if short_limit(login).is_some() => Self::Word("5h limit", Tone::Dim),
            LoginState::Empty if unread_limit(login) => why("at limit", Tone::Caution),
            LoginState::Empty => Self::Word("empty", Tone::Dim),
            LoginState::Unknown if login.trouble.is_some() => why("see why", Tone::Caution),
            LoginState::Unknown => why("not read", Tone::Dim),
            LoginState::Ready => match (late(login, now), login.speed, login.sessions) {
                (Some(age), ..) => why(&format!("{age} old"), Tone::Caution),
                (_, Some(tenths @ 1..), live) => Self::Speed(rate(tenths), live),
                (_, _, 0) => Self::Word("ready", Tone::Good),
                (_, _, live) => Self::Speed(String::new(), live),
            },
        }
    }

    /// The word at the right end of the row. A word has the cells of a speed, so that nothing
    /// moves when a login begins to work.
    fn token(&self) -> Token {
        let one = |word: &str| [(); 3].map(|()| word.to_owned());
        let (tone, [long, short, last]) = match self {
            Self::Speed(speed, live) if speed.is_empty() => {
                (Tone::Dim, one(&format!("{live} live")))
            }
            Self::Speed(speed, 0) => (Tone::Dim, one(speed)),
            Self::Speed(speed, live) => {
                let long = format!("{speed} · {live} live");
                (
                    Tone::Dim,
                    [long, format!("{speed} ({live})"), speed.clone()],
                )
            }
            Self::Word(word, tone) => (*tone, one(word)),
            Self::Why(word, tone) => (*tone, one(word)),
        };
        let token = Token::new(tone, long).cells(15).or(LIVE, short).cells(10);
        token.or(COUNT, last).cells(8).or(NOTE, "").ends()
    }
}

/// Both speeds of a forecast that goes past the next five hours. The row has only the first.
pub(super) fn speeds(login: &Login, now: Secs) -> Option<[String; 2]> {
    let Note::Speed(soon, _) = Note::of(login, now) else {
        return None;
    };
    let later = rate(forecast::later(login)?);
    (!soon.is_empty() && soon != later).then_some([soon, later])
}

/// What is left of a login, or why nothing can use it, for a place without a bar.
pub(super) fn brief(login: &Login, now: Secs) -> Token {
    match Note::of(login, now) {
        Note::Why(word, tone) => Token::new(tone, word),
        Note::Word(word, _) if login.state == LoginState::Empty => Token::new(Tone::Dim, word),
        _ => {
            let left = limit(login).map(|limit| format!("{}%", limit.left));
            Token::new(Tone::Dim, left.unwrap_or_default())
        }
    }
}

/// A bar of this much, in this color.
fn bar(left: u8, tone: Tone) -> Token {
    let piece = |cells| match cells {
        0 => Piece::new(Tone::Dim, ""),
        cells => Piece::Bar { left, cells, tone },
    };
    let bar = Token::of(piece(16));
    BAR.into_iter()
        .fold(bar, |bar, (rank, cells)| bar.or_piece(rank, piece(cells)))
}

fn percent(left: Option<u8>, tone: Tone) -> Token {
    let words = left.map_or_else(String::new, |left| format!("{left}%"));
    Token::new(tone, words).cells(4).ends()
}

/// How long it lasts, and when it resets.
fn times(says: &Says, cx: &Cx) -> [Token; 2] {
    let (lasts, tone) = &says.lasts;
    let resets = says.resets.filter(|at| *at > cx.now);
    let form = |form: fn(Secs, &Cx) -> String| resets.map_or_else(String::new, |at| form(at, cx));
    let [exact, long, short] = [exact, rounded, short].map(form);
    let spaced = |words: &str| match words {
        "" => String::new(),
        words => format!(" {words}"),
    };
    let least = tightened(&short);
    // Without a column for its word, the row says why the login stands still in place of its
    // times.
    let (last, only, last_tone) = match &says.note {
        Note::Why(why, tone) if lasts.is_empty() => (why.clone(), why.clone(), *tone),
        _ => (format!("{lasts:<5} {least}"), lasts.clone(), *tone),
    };
    let first = Token::new(*tone, lasts.as_str()).cells(5).or(NOTE, "");
    let second = Token::new(Tone::Dim, spaced(&exact))
        .cells(12)
        .or(MINUTES, spaced(&long))
        .cells(9)
        .or(HALF, spaced(&short))
        .cells(8)
        .or(TIGHT, least)
        .cells(6)
        .or_piece(NOTE, Piece::new(last_tone, last))
        .cells(12)
        .or_piece(RESET, Piece::new(last_tone, only))
        .cells(8);
    [first, second]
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

/// `Sat 7p` without its space: `Sa7p`. No other day begins with the same two letters. A date
/// such as `3 Sep` stays.
fn tightened(short: &str) -> String {
    match short.split_once(' ') {
        Some((day, time)) if day.len() == 3 => format!("{}{time}", &day[..2]),
        _ => short.to_owned(),
    }
}

/// The rows of these groups of logins, each with the place of its group. A group is one login,
/// or several empty ones that share a row.
pub(super) fn list(
    groups: &[&[Login]],
    clients: &[ClientUse],
    width: u16,
    cx: &Cx,
) -> Vec<(usize, Line)> {
    let cells = tag(width);
    let mut rows = Vec::new();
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
        let mut says = Says::of(login, is_next(login, clients), cx.now);
        let mut letters = code(login);
        if !others.is_empty() {
            letters = format!("{}×0", group.len());
            says.resets = group.iter().filter_map(back).min();
        }
        let left = limit(login).map(|limit| limit.left);
        let works = is_usable(login);
        let color = ink(left.filter(|_| works));
        let [lasts, resets] = times(&says, cx);
        rows.push((
            vec![
                Token::new(Tone::Dim, name).cells(cells),
                Token::new(if works { Tone::Text } else { Tone::Dim }, letters).cells(3),
                left.map_or_else(Token::none, |left| bar(left, color)),
                percent(left, color),
                lasts,
                resets,
            ],
            vec![says.note.token()],
        ));
        of.push(n);
        let Some(five) = tight(login, cx.now).filter(|_| others.is_empty()) else {
            continue;
        };
        let left = five.window.left;
        let says = Says {
            lasts: (five.lasts.word(cx.now).unwrap_or_default(), Tone::Text),
            resets: five.window.resets,
            note: Note::Word("", Tone::Dim),
        };
        let [lasts, resets] = times(&says, cx);
        rows.push((
            vec![
                Token::none(),
                Token::new(Tone::Dim, "↳5h"),
                bar(left, ink(Some(left))),
                percent(Some(left), ink(Some(left))),
                lasts,
                resets,
            ],
            Vec::new(),
        ));
        of.push(n);
    }
    of.into_iter().zip(fit::table(&rows, width)).collect()
}
