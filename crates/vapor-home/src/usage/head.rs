// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the heading of the usage list says about each client, and what the last row of the
//! screen says about the highlighted login.
//!
//! ```text
//! Cld ~10p · Cdx ~Thu · Agy 96%
//! alex@example.com · Claude Max 20x · 21% left · 4 sessions · resets Mon 11pm
//! ```
//!
//! The heading pairs the share left on each client with its forecast. A time
//! takes priority where only one fits. The forecast counts a full week on
//! every login that can take work as 100%.

use super::rows;
use crate::fit::{self, Token};
use crate::forecast::{self, clock, when};
use crate::tiles;
use crate::view::{Cx, Line, Tone};
use vapor_proto::home::{ClientUse, Login, LoginState, Outlook, Usage};

// What gives way in a narrower heading, from the first to the last.
/// The time alone when the balance and time don't both fit.
const TIME: u8 = 5;
/// `~Thu 10pm` without `empty`, and `96%` without `left`.
const WORD: u8 = 6;
/// The `m` of `10pm`.
const HALF: u8 = 10;
/// The hour of another day.
const HOUR: u8 = 20;
/// The names in at most six letters, and in three.
const SIX: u8 = 30;
const THREE: u8 = 40;
/// `back Thu` becomes `0%`.
const BACK: u8 = 45;
/// The last client goes away, and then the one before it.
const GONE: u8 = 50;

/// The words of one client, from the longest to the shortest, each with its rank and the cells
/// that it keeps.
struct Says {
    tone: Tone,
    forms: Vec<(u8, String, usize)>,
}

impl Says {
    fn new(tone: Tone, forms: impl IntoIterator<Item = (u8, String, usize)>) -> Self {
        Self {
            tone,
            forms: forms.into_iter().collect(),
        }
    }

    /// Keep the weekly balance beside the forecast as long as both fit.
    fn with_balance(mut self, left: Option<u8>) -> Self {
        if let Some(left @ 1..) = left
            && let Some((rank, time, width)) = self.forms.first_mut()
        {
            *rank = TIME;
            let full = (0, format!("{left}% left, {time}"), *width + 11);
            let short = (4, format!("{left}%, {time}"), *width + 6);
            self.forms.splice(0..0, [full, short]);
        }
        self
    }

    fn of(client: &ClientUse, usage: &Usage, cx: &Cx) -> Self {
        let tone = Tone::Text;
        let word = |tone, word: &str| Self::new(tone, [(0, word.to_owned(), 0)]);
        let waiting = if client.left == Some(0) { "0%" } else { "wait" };
        match client.outlook {
            Outlook::Depleted { at, .. } if at > cx.now => {
                let [long, at] = rows::empties(at, cx);
                let short = half(at.trim_start_matches('~')).to_owned();
                let forms = [
                    (0, long, 15),
                    (WORD, at, 9),
                    (HALF, format!("~{short}"), 8),
                    (HOUR, format!("~{}", without_hour(&short)), 4),
                ];
                Self::new(tone, forms).with_balance(client.left)
            }
            Outlook::Empty {
                resets: Some(at), ..
            } if at > cx.now => {
                let [long, short] = rows::returns(at, cx);
                // A date alone doesn't say that the client is empty.
                let short = match short.starts_with("back ") {
                    true => half(&short).to_owned(),
                    false => long.clone(),
                };
                let forms = [
                    (0, long.clone(), 13),
                    (HALF, half(&long).to_owned(), 12),
                    (HOUR, short, 8),
                    (BACK, waiting.into(), 4),
                ];
                Self::new(Tone::Low, forms).with_balance(client.left)
            }
            Outlook::Empty { .. } if client.left.is_some_and(|left| left > 0) => Self::new(
                Tone::Low,
                [(0, "paused".into(), 6), (BACK, "wait".into(), 4)],
            )
            .with_balance(client.left),
            Outlook::Empty { .. } => Self::new(
                Tone::Low,
                [(0, "empty".into(), 0), (BACK, waiting.into(), 4)],
            ),
            Outlook::NoneUsable => {
                let held = |login: &&Login| matches!(login.state, LoginState::OnHold { .. });
                let own = usage.logins.iter().filter(|of| of.client == client.client);
                match own.clone().any(|login| held(&login)) {
                    true => word(Tone::Caution, "paused"),
                    false => word(Tone::Low, "sign in"),
                }
            }
            _ => match client.left {
                Some(left) => {
                    let forms = [
                        (0, format!("{left}% left"), 9),
                        (WORD, format!("{left}%"), 4),
                    ];
                    Self::new(tone, forms)
                }
                None => word(Tone::Dim, "not read"),
            },
        }
    }

