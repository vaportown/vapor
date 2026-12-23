// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The words around the prompt: above it what Enter starts and on which login, below it the
//! folder and the keys, and at the bottom of the screen everything that had to be shortened.

use crate::fit::{Token, table};
use crate::forecast;
use crate::picker::{self, Hit, Pick};
use crate::view::{CHOICE, Cx, Foot, Head, Line, Piece, Tone, Which};
use vapor_proto::home::{Choice, Client, Effort, Family, Home, Login, Room, Target};

/// With less than this left, the percentage stands out.
const LITTLE: u8 = 25;

/// The login that the daemon would take. Without it in the list, nobody says a name, because
/// a wrong one is worse than none.
pub(crate) fn login<'a>(choice: &Choice, home: &'a Home) -> Option<&'a Login> {
    let Target::Model(family) = choice.target else {
        return None;
    };
    let order = picker::find(home, family)?.order_for(choice.effort, choice.ultra);
    let first = order.first()?;
    home.usage.logins.iter().find(|login| login.id == *first)
}

/// `max`, or `max  Ultra`, which is `max·u` where there is little room.
fn level(effort: Effort, ultra: bool, tone: Tone) -> Token {
    let short = match effort {
        Effort::Medium => "med",
        other => other.name(),
    };
    match (ultra, effort) {
        (true, _) => {
            Token::new(tone, format!("{}  Ultra", effort.name())).or(15, format!("{short}·u"))
        }
        (false, Effort::Medium) => Token::new(tone, effort.name()).or(10, short),
        (false, _) => Token::new(tone, short),
    }
}

/// `Claude · Opus 5.6 · max`. A word that differs from the default stands out.
fn what(pick: &Pick, home: &Home, cx: &Cx) -> Vec<Token> {
    let choice = pick.choice(home);
    let usual = Pick::default().choice(home);
    let tone = |same: bool| if same { Tone::Title } else { Tone::Changed };
    let Target::Model(family) = choice.target else {
        return vec![
            Token::new(tone(usual.target == choice.target), "Mission"),
            Token::new(Tone::Dim, "a manager picks the models")
                .or(10, "a manager picks models")
                .or(20, "a manager picks")
                .or(30, ""),
        ];
    };
    let client = family.client();
    let mut words = Vec::new();
    if !cx.narrow() {
        let same = matches!(usual.target, Target::Model(f) if f.client() == client);
        let name = Token::new(tone(same), client.name());
        words.push(match client {
            Client::Antigravity => name.or(18, "Antgrv").or(20, ""),
            _ => name.or(20, ""),
        });
    }
    let (full, name) = (picker::full(family, home), picker::name(family, home));
    let same = usual.target == choice.target && name == family.name();
    let model = Token::new(tone(same), &*full);
    words.push(if full == name {
        model
    } else {
        model.or(30, name)
    });
    if let Some(effort) = choice.effort {
        let same = usual.effort == choice.effort && usual.ultra == choice.ultra;
        words.push(level(effort, choice.ultra, tone(same)).tap(Hit::Raise.tap()));
    }
    words
}

/// `alx 43% ~14h`: who takes it, what is left there, and how long that lasts.
fn left_on(login: &Login, family: Family, cx: &Cx) -> Vec<Token> {
    let code = if login.code.is_empty() {
        &login.name
    } else {
        &login.code
    };
    let mut words = vec![Token::new(Tone::Dim, code).or(50, "")];
    let Some(limit) = forecast::lasts(login, Some(family), cx.now) else {
        return words;
    };
    let left = limit.window.left;
    let tone = if left < LITTLE {
        Tone::Changed
    } else {
        Tone::Text
    };
    words.push(Token::new(tone, format!("{left}%")).gap(" "));
    if let Some(lasts) = limit.lasts.word(cx.now) {
        words.push(Token::new(Tone::Dim, lasts).or(40, "").gap(" "));
    }
    words
}

/// What stands at the right of a model: the login that takes it, or why none does. Only a
/// signed-out login needs the person, so the others have the tone `wait`.
fn who(choice: &Choice, home: &Home, cx: &Cx, wait: Tone) -> Vec<Token> {
    let Target::Model(family) = choice.target else {
        return Vec::new();
    };
    if let Some(back) = picker::away(choice.target, home, cx) {
        let tone = match picker::room(choice.target, home) {
            Room::NoLogin => Tone::Low,
            _ => wait,
        };
        return vec![Token::new(tone, back)];
    }
    if family == Family::Local {
        return vec![Token::new(Tone::Dim, "no limit")];
    }
    if family.client() == Client::OpenCode {
        return vec![Token::new(Tone::Dim, "pay per use")];
    }
    login(choice, home).map_or_else(Vec::new, |login| left_on(login, family, cx))
}

