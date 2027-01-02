// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! The words around the prompt: above it what Enter starts and on which login, below it the
//! folder and the keys, and at the bottom of the screen everything that had to be shortened.

use crate::fit::{self, Token, table};
use crate::forecast;
use crate::names::{Word, last};
use crate::picker::{self, Hit, Pick};
use crate::view::{CHOICE, CellWidth, Cx, Foot, Head, LIST, Line, Piece, Tone, Which};
use vapor_core::choice;
use vapor_core::usage_outlook::short;
use vapor_proto::connection::Selection;
use vapor_proto::dispatch::{Launched, Started};
use vapor_proto::home::{Choice, Client, Effort, Family, Home, Login, LoginState, Room, Target};

/// From this width on, keys are words, such as `Shift+Tab`.
const WORDS: u16 = 63;

/// The login that the person chose for this start, or else the one that the daemon would take.
/// Without it in the list, nobody says a name, because a wrong one is worse than none.
pub(crate) fn login<'a>(choice: &Choice, home: &'a Home) -> Option<&'a Login> {
    let Target::Model(family) = choice.target else {
        return None;
    };
    let first = match &choice.login {
        Some(chosen) => chosen,
        None => {
            let order = picker::find(home, family)?.order_for(choice.effort, choice.ultra);
            order.first()?
        }
    };
    home.usage.logins.iter().find(|login| login.id == *first)
}

/// The three letters of a login. An earlier daemon sends none.
pub(crate) fn code(login: &Login) -> String {
    if !login.code.is_empty() {
        return login.code.clone();
    }
    let letters = login.name.chars().filter(|c| c.is_alphanumeric());
    letters.take(3).collect::<String>().to_lowercase()
}

/// `max`, or `max  Ultra`, which is `max·u` where there is little room.
fn level(effort: Effort, ultra: bool, tone: Tone) -> Token {
    let short = match effort {
        Effort::Medium => "med",
        other => other.name(),
    };
    match (ultra, effort) {
        (true, _) => Token::new(tone, with_ultra(effort.name())).or(15, tight_ultra(short)),
        (false, Effort::Medium) => Token::new(tone, effort.name()).or(10, short),
        (false, _) => Token::new(tone, short),
    }
}