    fn token(self) -> Token {
        let mut forms = self.forms.into_iter();
        let (_, first, cells) = forms.next().unwrap_or_default();
        let first = Token::new(self.tone, first).cells(cells);
        forms.fold(first, |token, (rank, words, cells)| {
            token.or(rank, words).cells(cells)
        })
    }
}

/// `Thu 10p` for `Thu 10pm`.
pub(super) fn half(time: &str) -> &str {
    let short = time.strip_suffix('m');
    short.filter(|t| t.ends_with(['a', 'p'])).unwrap_or(time)
}

/// `Thu` for `Thu 10p`. Today has no name, so its hour stays, and `3 Sep` stays, too.
pub(super) fn without_hour(time: &str) -> &str {
    match time.split_once(' ') {
        Some((day, _)) if day.len() == 3 => day,
        _ => time,
    }
}

fn set_up(usage: &Usage) -> impl Iterator<Item = &ClientUse> {
    let clients = usage.clients.iter();
    clients.filter(|client| client.outlook != Outlook::NotSetUp)
}

/// A single client has room for the forecast in its heading. A third
/// time would get cut off, so keep both returns together by the curve.
pub(super) fn heading_and_caption(usage: &Usage, cx: &Cx) -> (Option<String>, String) {
    let all = forecast::for_logins(usage, cx.now, cx.utc_offset).unwrap_or_default();
    if set_up(usage).nth(1).is_some() {
        return (None, all);
    }
    if let Some((pause, returns)) = all.split_once(", ")
        && returns.contains(", ")
    {
        return (Some(pause.into()), returns.into());
    }
    (Some(all), String::new())
}

/// Every client that has logins, in a few words.
pub(super) fn clients(usage: &Usage, cx: &Cx) -> Vec<Token> {
    let clients: Vec<_> = set_up(usage).collect();
    if let (Some(all), _) = heading_and_caption(usage, cx) {
        let main = all.split(", ").next().unwrap_or_default().to_owned();
        // An earlier daemon says nothing about single clients.
        let short = clients.first().map(|client| Says::of(client, usage, cx));
        let mut says = short.unwrap_or_else(|| Says::new(Tone::Text, []));
        if let Some((rank, ..)) = says.forms.first_mut() {
            *rank = 3;
        }
        let left = clients.first().and_then(|client| client.left);
        let both = match (left, usage.outlook) {
            (Some(left @ 1..), Outlook::Depleted { .. } | Outlook::Empty { .. }) => {
                Some((0, format!("{left}% left · {all}"), 0))
            }
            _ => None,
        };
        says.forms
            .splice(0..0, both.into_iter().chain([(1, all, 0), (2, main, 0)]));
        return vec![says.token()];
    }
    let count = clients.len() as u8;
    let mut tokens = Vec::new();
    for (n, client) in (0_u8..).zip(clients) {
        let name = |cells| rows::client(client.client, cells);
        let name = if cx.pictures {
            tiles::client_mark(client.client)
        } else {
            Token::new(Tone::Quiet, name(11))
                .or(SIX, name(6))
                .or(THREE, name(3))
        };
        let says = Says::of(client, usage, cx).token().gap(" ");
        let gone = |token: Token| match n {
            0 => token,
            _ => token.or(GONE + count - n, ""),
        };
        tokens.extend([gone(name), gone(says)]);
    }
    tokens
}

// ---- The last row of the screen ----

/// `Claude Max 20x`.
pub(super) fn plan(login: &Login) -> String {
    match &login.plan {
        Some(plan) => format!("{} {plan}", login.client.name()),
        None => login.client.name().into(),
    }
}

