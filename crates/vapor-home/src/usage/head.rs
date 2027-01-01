// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! What the heading of the usage list says about each client, and what the last row of the
//! screen says about the highlighted login.
//!
//! ```text
//! Left  Cld 0% · Cdx 32% · Agy 96%
//! alex@example.com · Claude Max 20x · 21% left · 4 agents · resets Mon 11pm
//! ```
//!
//! A balance and a forecast answer different questions. Keep the balance
//! when the words explaining the time would have to go. [usage.line]

use super::rows;
use crate::fit::{self, Token};
use crate::forecast::{self, clock, when};
use crate::tiles;
use crate::view::{Cx, Line, Tone};
use vapor_proto::home::{ClientUse, Login, LoginState, Outlook, Usage};

// In a narrower heading first give up the estimates, then the scheduled
// returns, then share the word "left". Shorten the names before leaving any out.
const ESTIMATE: u8 = 5;
const RETURN: u8 = 10;
const WORD: u8 = 20;
const SIX: u8 = 30;
const THREE: u8 = 40;
const GONE: u8 = 50;

/// A first reading may have only a five-hour window. Name it explicitly.
/// Multiple logins can have different allowances, so never average their
/// short windows or use them as a substitute for a weekly forecast.
fn five_only(login: &Login, cx: &Cx) -> Option<Token> {
    if super::week(login).is_some() || login.by_name {
        return None;
    }
    let five = super::five_hours(login)?;
    let short = format!("5h {}%", five.left);
    let age = super::late(login, cx.now);
    if super::unread_limit(login) {
        // The client stopped a turn while the meter still showed room.
        // Its routine reset cannot tell us when work can resume.
        let status = match age {
            Some(age) => Token::new(Tone::Caution, format!("at limit, {short} read {age} ago")),
            None => Token::new(Tone::Caution, format!("at limit, {short} left"))
                .or(RETURN, format!("at limit, {short}")),
        };
        return Some(status.or(WORD, "at limit"));
    }
    if let Some(age) = age {
        return Some(
            Token::new(Tone::Caution, format!("{short} left, read {age} ago"))
                .or(WORD, format!("{short} old")),
        );
    }
    let text = format!("{short} left");
    let tone = if five.left == 0 {
        Tone::Low
    } else {
        Tone::Text
    };
    let reset = five.resets.filter(|at| *at > cx.now);
    let words = if let Some(at) = reset {
        Token::new(
            tone,
            format!("{text}, resets {}", when(at, cx.now, cx.utc_offset)),
        )
        .or(RETURN, text)
    } else {
        Token::new(tone, text)
    };
    Some(words.or(WORD, short))
}

