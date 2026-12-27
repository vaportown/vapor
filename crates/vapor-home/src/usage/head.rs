// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What the heading of the usage list says about each client, and what the last row of the
//! screen says about the highlighted login.
//!
//! ```text
//! Cld ~10p · Cdx ~Thu · Agy 96%
//! alex@example.com · Claude Max 20x · 4 live · resets Mon 11pm
//! ```
//!
//! The heading has one rule for all clients. One that runs out before its reset says when. One
//! that is empty says when it's back. Any other says how much is left, or why nothing can use
//! it. Its numbers are those of the forecast, where 100% is a full week on every login that can
//! take work.

use super::{back, rows};
use crate::fit::{self, Token};
use crate::forecast::{self, about, clock, when};
use crate::tiles;
use crate::view::{Cx, Line, Tone};
use vapor_proto::home::{ClientUse, Login, LoginState, Outlook, Usage};

// What gives way in a narrower heading, from the first to the last.
/// `~Thu 10pm` without `empty`, and `96%` without `left`.
const WORD: u8 = 5;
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

    fn of(client: &ClientUse, usage: &Usage, cx: &Cx) -> Self {
        let tone = client.left.map_or(Tone::Text, Tone::Remaining);
        let word = |tone, word: &str| Self::new(tone, [(0, word.to_owned(), 0)]);
        match client.outlook {
            Outlook::Depleted { at, .. } if at > cx.now => {
                let about = about(at, cx.now, cx.utc_offset);
                let (long, at) = match about.strip_prefix("in ") {
                    Some(minutes) => (format!("empty {about}"), minutes),
                    None => (format!("empty ~{about}"), about.as_str()),
                };
                let short = half(at);
                let forms = [
                    (0, long, 15),
                    (WORD, format!("~{at}"), 9),
                    (HALF, format!("~{short}"), 8),
                    (HOUR, format!("~{}", without_hour(short)), 4),
                ];
                Self::new(tone, forms)
            }
            Outlook::Empty {
                resets: Some(at), ..
            } if at > cx.now => {
                let at = when(at, cx.now, cx.utc_offset);
                let short = half(&at);
                let forms = [
                    (0, format!("back {at}"), 13),
                    (HALF, format!("back {short}"), 12),
                    (HOUR, format!("back {}", without_hour(short)), 8),
                    (BACK, "0%".into(), 4),
                ];
                Self::new(Tone::Low, forms)
            }
            Outlook::Empty { .. } => {
                Self::new(Tone::Low, [(0, "empty".into(), 0), (BACK, "0%".into(), 4)])
            }
            Outlook::NoneUsable => {
                let held = |login: &&Login| matches!(login.state, LoginState::OnHold { .. });
                let own = usage.logins.iter().filter(|of| of.client == client.client);
                match own.clone().any(|login| held(&login)) {
                    true => word(Tone::Caution, "on hold"),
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
fn half(time: &str) -> &str {
    let short = time.strip_suffix('m');
    short.filter(|t| t.ends_with(['a', 'p'])).unwrap_or(time)
}

/// `Thu` for `Thu 10p`. Today has no name, so its hour stays, and `3 Sep` stays, too.
fn without_hour(time: &str) -> &str {
    match time.split_once(' ') {
        Some((day, _)) if day.len() == 3 => day,
        _ => time,
    }
}

fn set_up(usage: &Usage) -> impl Iterator<Item = &ClientUse> {
    let clients = usage.clients.iter();
    clients.filter(|client| client.outlook != Outlook::NotSetUp)
}

/// The logins are all of one client, so the heading has the whole forecast.
pub(super) fn says_all(usage: &Usage) -> bool {
    set_up(usage).nth(1).is_none()
}

/// Every client that has logins, in a few words. Those of only one client have the whole
/// forecast there.
pub(super) fn clients(usage: &Usage, cx: &Cx) -> Vec<Token> {
    let clients: Vec<_> = set_up(usage).collect();
    if says_all(usage) {
        let all = forecast::for_logins(usage, cx.now, cx.utc_offset).unwrap_or_default();
        let main = all.split(", ").next().unwrap_or_default().to_owned();
        // An earlier daemon says nothing about single clients.
        let short = clients.first().map(|client| Says::of(client, usage, cx));
        let mut says = short.unwrap_or_else(|| Says::new(Tone::Text, []));
        if let Some((rank, ..)) = says.forms.first_mut() {
            *rank = 2;
        }
        says.forms.splice(0..0, [(0, all, 0), (1, main, 0)]);
        return vec![says.token()];
    }
    let count = clients.len() as u8;
    let mut tokens = Vec::new();
    for (n, client) in (0_u8..).zip(clients) {
        let name = |cells| rows::client(client.client, cells);
        let name = if cx.pictures {
            tiles::client_mark(client.client)
        } else {
            Token::new(Tone::Dim, name(11))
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

/// What the row of these logins had to shorten. That is one login, or several empty ones that
/// share a row.
pub(super) fn foot(logins: &[Login], cx: &Cx) -> Vec<Token> {
    let resets = |login: &Login| back(login).filter(|at| *at > cx.now);
    if let [login] = logins {
        let live = match login.sessions {
            0 => String::new(),
            live => format!("{live} live"),
        };
        let resets = resets(login).map(|at| clock(at, cx.now, cx.utc_offset));
        let resets = resets.map_or_else(String::new, |at| format!("resets {at}"));
        // Without these, a login seems to last longer than its speed allows.
        let speeds = rows::speeds(login, cx.now).map_or_else(Token::none, |[soon, later]| {
            Token::new(Tone::Dim, format!("{soon} for 5h, then {later}"))
                .or(20, format!("later {later}"))
                .or(35, "")
        });
        return vec![
            address(login, Tone::Text),
            // It gives way to the words after it, and is whole again when they are gone.
            Token::new(Tone::Dim, plan(login))
                .or(30, login.client.name())
                .or(35, plan(login))
                .or(40, login.client.name())
                .or(45, ""),
            Token::new(Tone::Dim, why(login, cx)).or(35, ""),
            speeds,
            Token::new(Tone::Dim, live).or(25, ""),
            Token::new(Tone::Dim, resets).or(15, ""),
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
            Token::new(Tone::Dim, long).or(10, short),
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
        LoginState::OnHold { until: None, .. } => "on hold".into(),
        LoginState::OnHold {
            until: Some(at), ..
        } => format!("on hold {}", until(*at)),
        LoginState::Parked => "one sign-in at a time".into(),
        LoginState::Kept => "kept for missions".into(),
        LoginState::Empty => match super::short_limit(login) {
            Some(five) => match five.resets {
                Some(at) => format!("at its 5-hour limit {}", until(at)),
                None => "at its 5-hour limit".into(),
            },
            None if super::unread_limit(login) => "at a limit".into(),
            None => String::new(),
        },
        LoginState::Ready | LoginState::Unknown => String::new(),
    }
}

/// The first row of an open login, and of its preview: who it is, and its plan.
pub(super) fn who(login: &Login, width: u16) -> Line {
    let plan = Token::new(Tone::Dim, plan(login)).or(20, "");
    fit::line(vec![address(login, Tone::Title)], vec![plan], width)
}