/// What the row of these logins had to shorten, and the number that its bar stands for. That is
/// one login, or several empty ones that share a row.
pub(super) fn foot(logins: &[Login], cx: &Cx) -> Vec<Token> {
    let resets = |login: &Login| rows::reset(login).filter(|at| *at > cx.now);
    if let [login] = logins {
        let resets = resets(login).map(|at| clock(at, cx.now, cx.utc_offset));
        let resets = resets.map_or_else(String::new, |at| format!("resets {at}"));
        let reset_rank = if login.state == LoginState::Empty {
            45
        } else {
            15
        };
        let rate = rows::speed(login, cx.now).map_or_else(Token::none, |recent| {
            let history = format!("{recent} over 3h");
            // A forecast can slow down or speed up after the first five hours.
            let later = forecast::later(login).map(super::rate);
            match later.filter(|later| *later != recent) {
                Some(later) => Token::new(Tone::Quiet, format!("{history}, then {later} after 5h"))
                    .or(10, history),
                None => Token::new(Tone::Quiet, history),
            }
        });
        // Without any of it left, the words about the reset say so.
        let left = super::limit(login).filter(|limit| limit.left > 0);
        let left = left.map_or_else(String::new, |limit| format!("{}% left", limit.left));
        return vec![
            address(login, Tone::Text),
            Token::new(Tone::Quiet, plan(login))
                .or(20, login.client.name())
                .or(30, ""),
            Token::new(Tone::Text, left).or(55, ""),
            Token::new(Tone::Text, why(login, cx)).or(40, ""),
            Token::of(rows::session_label(login)).or(50, ""),
            rate.or(35, ""),
            Token::new(rows::reset_tone(login), resets).or(reset_rank, ""),
        ];
    }
    several(logins.iter(), |login| {
        let form = |form: fn(u64, u64, i32) -> String| {
            resets(login).map_or_else(String::new, |at| form(at, cx.now, cx.utc_offset))
        };
        let (long, short) = (form(clock), form(when));
        [
            Token::none(),
            address(login, Tone::Text),
            Token::new(Tone::Text, long).or(10, short),
        ]
    })
}

/// The logins that a low pane has no rows for, each with what is left or why it stands still.
/// One person has the same letters in every client, so these stand before them.
pub(super) fn hidden(logins: Vec<&Login>, cx: &Cx) -> Vec<Token> {
    several(logins.into_iter(), |login| {
        let code = crate::ends::code(login);
        let (mark, who) = if cx.pictures {
            (
                tiles::client_mark(login.client),
                Token::new(Tone::Text, code).gap(" "),
            )
        } else {
            let who = format!("{}·{code}", tiles::brief(login.client));
            (Token::none(), Token::new(Tone::Text, who))
        };
        [mark, who, rows::brief(login, cx.now)]
    })
}

/// Logins beside each other, each with a word after it. The last ones give way first.
fn several<'a>(
    logins: impl ExactSizeIterator<Item = &'a Login>,
    says: impl Fn(&Login) -> [Token; 3],
) -> Vec<Token> {
    let count = logins.len().min(20) as u8;
    let tokens = (0_u8..).zip(logins).flat_map(|(n, login)| {
        let [mark, who, word] = says(login);
        [mark, who, word.gap(" ")].map(|token| match n {
            0 => token,
            n => token.or(80 + count.saturating_sub(n), ""),
        })
    });
    tokens.collect()
}

/// The whole address, which is the last thing to give way: first what comes after the `@`, and
/// then all but the three letters of the row.
pub(super) fn address(login: &Login, tone: Tone) -> Token {
    let whole = super::address(login);
    let short = whole.split('@').next().unwrap_or_default().to_owned();
    Token::new(tone, whole)
        .or(60, short)
        .or(70, crate::ends::code(login))
}

/// Why nothing can use the login, in a few words.
fn why(login: &Login, cx: &Cx) -> String {
    let until = |at| forecast::until(at, cx.now, cx.utc_offset);
    match &login.state {
        LoginState::SignedOut => "signed out".into(),
        LoginState::OnHold { until: None, .. } => "paused until you resume".into(),
        LoginState::OnHold {
            until: Some(at), ..
        } => format!("paused {}", until(*at)),
        LoginState::Parked
            if login.antigravity.and_then(|agy| agy.slot)
                == Some(vapor_proto::ExclusiveSlotState::Switching) =>
        {
            "changing shared sign-in".into()
        }
        LoginState::Parked => "waiting for shared sign-in".into(),
        LoginState::Kept => "kept for missions".into(),
        LoginState::Empty => match super::short_limit(login) {
            Some(_) => "at its 5-hour limit".into(),
            None if super::unread_limit(login) => "at a limit".into(),
            None => String::new(),
        },
        LoginState::Ready if login.antigravity.is_some_and(|agy| agy.default) => "default".into(),
        LoginState::Ready if login.antigravity.is_some_and(|agy| agy.slot.is_none()) => {
            "private".into()
        }
        LoginState::Ready | LoginState::Unknown => String::new(),
    }
}

/// The first row of an open login, and of its preview: who it is, and its plan.
pub(super) fn who(login: &Login, width: u16) -> Line {
    let plan = Token::new(Tone::Quiet, plan(login)).or(20, "");
    fit::line(vec![address(login, Tone::Title)], vec![plan], width)
}