/// A client can hit a shorter limit with much of its week left. Even
/// without the time, distinguish that from a balance it can use.
fn balance(client: &ClientUse, usage: &Usage, cx: &Cx) -> Token {
    let own = || usage.logins.iter().filter(|l| l.client == client.client);
    if client.outlook == Outlook::NoneUsable {
        return if own().any(|l| matches!(l.state, LoginState::OnHold { .. })) {
            Token::new(Tone::Caution, "paused")
        } else {
            Token::new(Tone::Low, "sign in")
        };
    }
    // The first login to return can have a different limit from its
    // neighbors. Only name a shorter limit when it explains the wait.
    let short = own().any(|l| super::short_limit(l).is_some());
    let only_short =
        short && !own().any(|l| l.state == LoginState::Empty && super::short_limit(l).is_none());
    let Some(left) = client.left else {
        let mut eligible = own().filter(|l| super::is_usable(l) || l.state == LoginState::Empty);
        if let Some(login) = eligible.next()
            && eligible.next().is_none()
            && let Some(reading) = five_only(login, cx)
        {
            return reading;
        }
        return match client.outlook {
            Outlook::Empty { .. } if only_short => Token::new(Tone::Caution, "5h limit"),
            Outlook::Empty { .. } => Token::new(Tone::Low, "at limit"),
            _ => Token::new(Tone::Dim, "not read"),
        };
    };
    let full = format!("{left}% left");
    let brief = format!("{left}%");
    let limited = |resets: Option<u64>, to_claim| {
        let tone = if left == 0 { Tone::Low } else { Tone::Caution };
        let reason = if only_short {
            "5h limit"
        } else if short {
            "sessions wait"
        } else {
            "at limit"
        };
        let status = match (to_claim, resets.filter(|at| *at > cx.now)) {
            (0, Some(at)) if !short && own().any(super::unread_limit) => {
                format!("retry {}", when(at, cx.now, cx.utc_offset))
            }
            (0, Some(at)) if left == 0 => format!("ready {}", when(at, cx.now, cx.utc_offset)),
            (0, None) if left == 0 => return Token::new(tone, &full).cells(9).or(WORD, &brief),
            (0, Some(at)) => format!("{reason} {}", forecast::until(at, cx.now, cx.utc_offset)),
            (0, None) => reason.to_owned(),
            (n, _) => forecast::offer(n),
        };
        let mut says = Token::new(tone, format!("{full}, {status}"));
        if left == 0 {
            says = says.or(RETURN, &full).cells(9).or(WORD, &brief);
        } else {
            says = says
                .or(RETURN, format!("{brief} {reason}"))
                .or(WORD, format!("{brief} wait"));
        }
        says
    };
    match client.outlook {
        Outlook::Stale { read } => {
            let age = crate::view::age(cx.now, read);
            Token::new(Tone::Caution, format!("{full}, read {age} ago"))
                .or(RETURN, format!("{brief} {age} old"))
                .or(WORD, format!("{brief} old"))
        }
        Outlook::Empty { resets, to_claim } => limited(resets, to_claim),
        Outlook::Depleted {
            at, to_claim: 0, ..
        } if at <= cx.now && own().any(|l| l.state == LoginState::Kept) => {
            Token::new(Tone::Caution, format!("{full}, reserved for missions"))
                .or(RETURN, format!("{brief} reserved"))
                .or(WORD, format!("{brief} held"))
        }
        Outlook::Depleted {
            at,
            resets,
            to_claim,
        } if at <= cx.now => limited(resets, to_claim),
        Outlook::Depleted { at, .. } => {
            // A five-hour limit can stop sessions with most of the week left.
            let [limit, _] = rows::estimate("limit", at, cx);
            Token::new(Tone::Text, format!("{full}, {limit}"))
                .cells(26)
                .or(ESTIMATE, full)
                .cells(9)
                .or(WORD, brief)
        }
        _ => Token::new(Tone::Text, full).cells(9).or(WORD, brief),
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

/// Every client gets the same heading, even when there is only one.
/// Keep the combined forecast by the curve. An older daemon can send
/// that forecast alone, without the individual balances.
pub(super) fn clients(usage: &Usage, cx: &Cx) -> Vec<Token> {
    let clients: Vec<_> = set_up(usage).collect();
    if clients.is_empty() {
        let all = forecast::for_logins(usage, cx.now, cx.utc_offset).unwrap_or_default();
        let main = all.split(", ").next().unwrap_or_default().to_owned();
        let short = if main.starts_with("Sessions may pause ") {
            "Sessions may pause"
        } else if main.starts_with("Sessions paused ") {
            "Sessions paused"
        } else {
            ""
        };
        return vec![
            Token::new(Tone::Text, all)
                .or(ESTIMATE, main)
                .or(WORD, short)
                .or(GONE, ""),
        ];
    }
    let count = clients.len() as u8;
    let mut tokens = Vec::new();
    // A short strip of icons and percentages can look like usage so far.
    // Name the balance once if the individual labels did not fit.
    if count > 1
        && clients
            .iter()
            .all(|client| client.left.is_some() && client.outlook != Outlook::NoneUsable)
    {
        tokens.push(
            Token::new(Tone::Dim, "")
                .or(WORD, "Quota left")
                .or(WORD + 1, "Left")
                .or(THREE + 1, ""),
        );
    }
    for (n, client) in (0_u8..).zip(clients) {
        let name = |cells| rows::client(client.client, cells);
        let name = if cx.pictures {
            tiles::client_mark(client.client)
        } else {
            Token::new(Tone::Quiet, name(11))
                .or(SIX, name(6))
                .or(THREE, name(3))
        };
        // Leave room for the fold arrow. Three short names with separators
        // take 45 cells including “Left” and the heading itself.
        let name = if cx.width < 47 {
            name.gap(" ")
        } else if n == 0 {
            name.gap("  ")
        } else {
            name
        };
        let says = balance(client, usage, cx).gap(" ");
        let gone = |token: Token| token.or(GONE + count - n, "");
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
            Token::of(rows::count_label(login)).or(50, ""),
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