/// `Claude · Opus 5.6 · max`. A word that differs from the default stands out.
fn what(pick: &Pick, home: &Home, cx: &Cx) -> Vec<Token> {
    let choice = pick.choice(home);
    let usual = Pick::default().wanted(home);
    let tone = |same: bool| if same { Tone::Title } else { Tone::Changed };
    let Target::Model(family) = choice.target else {
        return vec![
            Token::new(tone(usual.target == choice.target), "Mission"),
            manager(),
        ];
    };
    let client = family.client();
    let mut words = Vec::new();
    if cx.pictures {
        words.push(crate::tiles::client_mark(client).or(20, ""));
    } else if !cx.narrow()
        && family.name() != client.name()
        && picker::without_client(client, family.name()).is_none()
    {
        let same = matches!(usual.target, Target::Model(f) if f.client() == client);
        let name = Token::new(tone(same), client.name());
        words.push(match client {
            Client::Antigravity => name.or(18, "Antgrv").or(20, ""),
            _ => name.or(20, ""),
        });
    }
    if let Some(id) = &choice.openrouter_model {
        words.push(Token::title(Tone::Changed, id.as_str(), 18));
        return words;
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
    let mut words = vec![Token::new(Tone::Text, code(login)).or(50, "")];
    let Some(limit) = forecast::lasts(login, Some(family), cx.now) else {
        return words;
    };
    let left = limit.window.left;
    words.push(Token::new(Tone::Text, format!("{left}%")).gap(" "));
    if let Some((lasts, tone)) = limit.lasts.estimate(cx.now) {
        words.push(Token::new(tone, lasts).or(40, "").gap(" "));
    }
    words
}

/// What stands at the right of a model: the login that takes it, or why none does. Only a
/// signed-out login needs the person, so the others have the tone `wait`.
fn who(choice: &Choice, home: &Home, cx: &Cx, wait: Tone) -> Vec<Token> {
    let Target::Model(family) = choice.target else {
        return Vec::new();
    };
    if choice.login.is_some() {
        let Some(login) = login(choice, home) else {
            return vec![Token::new(Tone::Low, "unavailable")];
        };
        // Another login with room doesn't help, because the person chose this one.
        let own_pool = forecast::own_pool_room(login, family);
        let why = match login.state {
            LoginState::SignedOut => Some((Tone::Low, "signed out")),
            LoginState::OnHold { .. } => Some((wait, "paused")),
            LoginState::Empty if own_pool == Some(true) => None,
            LoginState::Ready | LoginState::Unknown if own_pool == Some(false) => {
                Some((wait, "no room"))
            }
            LoginState::Empty | LoginState::Kept => Some((wait, "no room")),
            _ => None,
        };
        let mut words = match why {
            Some((tone, why)) => vec![Token::none(), Token::new(tone, why).gap(" ")],
            None => left_on(login, family, cx),
        };
        words[0] = Token::new(Tone::Changed, code(login));
        return words;
    }
    if let Some(back) = picker::away(choice.target, home, cx) {
        let words = |tone| Token::new(tone, back.as_str());
        let words = match picker::room(choice.target, home) {
            Room::NoLogin => words(Tone::Low),
            Room::UsedUp { until: Some(at) } if back.starts_with("back ") => {
                words(wait).or(45, short(at, cx.now, cx.utc_offset))
            }
            _ => words(wait),
        };
        // The last row says the same.
        return vec![words.or(80, "")];
    }
    if family == Family::Local {
        return vec![Token::new(Tone::Dim, "no limit")];
    }
    if family.client() == Client::OpenCode {
        return vec![Token::new(Tone::Dim, "pay per use").or(45, "$")];
    }
    login(choice, home).map_or_else(Vec::new, |login| left_on(login, family, cx))
}

/// The same for a row of each model, all in one form and with their ends below each other.
pub(crate) fn column(choices: &[Choice], room: usize, home: &Home, cx: &Cx) -> Vec<Vec<Piece>> {
    // Its price stands at the name of each model that is paid by use.
    let priced = |c: &Choice| match c.target {
        Target::Model(family) => {
            family.client() == Client::OpenCode && picker::away(c.target, home, cx).is_none()
        }
        Target::Mission | Target::Connection(_) => false,
    };
    let all: Vec<_> = choices
        .iter()
        .map(|c| match priced(c) {
            true => Vec::new(),
            false => who(c, home, cx, Tone::Dim),
        })
        .collect();
    let logins: Vec<_> = (all.iter().filter(|words| words.len() > 1))
        .map(|words| (Vec::new(), words.clone()))
        .collect();
    let mut logins = table(logins, room as u16).into_iter();
    let ends = all.into_iter().map(|words| match words.len() {
        0 => Vec::new(),
        1 => table(vec![(Vec::new(), words)], room as u16)
            .pop()
            .map_or_else(Vec::new, |line| line.right),
        _ => logins.next().map_or_else(Vec::new, |line| line.right),
    });
    ends.collect()
}

fn who_starts(pick: &Pick, home: &Home, cx: &Cx) -> Vec<Token> {
    if pick.unselected(home) {
        return Vec::new();
    }
    if let Some(choice) = pick.shown(home) {
        if let Some(c) = picker::selected(&choice, home) {
            return vec![Token::title(Tone::Changed, &c.id, 8)];
        }
        if picker::connections_only(&choice, home) {
            return Vec::new();
        }
        return who(&choice, home, cx, Tone::Caution);
    }
    picker::away(pick.choice(home).target, home, cx)
        .map(|why| Token::new(Tone::Low, why))
        .into_iter()
        .collect()
}

/// The heading of the prompt.
pub(crate) fn head(pick: &Pick, home: &Home, cx: &Cx) -> Head {
    let choice = pick.choice(home);
    if let Some(c) = picker::selected(&choice, home) {
        let client = Client::for_connection(c);
        return Head::of(Which::Prompt)
            .left(vec![
                Token::new(Tone::Title, client.name())
                    .or(5, crate::tiles::brief(client))
                    .or(10, ""),
                Token::title(Tone::Changed, &c.id, c.id.width().min(12)),
                Token::title(Tone::Title, &c.model, c.model.width().min(9)),
            ])
            .right(vec![Token::new(Tone::Changed, "Pinned")])
            .tap(Hit::Models.tap());
    }
    let only = picker::connections_only(&choice, home);
    if only || pick.unselected(home) || matches!(choice.target, Target::Connection(_)) {
        let action = if picker::blocked(home).is_some() {
            "Check connections"
        } else if pick.unselected(home) && !only {
            "Choose a destination"
        } else if let Some(id) = picker::binding(&choice, home)
            && choice.connection_id() != Some(id)
        {
            "Folder requires"
        } else if choice.connection_id().is_some() {
            "Connection changed"
        } else {
            "Choose a connection"
        };
        let mut left = vec![Token::new(Tone::Changed, action)];
        if let Some(id) = picker::binding(&choice, home) {
            left.push(Token::title(Tone::Title, id, 3).or(40, ""));
        }
        return Head::of(Which::Prompt)
            .left(left)
            .right(vec![Token::new(Tone::Dim, "Tab").or(90, "")])
            .tap(Hit::Models.tap());
    }
    Head::of(Which::Prompt)
        .left(what(pick, home, cx))
        .right(who_starts(pick, home, cx))
        .tap(Hit::Models.tap())
}

/// The heading while somebody speaks. The voice says what it does, and the login stays.
pub(crate) fn head_of_voice(words: Vec<Token>, pick: &Pick, home: &Home, cx: &Cx) -> Head {
    Head::of(Which::Prompt)
        .left(words)
        .right(who_starts(pick, home, cx))
        .tap(Hit::Speak.tap())
}

/// The name of a key, as a word where there is room for it and else as a sign.
pub(crate) const fn key<'a>(cx: &Cx, word: &'a str, sign: &'a str) -> &'a str {
    if cx.width < WORDS { sign } else { word }
}

/// The heading of the names after an `@`, or of the commands after a `/`.
pub(crate) fn picks(commands: bool, cx: &Cx) -> Line {
    let words = cx.width >= WORDS;
    let (name, does) = match commands {
        true if words => ("/ Commands", "Enter run"),
        true => ("/ Commands", "↵ run"),
        false if words => ("@ Pick", "Tab/Space apply"),
        false if cx.narrow() => ("@ Pick", "⇥ apply"),
        false => ("@ Pick", "⇥/Space apply"),
    };
    let arrows = match cx.narrow() {
        _ if words => "arrows · ",
        true => "",
        false => "↑↓ · ",
    };
    let keys = Piece::new(Tone::Dim, format!("{arrows}{does} · "));
    let esc = Piece::tap(Tone::Dim, "Esc text", Hit::Undo.tap());
    Line::heading(LIST, name).right(vec![keys, esc])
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

/// A reason without its last sentence while a list is open. Tab doesn't open the models then.
pub(crate) fn in_the_list(why: String, open: bool) -> String {
    match why.split_once("Press Tab") {
        Some((first, _)) if open => first.trim_end().into(),
        _ => why,
    }
}

/// Why Enter would start nothing.
fn refusal(pick: &Pick, home: &Home, cx: &Cx, open: bool) -> Option<Token> {
    let why = in_the_list(picker::refusal(pick, home, cx)?, open);
    let choice = pick.choice(home);
    if picker::connections_only(&choice, home) || matches!(choice.target, Target::Connection(_)) {
        let short = if picker::blocked(home).is_some() {
            picker::check_command(home)
        } else {
            "Tab connections"
        };
        return Some(
            Token::new(Tone::Caution, why)
                .or(20, short)
                .tap(Hit::Models.tap()),
        );
    }
    Some(in_short(&why, pick, home, cx))
}

/// Two sentences, then only the first one, and then `Opus: back at 6pm`.
fn in_short(why: &str, pick: &Pick, home: &Home, cx: &Cx) -> Token {
    let mut words = Token::new(Tone::Caution, why);
    if let Some((first, _)) = why.split_once(". ") {
        words = words.or(55, format!("{first}."));
    }
    let wanted = pick.wanted(home).target;
    match picker::away(wanted, home, cx) {
        Some(back) => {
            let name = Word::Target(wanted).text();
            words.or(60, format!("{name}: {back}")).or(70, back)
        }
        None => words.or(70, ""),
    }
}

/// The folder in this many cells. One that isn't the usual stands out.
fn folder(pick: &Pick, home: &Home, room: usize, me: Option<&str>) -> Option<Piece> {
    let folder = pick.choice(home).folder;
    let same = Pick::default().choice(home).folder == folder;
    let shown = folder.map(|path| picker::tail(&picker::short(&path, me), room));
    let shown = shown.filter(|text| !matches!(text.as_str(), "" | "…"))?;
    let tone = if same { Tone::Dim } else { Tone::Changed };
    Some(Piece::tap(tone, shown, Hit::Folders.tap()))
}

/// [prompt.choice] Keep the project and a way back ahead of the other keys.
/// While a list is open or the microphone is listening, it owns Esc.
fn project(pick: &Pick, home: &Home, cx: &Cx, undo: bool) -> Option<Vec<Token>> {
    let path = &pick.project(home)?.folder;
    let text = format!("Auto · {}", last(path));
    let reserve = if undo { " · Esc".width() } else { 0 };
    let least = text
        .width()
        .min(usize::from(cx.width).saturating_sub(reserve));
    let name = Token::title(Tone::Changed, text, least).tap(Hit::Folders.tap());
    let mut words = vec![name];
    if undo {
        words.push(
            Token::new(Tone::Dim, "Esc undo")
                .or(40, "Esc")
                .or(96, "")
                .tap(Hit::Undo.tap()),
        );
    }
    if let Some(why) = picker::less(pick, home) {
        words.push(in_short(why.trim_end_matches('.'), pick, home, cx).or(90, ""));
    }
    Some(words)
}

/// The keys of the prompt. Only the width decides on their words, so another folder never
/// moves them.
pub(crate) fn of_prompt(cx: &Cx, voice: bool) -> Vec<(&'static str, Hit)> {
    let (mut keys, speak) = if cx.width < WORDS {
        let keys = vec![("⇥ models", Hit::Models), ("⇧⇥ effort", Hit::Raise)];
        (keys, "F2")
    } else {
        let keys = vec![
            ("Tab models", Hit::Models),
            ("Shift+Tab effort", Hit::Raise),
        ];
        (keys, "F2 voice")
    };
    if voice {
        keys.push((speak, Hit::Speak));
    }
    keys
}

pub(crate) fn of_pick(pick: &Pick, home: &Home, cx: &Cx, voice: bool) -> Vec<(&'static str, Hit)> {
    let choice = pick.choice(home);
    let mut keys = of_prompt(cx, voice);
    let only = picker::connections_only(&choice, home);
    if only || pick.unselected(home) || matches!(choice.target, Target::Connection(_)) {
        keys.retain(|(_, hit)| *hit != Hit::Raise);
    }
    if picker::blocked(home).is_some() {
        keys[0].0 = "Tab review";
    } else if only {
        keys[0].0 = key(cx, "Tab connections", "⇥ connections");
    } else if !home.choices.connections.is_empty() {
        keys[0].0 = key(cx, "Tab models and connections", "⇥ models + API");
    }
    keys
}

/// The folder and the keys, in a row of their own under the prompt of a tall pane.
pub(crate) fn place(
    pick: &Pick,
    home: &Home,
    cx: &Cx,
    words: &[(&str, Hit)],
    undoes: bool,
    me: Option<&str>,
) -> Line {
    let can_undo = undoes && words.iter().any(|(_, hit)| *hit == Hit::Models);
    if let Some(left) = project(pick, home, cx, can_undo) {
        return Line {
            key: CHOICE.into(),
            ..fit::line(left, giving_way(words), cx.width)
        };
    }
    let Some(why) = picker::less(pick, home) else {
        let words = keys(words);
        let room = usize::from(cx.width).saturating_sub(picker::width(&words) + 2);
        let folder = folder(pick, home, room, me);
        return Line::new(CHOICE, folder.into_iter().collect()).right(words);
    };
    let left = folder_and_why(&why, pick, home, cx, 0, me);
    Line {
        key: CHOICE.into(),
        ..fit::line(left, giving_way(words), cx.width)
    }
}

/// The folder and why Enter starts something else than usual, beside this many other cells.
fn folder_and_why(
    why: &str,
    pick: &Pick,
    home: &Home,
    cx: &Cx,
    other: usize,
    me: Option<&str>,
) -> Vec<Token> {
    let why = why.trim_end_matches('.');
    let room = usize::from(cx.width).saturating_sub(why.width() + other + 5);
    let folder = folder(pick, home, room.max(12), me);
    let folder = folder.map(|name| Token::of(name).or(50, ""));
    let why = in_short(why, pick, home, cx);
    folder.into_iter().chain([why]).collect()
}

/// Keys that make room for more important words, the last one first.
fn giving_way(words: &[(&str, Hit)]) -> Vec<Token> {
    let key = |(i, (word, hit)): (usize, &(&str, Hit))| {
        let word = Token::new(Tone::Dim, *word).tap(hit.tap());
        word.or(20 - i as u8, "")
    };
    words.iter().enumerate().map(key).collect()
}

/// The same in the last row of a lower pane, or why Enter wouldn't start this.
pub(crate) fn low_foot(
    pick: &Pick,
    home: &Home,
    cx: &Cx,
    words: &[(&str, Hit)],
    undoes: bool,
    me: Option<&str>,
) -> Foot {
    let right = keys_of(cx, Enter::Start, false);
    if let Some(why) = refusal(pick, home, cx, false) {
        return Foot {
            left: vec![why],
            right,
        };
    }
    if let Some(mut left) = project(pick, home, cx, undoes) {
        left.extend(giving_way(words));
        return Foot { left, right };
    }
    let end = "Enter start".len();
    if let Some(why) = picker::less(pick, home) {
        let mut left = folder_and_why(&why, pick, home, cx, end, me);
        left.extend(giving_way(words));
        return Foot { left, right };
    }
    let used: usize = words.iter().map(|(word, _)| word.width() + 3).sum();
    let room = usize::from(cx.width).saturating_sub(used + end + 2);
    let folder = folder(pick, home, room.max(12), me).map(Token::of);
    let words = words.iter().enumerate().map(|(i, (word, hit))| {
        let word = Token::new(Tone::Dim, *word).tap(hit.tap());
        // The list of models has the levels too, and `/` leads to the voice.
        if i == 0 {
            word
        } else {
            word.or(20 - i as u8, "")
        }
    });
    Foot {
        left: folder.into_iter().chain(words).collect(),
        right,
    }
}

/// What Enter does in the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Enter {
    Start,
    Search,
    /// It takes what is highlighted in a list, and nothing starts.
    Choose,
    /// It does what a command says.
    Run,
    /// It asks about a name that nobody has.
    Check,
    /// It opens what was started last.
    Open,
    /// The open list has nothing to take.
    Nothing,
}

/// What Enter does, after the key that closes an open list.
pub(crate) fn keys_of(cx: &Cx, enter: Enter, open: bool) -> Vec<Token> {
    let undo = Token::new(Tone::Dim, "Esc undo").tap(Hit::Undo.tap());
    let undo = open.then(|| undo.or(5, "Esc").or(6, ""));
    let (does, hit) = match enter {
        Enter::Start => ("start", Hit::Start),
        Enter::Search => ("search", Hit::Start),
        Enter::Choose => ("choose", Hit::Start),
        Enter::Run => ("run", Hit::Start),
        Enter::Check => ("check name", Hit::Start),
        Enter::Open => ("open", Hit::Open),
        Enter::Nothing => return undo.into_iter().collect(),
    };
    let key = if cx.width < WORDS { "↵" } else { "Enter" };
    let does = Token::new(Tone::Dim, format!("{key} {does}")).tap(hit.tap());
    let does = does.or(95, "");
    undo.into_iter().chain([does]).collect()
}

/// Esc makes the name after a command ordinary text, as it does in the list of names.
pub(crate) fn esc_text() -> Token {
    let text = Token::new(Tone::Dim, "Esc text").tap(Hit::Undo.tap());
    text.or(5, "Esc").or(6, "")
}

/// Leads to the page with every key, as long as nothing else needs the room.
pub(crate) fn all_keys() -> Token {
    let words = Token::new(Tone::Dim, "? keys").tap(Hit::Keys.tap());
    words.or(1, "")
}

/// The keys while somebody speaks, and what Enter starts, which the heading doesn't say then.
pub(crate) fn foot_of_voice(keys: Vec<Token>, pick: &Pick, home: &Home, cx: &Cx) -> Foot {
    let choice = pick.choice(home);
    if let Some(c) = picker::selected(&choice, home) {
        return Foot {
            left: payer(c, cx.width.saturating_sub(24)),
            right: keys,
        };
    }
    if pick.unselected(home) || picker::needs_connection(&choice, home) {
        let action = if picker::blocked(home).is_some() {
            "Check connections"
        } else if picker::connections_only(&choice, home) {
            "Choose a connection"
        } else {
            "Choose a destination"
        };
        return Foot {
            left: vec![Token::new(Tone::Dim, action).or(20, "")],
            right: keys,
        };
    }
    let words = match choice.target {
        Target::Mission => Token::new(Tone::Dim, "a mission").or(40, ""),
        Target::Connection(_) => Token::title(Tone::Dim, said(&choice, home), 5),
        Target::Model(family) => {
            let level = level_in_words(choice.effort, choice.ultra);
            let (long, short) = (release(&choice, family, home), picker::full(family, home));
            let words = Token::new(Tone::Dim, format!("{long}{level}"));
            words.or(20, format!("{short}{level}")).or(40, "")
        }
    };
    let login = pick.shown(home).and_then(|c| login(&c, home));
    let mut left = vec![words];
    if let Target::Model(family) = choice.target
        && cx.pictures
    {
        left.insert(0, crate::tiles::client_mark(family.client()).or(15, ""));
    }
    left.extend(login.map(|login| Token::new(Tone::Dim, code(login)).or(10, "")));
    Foot { left, right: keys }
}

/// What Ultra does, while it is highlighted.
pub(crate) fn about_ultra(cx: &Cx, enter: Enter) -> Foot {
    let words = Token::new(
        Tone::Dim,
        "Splits large tasks among agents, uses limits faster",
    );
    let words = words.or(10, "Splits large tasks, uses limits faster");
    Foot {
        left: vec![words.or(20, "Uses limits faster")],
        right: keys_of(cx, enter, true),
    }
}

/// The model picker spells out the release and login code. The prompt has its own heading.
pub(crate) fn foot(pick: &Pick, home: &Home, cx: &Cx, enter: Enter, open: bool) -> Foot {
    let choice = pick.choice(home);
    if matches!(enter, Enter::Start | Enter::Choose)
        && (pick.unselected(home) || picker::needs_connection(&choice, home))
    {
        if picker::blocked(home).is_some() {
            return Foot {
                left: vec![Token::new(Tone::Caution, picker::check_command(home))],
                right: vec![if open {
                    Token::new(Tone::Dim, "Esc undo")
                        .or(1, "Esc")
                        .tap(Hit::Undo.tap())
                } else {
                    Token::new(Tone::Dim, "Tab review")
                        .or(1, "Tab")
                        .tap(Hit::Models.tap())
                }],
            };
        }
        if open {
            return Foot {
                left: vec![
                    Token::new(
                        Tone::Dim,
                        if home.choices.connections.is_empty() {
                            "↑↓ pick a model"
                        } else if picker::connections_only(&choice, home) {
                            "↑↓ pick a connection"
                        } else {
                            "↑↓ model or connection"
                        },
                    )
                    .or(5, "↑↓ pick"),
                ],
                right: vec![Token::new(Tone::Dim, "Esc undo").tap(Hit::Undo.tap())],
            };
        }
        return Foot {
            left: vec![
                Token::new(
                    Tone::Dim,
                    if home.choices.connections.is_empty() {
                        key(cx, "Tab models", "⇥ models")
                    } else if picker::connections_only(&choice, home) {
                        key(cx, "Tab connections", "⇥ connections")
                    } else {
                        key(cx, "Tab models and connections", "⇥ models + API")
                    },
                )
                .tap(Hit::Models.tap()),
            ],
            right: keys_of(cx, Enter::Choose, false),
        };
    }
    // In a tall pane it stands beside the folder.
    let less = picker::less(pick, home).filter(|_| !cx.tall);
    let less = less.map(|why| in_short(&why, pick, home, cx));
    let left = match refusal(pick, home, cx, open).or(less) {
        Some(why) => vec![why],
        // The heading has the model, effort, and login. An empty token suppresses
        // the fallback shortcuts that already appear under the prompt.
        None if !open && enter == Enter::Start && matches!(choice.target, Target::Model(_)) => {
            vec![Token::none()]
        }
        None => pick
            .shown(home)
            .map_or_else(Vec::new, |c| written_out(&c, home, cx)),
    };
    Foot {
        left,
        right: keys_of(cx, enter, open),
    }
}

/// Keep both choices below the list, even when its heading scrolls away.
pub(crate) fn on_connection(c: &Selection, cx: &Cx, enter: Enter) -> Foot {
    let undo = Token::new(Tone::Dim, "Esc undo")
        .or(50, "Esc")
        .tap(Hit::Undo.tap());
    let mut right = vec![undo];
    right.extend(keys_of(cx, enter, false));
    // Room for "Esc undo · Enter choose" and the gap before the keys.
    Foot {
        left: payer(c, cx.width.saturating_sub(25)),
        right,
    }
}

fn payer(c: &Selection, room: u16) -> Vec<Token> {
    vec![
        Token::new(Tone::Dim, picker::source(c)).or(30, ""),
        Token::new(Tone::Dim, "Payer label")
            .or(20, "Payer")
            .or(40, ""),
        Token::title(
            Tone::Title,
            &c.payer,
            c.payer.width().min(usize::from(room)),
        ),
    ]
}

/// What a mission has in place of a model.
fn manager() -> Token {
    Token::new(Tone::Dim, "a manager picks the models")
        .or(10, "a manager picks models")
        .or(20, "a manager picks")
        .or(30, "")
}

fn written_out(choice: &Choice, home: &Home, cx: &Cx) -> Vec<Token> {
    if matches!(choice.target, Target::Connection(_)) {
        let Some(c) = picker::selected(choice, home) else {
            return vec![Token::new(Tone::Caution, "Connection changed")];
        };
        return payer(c, cx.width.saturating_sub(13));
    }
    let Target::Model(family) = choice.target else {
        return vec![manager()];
    };
    let login = login(choice, home);
    whole(
        &release(choice, family, home),
        choice.effort,
        choice.ultra,
        login,
        family.client(),
        cx,
    )
}

/// The release as its client writes it, once a login has said it.
fn release(choice: &Choice, family: Family, home: &Home) -> String {
    if let Some(id) = &choice.openrouter_model {
        return id.as_str().into();
    }
    let release = picker::find(home, family).and_then(|m| m.release.clone());
    release.unwrap_or_else(|| picker::full(family, home))
}

/// A level, and whether Ultra comes on top. Codex counts Ultra among its levels, as the one
/// above `max`.
pub(crate) const fn apart(effort: Option<Effort>, ultra: bool) -> (Option<Effort>, bool) {
    match effort {
        Some(Effort::Ultra) => (Some(Effort::Max), true),
        effort => (effort, ultra),
    }
}

/// `max  Ultra`, where a row has room.
pub(crate) fn with_ultra(level: &str) -> String {
    format!("{level}  Ultra")
}

/// `max·u`, for a tight row.
pub(crate) fn tight_ultra(level: &str) -> String {
    format!("{level}·u")
}

/// ` max with Ultra`, to stand behind a model.
pub(crate) fn level_in_words(effort: Option<Effort>, ultra: bool) -> String {
    let (effort, ultra) = apart(effort, ultra);
    let (space, level) = effort.map_or(("", ""), |effort| (" ", effort.name()));
    let ultra = if ultra { " with Ultra" } else { "" };
    // The list asks for it for every session, so this is one text and not three.
    [space, level, ultra].concat()
}

/// `claude-opus-5-6 max with Ultra · alx`
fn whole(
    release: &str,
    effort: Option<Effort>,
    ultra: bool,
    login: Option<&Login>,
    client: Client,
    cx: &Cx,
) -> Vec<Token> {
    let level = level_in_words(effort, ultra);
    let words = Token::new(Tone::Dim, format!("{release}{level}")).or(30, "");
    let mark = cx
        .pictures
        .then(|| crate::tiles::client_mark(client).or(40, ""));
    let name = login.map(|login| Token::new(Tone::Dim, code(login)));
    mark.into_iter().chain([words]).chain(name).collect()
}

/// Whether something else runs than the heading said. For a model that stood in for the default,
/// the daemon always says that it isn't what the person wants.
pub(crate) fn changed(ran: &Launched, choice: &Choice, stood_in: bool) -> bool {
    let family = choice::release(&ran.model).map(|(family, _)| family);
    let same = |family| {
        let level = Started::new(family, ran.effort).effort;
        choice.target == Target::Model(family) && choice.effort == level
    };
    ran.changed && !(stood_in && family.is_some_and(same))
}

/// What runs in the session that was started, or what will once the daemon knows it.
pub(crate) fn foot_of_started(
    choice: &Choice,
    stood_in: bool,
    id: &str,
    home: &Home,
    cx: &Cx,
) -> Foot {
    let session = home.session(id);
    let ran = session.and_then(|session| Some((session, session.launch.as_ref()?)));
    let left = match ran {
        Some((session, ran)) => {
            let logins = &mut home.usage.logins.iter();
            let login = logins.find(|login| session.login.as_ref() == Some(&login.id));
            let ultra = choice.ultra && !changed(ran, choice, stood_in);
            whole(&ran.model, ran.effort, ultra, login, ran.client, cx)
        }
        None => written_out(choice, home, cx),
    };
    Foot {
        left,
        right: keys_of(cx, Enter::Open, false),
    }
}

/// `Opus max with Ultra` in a sentence.
pub(crate) fn said(choice: &Choice, home: &Home) -> String {
    if matches!(choice.target, Target::Connection(_)) {
        return picker::selected(choice, home).map_or_else(
            || crate::names::words(choice),
            |c| format!("{} on {}", c.model, c.id),
        );
    }
    if let Some(id) = &choice.openrouter_model {
        return id.as_str().into();
    }
    let Target::Model(family) = choice.target else {
        return "a mission".into();
    };
    let level = level_in_words(choice.effort, choice.ultra);
    format!("{}{level}", picker::name(family, home))
}