/// The same for a row of each model, all in one form and with their ends below each other.
pub(crate) fn column(choices: &[Choice], room: usize, home: &Home, cx: &Cx) -> Vec<Vec<Piece>> {
    let all: Vec<_> = choices
        .iter()
        .map(|c| who(c, home, cx, Tone::Dim))
        .collect();
    let logins: Vec<_> = (all.iter().filter(|words| words.len() > 1))
        .map(|words| (Vec::new(), words.clone()))
        .collect();
    let mut logins = table(&logins, room as u16).into_iter();
    let ends = all.into_iter().map(|words| match words.len() {
        0 => Vec::new(),
        1 => table(&[(Vec::new(), words)], room as u16)
            .pop()
            .map_or_else(Vec::new, |line| line.right),
        _ => logins.next().map_or_else(Vec::new, |line| line.right),
    });
    ends.collect()
}

/// The heading of the prompt.
pub(crate) fn head(pick: &Pick, home: &Home, cx: &Cx) -> Head {
    Head::of(Which::Prompt)
        .left(what(pick, home, cx))
        .right(who(&pick.choice(home), home, cx, Tone::Changed))
        .tap(Hit::Models.tap())
}

/// Words that do something when they are clicked, with a dot between them.
pub(crate) fn keys(words: &[(&str, Hit)]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    for (word, hit) in words {
        if !pieces.is_empty() {
            pieces.push(Piece::new(Tone::Dim, " · "));
        }
        pieces.push(Piece::tap(Tone::Dim, *word, hit.tap()));
    }
    pieces
}

/// The folder and the keys. Only the width decides on the words of the keys, so another
/// folder never moves them.
pub(crate) fn rest(pick: &Pick, home: &Home, cx: &Cx, open: bool, me: Option<&str>) -> Line {
    let words = match cx.width {
        _ if open => keys(&[("Esc undo", Hit::Undo)]),
        63.. => keys(&[
            ("Tab models", Hit::Models),
            ("Shift+Tab effort", Hit::Raise),
            ("Enter start", Hit::Start),
        ]),
        41.. => keys(&[
            ("⇥ models", Hit::Models),
            ("⇧⇥ effort", Hit::Raise),
            ("↵", Hit::Start),
        ]),
        _ => keys(&[("⇥ models", Hit::Models), ("↵", Hit::Start)]),
    };
    let room = usize::from(cx.width).saturating_sub(picker::width(&words) + 2);
    let folder = pick.choice(home).folder;
    let same = Pick::default().choice(home).folder == folder;
    let shown = folder.map(|path| picker::tail(&picker::short(&path, me), room));
    let shown = shown.filter(|text| !matches!(text.as_str(), "" | "…"));
    let tone = if same { Tone::Dim } else { Tone::Changed };
    let folder = shown.map(|text| Piece::tap(tone, text, Hit::Folders.tap()));
    Line::new(CHOICE, folder.into_iter().collect()).right(words)
}

/// The whole name of what the heading shortens, or why it is less than usual.
pub(crate) fn foot(pick: &Pick, home: &Home, cx: &Cx, on_ultra: bool) -> Foot {
    let choice = pick.choice(home);
    let start = Token::new(Tone::Dim, "↵ start").tap(Hit::Start.tap());
    let why = picker::refusal(pick, home, cx).or_else(|| picker::less(pick, home));
    let left = match (why, choice.target) {
        _ if on_ultra => vec![
            Token::new(
                Tone::Dim,
                "Splits large tasks among agents, uses limits faster",
            )
            .or(10, "Splits large tasks, uses limits faster")
            .or(20, "Uses limits faster"),
        ],
        (Some(why), _) => vec![Token::title(Tone::Low, why, 12)],
        (None, Target::Mission) => vec![Token::new(Tone::Dim, "a manager picks the models")],
        (None, Target::Model(family)) => {
            let release = picker::find(home, family).and_then(|m| m.release.clone());
            let mut words = release.unwrap_or_else(|| family.name().into());
            if let Some(effort) = choice.effort {
                words = format!("{words} {}", effort.name());
            }
            if choice.ultra {
                words += " with Ultra";
            }
            let name = login(&choice, home).map(|login| login.name.clone());
            let name = name.map(|name| Token::title(Tone::Dim, name, 12));
            let words = Token::new(Tone::Dim, words).or(30, "");
            [words].into_iter().chain(name).collect()
        }
    };
    Foot {
        left,
        right: vec![start],
    }
}

/// `Opus max with Ultra` in a sentence.
pub(crate) fn said(choice: &Choice, home: &Home) -> String {
    let Target::Model(family) = choice.target else {
        return "a mission".into();
    };
    let mut words = picker::name(family, home);
    if let Some(effort) = choice.effort {
        words = format!("{words} {}", effort.name());
    }
    if choice.ultra {
        words += " with Ultra";
    }
    words
}
