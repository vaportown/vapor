// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a prompt will start: the choice line, the board of clients and models with what the
//! chosen one has left, and the lists of names and folders that take the board's place.

use crate::cursor::{Field, Typed};
use crate::names::{Word, last, words};
use crate::view::{CHOICE, CellWidth, Code, Cx, Key, Line, Piece, Tap, Tone, cut, wrap};
use crate::{curve, usage};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use vapor_core::choice;
use vapor_core::strength;
use vapor_core::usage_outlook::{back, client_left, when};
use vapor_proto::home::{
    Choice, Client, Effort, Family, Home, Login, LoginState, Model, ModelRow, Room, Target, Window,
};

/// From this width on, the board has a column for usage and names the exact release.
const WIDE: u16 = 75;
/// How many earlier choices the board offers and Tab goes through.
const RECENT: usize = 3;

/// What a tap on the choice line, the board, or a list does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Hit {
    /// Opens the session that was started last.
    Open,
    /// Opens or closes the board.
    Board,
    /// Raises the effort by one level.
    Raise,
    /// Opens the list of folders.
    Folders,
    MakeDefault,
    Pick(Word),
}

impl Hit {
    pub(crate) fn tap(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub(crate) fn read(tap: &Tap) -> Option<Self> {
        serde_json::from_str(&tap.0).ok()
    }
}

// ---- The choice ----

/// Every model that some login offers.
pub(crate) fn models(home: &Home) -> impl Iterator<Item = &Model> {
    home.models.iter().flat_map(|row| &row.models)
}

fn find(home: &Home, family: Family) -> Option<&Model> {
    models(home).find(|m| m.family == family)
}

fn room(target: Target, home: &Home) -> Room {
    match target {
        // The manager waits for usage by itself.
        Target::Mission => Room::Ready,
        Target::Model(family) => find(home, family).map_or(Room::NoLogin, |m| m.room),
    }
}

/// What the person changed for the next start. Anything absent is the default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Pick {
    target: Option<Target>,
    /// The level they asked for. It stays while they look at a model that lacks it.
    effort: Option<Effort>,
    /// Whether it may split large tasks among agents.
    ultra: Option<bool>,
    pub(crate) folder: Option<String>,
    /// The ID of the login that this start has to use.
    pub(crate) login: Option<String>,
}

/// The last different choices that can be made again, newest first. The default isn't one of
/// them, because Enter alone makes it.
pub(crate) fn recent(home: &Home) -> Vec<Choice> {
    let default = Pick::default().choice(home);
    let mut found: Vec<Choice> = Vec::new();
    for old in &home.choices.recent {
        let offered = match old.target {
            Target::Model(family) => find(home, family).is_some(),
            Target::Mission => !home.models.is_empty(),
        };
        let again = Pick::of(old).choice(home);
        let new = !choice::same(&again, &default) && !found.contains(&again);
        // Without its login it would be another choice.
        if offered && new && again.login == old.login && found.len() < RECENT {
            found.push(again);
        }
    }
    found
}

/// Ultra splits large tasks, so a lower level turns it off, and it raises one that is lower.
/// Codex has it in place of a level, so a low one beside it would promise what doesn't happen.
fn goes_with_ultra(effort: Effort) -> bool {
    effort.is_step() && effort >= Effort::Xhigh
}

impl Pick {
    /// The changes that make this choice again.
    pub(crate) fn of(choice: &Choice) -> Self {
        Self {
            target: Some(choice.target),
            effort: choice.effort,
            ultra: Some(choice.ultra),
            folder: choice.folder.clone(),
            login: choice.login.clone(),
        }
    }

    /// The login that the person chose, while Vapor has it and it runs the chosen model.
    pub(crate) fn named<'a>(&self, home: &'a Home) -> Option<&'a Login> {
        let id = self.login.as_ref()?;
        let Target::Model(family) = self.target.unwrap_or(home.choices.default.target) else {
            return None;
        };
        let logins = &mut home.usage.logins.iter();
        logins.find(|login| login.id == *id && login.client == family.client())
    }

    /// What a start leaves for the next prompt: its folder. The daemon needs a moment to put
    /// that first in its list, and the next Enter may come sooner.
    pub(crate) fn after(started: &Choice) -> Self {
        Self {
            folder: started.folder.clone(),
            ..Self::default()
        }
    }

    /// The exact choice that Enter starts.
    pub(crate) fn choice(&self, home: &Home) -> Choice {
        let default = &home.choices.default;
        let target = self.target.unwrap_or(default.target);
        let (effort, ultra) = match target {
            Target::Mission => (None, false),
            Target::Model(family) => {
                let usual = || choice::usual(&home.choices, family);
                let want = self.effort.unwrap_or_else(usual);
                let model = find(home, family);
                let effort = model.map_or(Some(want), |m| choice::fit(&m.efforts, want));
                let saved = default.ultra && default.target == target;
                let can = model.is_none_or(|m| m.efforts.contains(&Effort::Ultra));
                (effort, can && self.ultra.unwrap_or(saved))
            }
        };
        let folder = self.folder.as_ref().or(home.choices.folders.first());
        Choice {
            target,
            effort,
            ultra,
            folder: folder.cloned(),
            login: self.named(home).map(|login| login.id.clone()),
        }
    }

    /// Whether Ctrl+S would change the default.
    pub(crate) fn differs(&self, home: &Home) -> bool {
        // A login is chosen for one start, and it never becomes the default.
        let choice = Choice {
            login: None,
            ..self.choice(home)
        };
        !choice::same(&choice, &Self::default().choice(home))
    }

    /// One level up, then the highest one with Ultra, and then the lowest again. A model that
    /// sets its own effort has none to raise.
    pub(crate) fn raise(&mut self, home: &Home) {
        let choice = self.choice(home);
        if let Target::Model(family) = choice.target
            && let Some(model) = find(home, family)
            && let Some(effort) = choice.effort
        {
            let next = strength::raise(effort, &model.efforts);
            let last = next.is_none_or(|next| next <= effort);
            let ultra = last && !choice.ultra && model.efforts.contains(&Effort::Ultra);
            if !ultra {
                self.effort = next;
            }
            self.ultra = Some(ultra);
        }
    }

    /// The last choice, then older ones, and then the default again.
    pub(crate) fn turn(&mut self, home: &Home) {
        let now = self.choice(home);
        let recent = recent(home);
        let here = recent.iter().position(|c| choice::same(c, &now));
        let next = recent.get(here.map_or(0, |at| at + 1));
        self.target = next.map(|c| c.target);
        self.effort = next.and_then(|c| c.effort);
        self.ultra = next.map(|c| c.ultra);
        self.login = next.and_then(|c| c.login.clone());
    }

    pub(crate) fn take(&mut self, word: &Word, home: &Home) {
        match word {
            Word::Again(choice) => {
                self.target = Some(choice.target);
                self.effort = choice.effort;
                self.ultra = Some(choice.ultra);
                self.login = choice.login.clone();
            }
            Word::Client(client) => {
                let usual = choice::first_model(&home.choices, *client);
                let row = home.models.iter().find(|row| row.client == *client);
                let families = || row.iter().flat_map(|r| &r.models).map(|m| m.family);
                let strongest = || strength::models(*client).iter().copied();
                let family = families().find(|f| *f == usual);
                let family = family.or_else(|| strongest().find(|f| families().any(|x| x == *f)));
                let family = family.or_else(|| families().next());
                self.target = family.map(Target::Model).or(self.target);
            }
            Word::Target(target) => self.target = Some(*target),
            Word::Effort(Effort::Ultra) => {
                self.ultra = Some(true);
                if !self.choice(home).effort.is_none_or(goes_with_ultra) {
                    self.effort = Some(Effort::Max);
                }
            }
            Word::Effort(effort) => {
                self.effort = Some(*effort);
                if !goes_with_ultra(*effort) {
                    self.ultra = Some(false);
                }
            }
            Word::Folder(path) => self.folder = Some(path.clone()),
            Word::Folders => {}
        }
    }
}

// ---- Words ----

/// The number of a release as people say it, such as `5.6` or `7`.
fn number(id: &str) -> Option<String> {
    let (_, mut version) = choice::release(id)?;
    // The last part is the date of a snapshot.
    version.truncate(3);
    while version.len() > 1 && version.last() == Some(&0) {
        version.pop();
    }
    let parts: Vec<_> = version.iter().map(u32::to_string).collect();
    (!parts.is_empty()).then(|| parts.join("."))
}

/// `Opus`, or `Opus 5.5` while no login with a newer one has room.
pub(crate) fn name(family: Family, home: &Home) -> String {
    let older = find(home, family).filter(|m| m.newest.is_some());
    match older.and_then(|m| number(m.release.as_deref()?)) {
        Some(number) => format!("{} {number}", family.name()),
        None => family.name().into(),
    }
}

/// Why a start gets less than usual: an older release, or a lower level than the one that
/// the person made its default.
pub(crate) fn less(pick: &Pick, home: &Home) -> Option<String> {
    let choice = pick.choice(home);
    let Target::Model(family) = choice.target else {
        return None;
    };
    let model = find(home, family).filter(|m| m.room == Room::Ready)?;
    if let Some(newest) = model.newest.as_deref().and_then(number) {
        return Some(format!("No login with {newest} has room."));
    }
    if pick.ultra == Some(true) && !choice.ultra {
        return Some(match family.client() {
            Client::Claude | Client::Codex => "No login with room offers Ultra.".into(),
            Client::Antigravity | Client::OpenCode => format!("{} has no Ultra.", family.name()),
        });
    }
    // Only a level that the person saved for this model says that some login has it.
    let usual = choice::saved_level(&home.choices, family)?;
    let lower = pick.effort.is_none() && choice.effort.is_some_and(|level| level < usual);
    lower.then(|| format!("No login with room offers {}.", usual.name()))
}

/// OpenCode's models cost money for each start, except the one on this computer.
fn pays(family: Family) -> bool {
    family.client() == Client::OpenCode && family != Family::Local
}

/// A path as a person writes it. `me` is their own folder.
pub(crate) fn short(path: &str, me: Option<&str>) -> String {
    match me.and_then(|me| path.strip_prefix(me)) {
        Some("") => "~".into(),
        Some(rest) if rest.starts_with('/') => format!("~{rest}"),
        _ => path.into(),
    }
}

/// The end of a path in at most `width` cells, because its last folder says the most.
fn tail(path: &str, width: usize) -> String {
    tail_by(path, width, CellWidth::width)
}

fn tail_by(path: &str, width: usize, mut cells: impl FnMut(&str) -> usize) -> String {
    let mut end = path.len();
    let mut room = width;
    let mut suffix = None;
    // Count each folder with its slash. Only the whole path can use the ellipsis cell.
    let starts = path.rmatch_indices('/').map(|(at, _)| at);
    for at in starts.chain([0]) {
        let Some(left) = room.checked_sub(cells(&path[at..end])) else {
            break;
        };
        if at == 0 {
            return path.into();
        }
        if left > 0 && at + 1 < path.len() {
            suffix = Some(&path[at..]);
        }
        room = left;
        end = at;
    }
    match suffix {
        Some(end) => format!("…{end}"),
        None => cut(last(path), width),
    }
}

/// A hold and an empty login both give the model no room. When logins differ,
/// the board doesn't know which of them offer this model.
fn on_hold(target: Target, home: &Home) -> bool {
    let Target::Model(family) = target else {
        return false;
    };
    let mut logins = home
        .usage
        .logins
        .iter()
        .filter(|l| l.client == family.client())
        .peekable();
    logins.peek().is_some() && logins.all(|l| matches!(l.state, LoginState::OnHold { .. }))
}

/// Why something can't start, or when it comes back.
fn away(target: Target, home: &Home, cx: &Cx) -> Option<String> {
    match room(target, home) {
        Room::Ready => None,
        Room::UsedUp { .. } if on_hold(target, home) => Some("on hold".into()),
        Room::UsedUp { until: Some(at) } => Some(back(at, cx.now, cx.utc_offset)),
        Room::UsedUp { until: None } => Some("no room".into()),
        Room::NoLogin => Some("signed out".into()),
    }
}

/// Why the login that the person chose can't start this model, as far as the screen knows. The
/// daemon looks again, also at a limit that only this model has.
fn refuses(login: &Login, model: &str) -> Option<String> {
    let who = &login.name;
    Some(match login.state {
        LoginState::Ready | LoginState::Unknown => return None,
        LoginState::SignedOut => format!("{who} is signed out."),
        LoginState::OnHold { .. } => format!("{who} is on hold."),
        LoginState::Parked => format!("{who} isn't the active login."),
        LoginState::Empty | LoginState::Kept => format!("{who} has no room for {model}."),
    })
}

/// Why this choice can't start, if it can't. Vapor never picks another model by itself.
pub(crate) fn refusal(pick: &Pick, home: &Home, cx: &Cx) -> Option<String> {
    let target = pick.choice(home).target;
    let name = Word::Target(target).text();
    if let Some(login) = pick.named(home) {
        return refuses(login, &name);
    }
    Some(match room(target, home) {
        Room::Ready => return None,
        Room::NoLogin => format!("No signed-in login offers {name}."),
        Room::UsedUp { until } => {
            let why = if on_hold(target, home) {
                format!("Every login for {name} is on hold.")
            } else {
                format!("No login has room for {name}.")
            };
            match until {
                Some(at) => format!("{why} It's {}.", back(at, cx.now, cx.utc_offset)),
                None => why,
            }
        }
    })
}

/// A word to click, with the space on both sides that the highlight needs.
fn word(tone: Tone, text: &str, does: Word) -> Piece {
    Piece::tap(tone, format!(" {text} "), Hit::Pick(does).tap())
}

fn space(cells: usize) -> Option<Piece> {
    (cells > 0).then(|| Piece::new(Tone::Text, " ".repeat(cells)))
}

fn width(pieces: &[Piece]) -> usize {
    pieces.iter().map(Piece::width).sum()
}

// ---- The choice line ----

/// Says what Enter will do. A word that differs from the default is brighter.
pub(crate) fn choice_line(
    pick: &Pick,
    home: &Home,
    cx: &Cx,
    board: bool,
    me: Option<&str>,
) -> Line {
    let choice = pick.choice(home);
    let usual = Pick::default().choice(home);
    let tone = |same: bool| if same { Tone::Dim } else { Tone::Changed };
    let mut left = Vec::new();
    let mut note = away(choice.target, home, cx).map(|back| Piece::new(Tone::Low, back));
    match choice.target {
        Target::Mission => {
            left.push(Piece::new(tone(usual.target == choice.target), "Mission"));
            if !cx.narrow() {
                left.push(Piece::new(Tone::Dim, "  a manager picks the models"));
            }
        }
        Target::Model(family) => {
            let client = family.client();
            let same = matches!(usual.target, Target::Model(f) if f.client() == client);
            left.push(Piece::new(tone(same), client.name()));
            left.extend(space(2));
            let name = name(family, home);
            let same = usual.target == choice.target && name == family.name();
            left.push(Piece::new(tone(same), name));
            if let Some(effort) = choice.effort {
                left.extend(space(2));
                let same = home.choices.default.effort == choice.effort;
                left.push(Piece::tap(tone(same), effort.name(), Hit::Raise.tap()));
            }
            if choice.ultra {
                left.extend(space(2));
                left.push(Piece::tap(tone(usual.ultra), "Ultra", Hit::Raise.tap()));
            }
            let release = find(home, family).and_then(|m| m.release.as_deref());
            let about = if pays(family) {
                Some("pay per use")
            } else {
                release.filter(|_| board && cx.width >= WIDE)
            };
            note = note.or(about.map(|text| Piece::new(Tone::Dim, cut(text, 28))));
        }
    }

    let all = usize::from(cx.width);
    let mut right: Vec<Piece> = note.into_iter().collect();
    // On a phone, the model and when it is back say more than the client's name.
    if left.len() > 2 && width(&left) + 2 + width(&right) > all {
        left.drain(..2);
    }
    if let Some(folder) = &choice.folder {
        let gap = space(if right.is_empty() { 0 } else { 3 });
        right.extend(gap);
        let full = short(folder, me);
        let shown = if cx.narrow() { last(&full) } else { &full };
        let shown = tail(shown, all.saturating_sub(width(&left) + 2 + width(&right)));
        if matches!(shown.as_str(), "" | "…") {
            right.truncate(1);
        } else {
            let same = usual.folder == choice.folder;
            right.push(Piece::tap(tone(same), shown, Hit::Folders.tap()));
        }
    }
    Line {
        tap: Some(Tap(Hit::Board.tap())),
        ..Line::new(CHOICE, left).right(right)
    }
}

// ---- The board ----

/// The board while it is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Board {
    /// What Esc goes back to.
    pub(crate) before: Pick,
    /// The column that Up and Down keep to, also past a mission, which has none.
    column: usize,
}

/// The row and the column of a target. A mission stands below the clients.
fn place(target: Target, home: &Home) -> (usize, Option<usize>) {
    if let Target::Model(family) = target {
        for (r, row) in home.models.iter().enumerate() {
            if let Some(c) = row.models.iter().position(|m| m.family == family) {
                return (r, Some(c));
            }
        }
    }
    (home.models.len(), None)
}

impl Board {
    pub(crate) fn open(pick: &Pick, home: &Home) -> Self {
        let usual = place(home.choices.default.target, home).1;
        let mut board = Self {
            before: pick.clone(),
            column: usual.unwrap_or(1),
        };
        board.follow(pick, home);
        board
    }

    /// Keeps to the column of a choice that didn't come from an arrow.
    pub(crate) fn follow(&mut self, pick: &Pick, home: &Home) {
        if let Some(column) = place(pick.choice(home).target, home).1 {
            self.column = column;
        }
    }

    /// An arrow moves to the neighbour that the person sees, and from one edge to the other.
    /// False for any other key.
    pub(crate) fn step(&mut self, code: Code, pick: &mut Pick, home: &Home) -> bool {
        let (row, column) = place(pick.choice(home).target, home);
        let rows = home.models.len() + 1;
        let across = home.models.get(row).map_or(0, |r| r.models.len());
        let to = match code {
            Code::Up | Code::Down => around(row, rows, code == Code::Down),
            Code::Left | Code::Right => {
                if let Some(column) = column {
                    self.column = around(column, across, code == Code::Right);
                }
                row
            }
            _ => return false,
        };
        let models = home.models.get(to).map_or(&[][..], |r| &r.models);
        let last = models.len().saturating_sub(1);
        let model = models.get(self.column.min(last));
        pick.target = Some(model.map_or(Target::Mission, |m| Target::Model(m.family)));
        true
    }
}

/// The next place in a list, and from its end to its start.
pub(crate) fn around(at: usize, len: usize, forward: bool) -> usize {
    match (len, forward) {
        (0, _) => 0,
        (_, true) => (at + 1) % len,
        (_, false) => (at + len - 1) % len,
    }
}

/// Where the words of the board begin.
struct Grid {
    width: usize,
    columns: [usize; 3],
    /// Cells between two words that don't stand in columns.
    gap: usize,
}

impl Grid {
    fn new(cx: &Cx) -> Self {
        let (columns, gap) = match cx.width {
            _ if cx.narrow() => ([12, 20, 30], 2),
            ..WIDE => ([14, 26, 38], 3),
            _ => ([14, 27, 40], 3),
        };
        Self {
            width: cx.width.into(),
            columns,
            gap,
        }
    }

    /// A label and its words. A word takes the next free column, or follows the one before
    /// it when `flow` is on or no column is left. A row without a label goes on from the row
    /// above.
    fn row(&self, key: &str, label: Option<Piece>, words: &[Piece], flow: bool) -> Line {
        let columns = &self.columns[..if flow { 1 } else { 3 }];
        let mut line = Line::new(key, Vec::new());
        // The cells in use. The first letter of a word stands at least one cell after them,
        // because of the space that every word begins with.
        let mut used = match label {
            Some(label) => {
                let used = label.width();
                line.left.push(label);
                used
            }
            None => {
                line.indent = columns[0] as u16;
                columns[0] - 1
            }
        };
        for word in words {
            let next = columns.iter().copied().find(|c| *c > used);
            let column = next.unwrap_or(used + self.gap - 1);
            line.left.extend(space(column - 1 - used));
            used = column - 1 + word.width();
            line.left.push(word.clone());
        }
        line
    }

    /// How many of these words fit in a row. The loop cuts a single word that doesn't.
    fn fit(&self, words: &[Piece], flow: bool) -> usize {
        let fits = |n: &usize| {
            let line = self.row("", None, &words[..*n], flow);
            // The spaces around the words hang over both ends of the row.
            usize::from(line.indent) + width(&line.left) <= self.width + 2
        };
        (1..=words.len()).take_while(fits).last().unwrap_or(1)
    }

    /// The words in as many rows as they need, with at most `most` in one.
    fn rows(&self, label: Piece, words: &[Piece], flow: bool, most: usize) -> Vec<Line> {
        let key = match &label {
            Piece::Text { text, .. } => text.clone(),
            _ => String::new(),
        };
        let (mut label, mut rest) = (Some(label), words);
        let mut lines = Vec::new();
        while !rest.is_empty() {
            let (row, after) = rest.split_at(self.fit(rest, flow).min(most));
            lines.push(self.row(&key, label.take(), row, flow));
            rest = after;
        }
        lines
    }
}

/// On a phone, every row has a blank one under it for a thumb.
fn thumb(cx: &Cx) -> Option<Line> {
    cx.narrow().then(Line::blank)
}

/// The rows of the board. `text` says whether there is a prompt to start.
pub(crate) fn board(pick: &Pick, home: &Home, cx: &Cx, text: bool, me: Option<&str>) -> Vec<Line> {
    let grid = Grid::new(cx);
    let choice = pick.choice(home);
    let label = |text: &str| Some(Piece::new(Tone::Dim, text));
    // A model without room is dim, and can be looked at.
    let ready = |target| match room(target, home) {
        Room::Ready => Tone::Text,
        _ => Tone::Dim,
    };
    let tone = |target| {
        if target == choice.target {
            Tone::On
        } else {
            ready(target)
        }
    };
    let mut lines = Vec::new();

    for row in &home.models {
        let model = |m: &Model| {
            let target = Target::Model(m.family);
            word(tone(target), m.family.name(), Word::Target(target))
        };
        let words: Vec<_> = row.models.iter().map(model).collect();
        let note = note(row, choice.target, home, cx).filter(|_| cx.width >= WIDE);
        let client = Hit::Pick(Word::Client(row.client)).tap();
        let label = Piece::tap(Tone::Dim, row.client.name(), client);
        let mut rows = grid.rows(label, &words, false, words.len());
        if let Some(first) = rows.first_mut() {
            first.right.extend(note);
        }
        lines.extend(rows);
        lines.extend(thumb(cx));
    }

    let mission = Word::Target(Target::Mission);
    let room = grid.width.saturating_sub(grid.columns[0]);
    let about = [
        "A manager picks the models and keeps the work going",
        "A manager picks the models",
        "a manager picks models",
        "a manager picks",
    ];
    let about = about.into_iter().find(|words| words.len() <= room);
    let mut left = vec![word(tone(Target::Mission), "Mission", mission.clone())];
    left.extend(space(grid.columns[0] - "Mission ".len()));
    left.push(Piece::new(Tone::Dim, about.unwrap_or_default()));
    lines.push(Line {
        tap: Some(Tap(Hit::Pick(mission).tap())),
        ..Line::new("Mission", left)
    });
    lines.push(Line::blank());

    lines.extend(effort_rows(&grid, &choice, home));
    lines.extend(thumb(cx));

    let again = |c: Choice| word(ready(c.target), &words(&c), Word::Again(c));
    let recent: Vec<_> = recent(home).into_iter().map(again).collect();
    let tab = !recent.is_empty();
    if tab {
        let fit = grid.fit(&recent, cx.narrow());
        lines.push(grid.row("Recent", label("Recent"), &recent[..fit], cx.narrow()));
        lines.extend(thumb(cx));
    }

    let folder = |path: &String| {
        let full = short(path, me);
        let shown = if cx.narrow() { last(&full) } else { &full };
        word(Tone::Text, &tail(shown, 24), Word::Folder(path.clone()))
    };
    let mut folders: Vec<_> = home.choices.folders.iter().take(3).map(folder).collect();
    folders.push(Piece::tap(Tone::Text, " Other… ", Hit::Folders.tap()));
    while folders.len() > 1 && grid.fit(&folders, cx.narrow()) < folders.len() {
        folders.remove(folders.len() - 2);
    }
    lines.push(grid.row("Folder", label("Folder"), &folders, cx.narrow()));
    lines.push(Line::blank());

    // The row stays when there is nothing to save, so that nothing below it moves.
    let save = |text: &str| {
        if !pick.differs(home) {
            return Line::blank();
        }
        let tap = Hit::MakeDefault.tap();
        Line {
            tap: Some(Tap(tap.clone())),
            ..Line::new("default", vec![Piece::tap(Tone::Text, text, tap)])
        }
    };
    if cx.narrow() {
        lines.push(save("Make this the default"));
        return lines;
    }
    let mut keys = vec![if text { "Enter start" } else { "Enter choose" }];
    keys.extend(tab.then_some("Tab recent"));
    keys.extend(["Shift+Tab effort", "Esc undo"]);
    let wide = cx.width >= WIDE;
    let gap = if wide { "    " } else { "   " };
    if keys.join(gap).len() > grid.width {
        keys.remove(0);
    }
    let line = Line::new("keys", vec![Piece::new(Tone::Dim, keys.join(gap))]);
    if wide {
        lines.push(line.right(save("Ctrl+S default").left));
    } else {
        lines.extend([line, save("Ctrl+S make this the default")]);
    }
    lines
}

/// What the chosen model has left, for the column beside the board: the logins that can run
/// it, in the order in which Vapor takes them, each with the curve of its week. With few rows,
/// the curves go first.
pub(crate) fn preview(pick: &Pick, home: &Home, cx: &Cx) -> Vec<Line> {
    let choice = pick.choice(home);
    let mut lines = vec![Line::new("", vec![Piece::new(Tone::Title, words(&choice))])];
    let about = |text: &str| {
        let rows = wrap(text, cx.width.into(), 0).into_iter();
        rows.map(|row| Line::new("", vec![Piece::new(Tone::Dim, row)]))
    };
    let Target::Model(family) = choice.target else {
        lines.extend(about(
            "A manager picks the models and keeps the work going.",
        ));
        return lines;
    };
    let model = find(home, family);
    let release = model.and_then(|m| m.release.as_deref());
    let release = release.map(|id| Piece::new(Tone::Dim, id));
    lines[0].right.extend(release);

    let all = &home.usage.logins;
    let order = model
        .iter()
        .flat_map(|m| m.order_for(choice.effort, choice.ultra));
    let login = |id: &String| all.iter().find(|login| login.id == *id);
    let logins: Vec<_> = order.filter_map(login).collect();
    let names: Vec<_> = logins.iter().map(|login| usage::name(login, all)).collect();
    let who = match (refusal(pick, home, cx), &names[..]) {
        (Some(why), _) => why,
        (None, []) if pays(family) => "You pay for each use, so it has no limit.".into(),
        (None, []) if family == Family::Local => "It runs here, so it has no limit.".into(),
        (None, []) => String::new(),
        (None, [only]) => format!("Uses {only}."),
        (None, [first, then @ ..]) => format!("Uses {first} first, then {}.", then.join(", then ")),
    };
    lines.extend(about(&who));
    lines.extend(less(pick, home).iter().flat_map(|why| about(why)));

    let named = logins.iter().zip(&names);
    let rows = named.map(|(login, name)| login_rows(login, name, family, cx));
    let rows: Vec<_> = rows.collect();
    let used = lines.len() + rows.iter().map(|rows| rows.len() + 1).sum::<usize>();
    let free = usize::from(cx.rows).saturating_sub(used) / rows.len().max(1);
    // The days stand below a curve, and a blank row on each side of the login's other limits.
    let high = free.saturating_sub(3).min(8) as u16;
    for (login, mut rows) in logins.into_iter().zip(rows) {
        lines.push(Line::blank());
        if high >= 3 {
            let mut week = curve::week(login, high, cx);
            if rows.len() > 1 {
                week.push(Line::blank());
            }
            rows.splice(1..1, week);
            rows.push(Line::blank());
        }
        lines.extend(rows);
    }
    lines
}

/// The limits of a login that count for this model, the one for every model first.
fn limits(login: &Login, family: Family) -> impl Iterator<Item = &Window> {
    let counts = move |limit: &&Window| limit.only.is_none_or(|only| only == family);
    login.windows.iter().filter(counts)
}

/// A row for each limit. The login's name takes the place of the first one's.
fn login_rows(login: &Login, name: &str, family: Family, cx: &Cx) -> Vec<Line> {
    let dim = |text: String| Piece::new(Tone::Dim, text);
    let row = |limit: &Window| {
        let back = limit.resets.map(|at| when(at, cx.now, cx.utc_offset));
        let mut right = Vec::from_iter(back.map(|at| dim(format!("resets {at}   "))));
        right.push(Piece::new(Tone::Text, format!("{}%", limit.left)));
        Line::new("", vec![dim(limit.name.clone())]).right(right)
    };
    let mut rows: Vec<_> = limits(login, family).map(row).collect();
    if rows.is_empty() {
        rows.push(Line::default().right(vec![dim("not read yet".into())]));
    }
    let head = &mut rows[0];
    head.left = vec![Piece::new(Tone::Text, name)];
    let many = if login.sessions == 1 { "" } else { "s" };
    let sessions = dim(format!("   {} session{many}", login.sessions));
    let all = width(&head.left) + sessions.width() + 2 + width(&head.right);
    if login.sessions > 0 && all <= usize::from(cx.width) {
        head.left.push(sessions);
    }
    rows
}

/// What stands at the end of a client's row.
fn note(row: &ModelRow, target: Target, home: &Home, cx: &Cx) -> Option<Piece> {
    if row.models.iter().any(|m| target == Target::Model(m.family))
        && let Some(back) = away(target, home, cx)
    {
        return Some(Piece::new(Tone::Low, back));
    }
    // The client is away while all of its models are, until the first one is back.
    let first = row.models.iter().min_by_key(|m| match m.room {
        Room::Ready => (0, 0),
        Room::UsedUp { until } => (1, until.unwrap_or(u64::MAX)),
        Room::NoLogin => (2, 0),
    });
    let words = match first.and_then(|m| away(Target::Model(m.family), home, cx)) {
        Some(back) => back,
        None if row.models.iter().any(|m| pays(m.family)) => "pay per use".into(),
        None => format!("{}% left", client_left(&home.usage.logins, row.client)?),
    };
    Some(Piece::new(Tone::Dim, words))
}

/// The levels of the chosen model. There are as many rows as any model needs, so that
/// nothing moves on the way from one model to the next.
fn effort_rows(grid: &Grid, choice: &Choice, home: &Home) -> Vec<Line> {
    let words = |levels: &[Effort]| -> Vec<Piece> {
        let word = |e: &Effort| {
            let ultra = *e == Effort::Ultra;
            let on = choice.effort == Some(*e) || (ultra && choice.ultra);
            let tone = if on { Tone::On } else { Tone::Text };
            let name = if ultra { "Ultra" } else { e.name() };
            word(tone, name, Word::Effort(*e))
        };
        levels.iter().map(word).collect()
    };
    // Four in a row when they don't all fit, as on a phone.
    let rows = |levels: &[Effort]| {
        let words = words(levels);
        let all = grid.fit(&words, true) == words.len();
        let most = if all { words.len() } else { 4 };
        grid.rows(Piece::new(Tone::Dim, "Effort"), &words, true, most)
    };
    let most = models(home).map(|m| rows(&m.efforts).len()).max();

    let model = match choice.target {
        Target::Model(family) => find(home, family),
        Target::Mission => None,
    };
    let mut lines = rows(model.map_or(&[], |m| &m.efforts));
    if lines.is_empty() {
        let who = match choice.target {
            Target::Mission => "the manager sets it",
            Target::Model(_) => "the model sets it",
        };
        let mut left = vec![Piece::new(Tone::Dim, "Effort")];
        left.extend(space(grid.columns[0] - "Effort".len()));
        left.push(Piece::new(Tone::Dim, who));
        lines.push(Line::new("Effort", left));
    }
    lines.resize_with(most.unwrap_or(1).max(1), Line::blank);
    lines
}

// ---- The lists ----

/// The part of a list that shows: a phone's keyboard covers the rest.
fn shown(at: usize, len: usize, cx: &Cx) -> std::ops::Range<usize> {
    let most = if cx.narrow() { 4 } else { 6 };
    let top = (at + 1).saturating_sub(most);
    top..len.min(top + most)
}

/// The names that fit what is typed, one in a row.
pub(crate) fn list(names: &[Word], at: usize, home: &Home, cx: &Cx, me: Option<&str>) -> Vec<Line> {
    let mut lines = Vec::new();
    for i in shown(at, names.len(), cx) {
        let name = &names[i];
        let target = match name {
            Word::Target(target) => Some(*target),
            Word::Again(choice) => Some(choice.target),
            _ => None,
        };
        let about = match (name, target) {
            (Word::Folder(path), _) => short(path, me),
            (Word::Folders, _) => "lists your folders".into(),
            (Word::Effort(_), _) => "effort".into(),
            (Word::Client(_), _) => {
                let mut pick = Pick::default();
                pick.take(name, home);
                Word::Target(pick.choice(home).target).text()
            }
            (_, Some(Target::Model(family))) => family.client().name().into(),
            _ => "a manager picks models".into(),
        };
        let back = target.and_then(|t| away(t, home, cx));
        let tone = match &back {
            _ if i == at => Tone::On,
            None => Tone::Text,
            Some(_) => Tone::Dim,
        };
        let text = name.text();
        let mut left = vec![word(tone, &text, name.clone())];
        // The word starts one cell early, so the space after it is the next cell.
        left.extend(space(12_usize.saturating_sub(text.width()).max(1)));
        left.push(Piece::new(Tone::Dim, about));
        let right = back.map(|back| Piece::new(Tone::Dim, back));
        lines.push(Line {
            tap: Some(Tap(Hit::Pick(name.clone()).tap())),
            ..Line::new(format!("name {i}"), left).right(right.into_iter().collect())
        });
        lines.extend(thumb(cx));
    }
    lines
}

/// The list of folders, with a field to find one or to type another.
#[derive(Debug, Clone)]
pub(crate) struct Folders {
    field: Field,
    at: usize,
    /// Only this Tab can still add letters. Editing or closing the field drops it.
    pending: Option<Arc<OnceLock<String>>>,
}

impl Folders {
    pub(crate) fn open() -> Self {
        Self {
            field: Field::one_line(),
            at: 0,
            pending: None,
        }
    }

    fn path(typed: &str, me: Option<&str>) -> Option<String> {
        match (typed.strip_prefix('~'), me) {
            (Some(rest), Some(me)) if rest.is_empty() || rest.starts_with('/') => {
                Some(format!("{me}{rest}"))
            }
            _ => typed.starts_with('/').then(|| typed.to_owned()),
        }
    }

    /// Tab on a search or on another highlighted row still picks that folder.
    pub(crate) fn complete(
        &mut self,
        me: Option<&str>,
        reader: Option<&mut crate::run::FolderReader>,
    ) -> bool {
        let typed = self.field.text();
        let Some(path) = Self::path(typed, me).filter(|_| self.at == 0) else {
            return false;
        };
        if self.field.at() != typed.len() || self.pending.is_some() {
            return true;
        }
        if typed == "~" {
            self.field.insert("/");
        } else if let Some(reader) = reader {
            self.pending = Some(reader.lookup(path));
        }
        true
    }

    pub(crate) fn completed(&mut self) {
        if let Some(rest) = self.pending.as_ref().and_then(|p| p.get()) {
            self.field.insert(rest);
            self.pending = None;
        }
    }

    /// The path that was typed, if it is one, and then the folders that have these letters.
    fn matches(&self, home: &Home, me: Option<&str>) -> Vec<String> {
        let typed = self.field.text().trim();
        let path = Self::path(typed, me).map(|p| match p.trim_end_matches('/') {
            "" => "/".to_owned(),
            p => p.to_owned(),
        });
        let letters = typed.to_lowercase();
        let known = home.choices.folders.iter().filter(|p| {
            short(p, me).to_lowercase().contains(&letters) && path.as_ref() != Some(*p)
        });
        path.clone().into_iter().chain(known.cloned()).collect()
    }

    pub(crate) fn chosen(&self, home: &Home, me: Option<&str>) -> Option<String> {
        // Enter arriving with Tab must not choose the unfinished path.
        if self.pending.is_some() {
            return None;
        }
        self.matches(home, me).into_iter().nth(self.at)
    }

    pub(crate) fn paste(&mut self, text: &str) {
        self.pending = None;
        self.field.paste(text);
        self.at = 0;
    }

    pub(crate) fn key(&mut self, key: Key, home: &Home, cx: &Cx, me: Option<&str>) {
        self.pending = None;
        let len = self.matches(home, me).len();
        match key.code {
            Code::Up | Code::Down => self.at = around(self.at, len, key.code == Code::Down),
            _ if self.field.key(key, cx) == Typed::Changed => self.at = 0,
            _ => {}
        }
    }

    pub(crate) fn field_lines(&self, cx: &Cx) -> Vec<Line> {
        let one = Cx { rows: 1, ..*cx };
        let mut lines = self.field.lines("folder", "Find or type a folder", &one);
        for line in &mut lines {
            // The prompt's field would take this tap for its own.
            line.tap = None;
        }
        lines
    }

    pub(crate) fn lines(&self, home: &Home, cx: &Cx, me: Option<&str>) -> Vec<Line> {
        let mut lines = self.field_lines(cx);
        lines.push(Line::blank());
        let all = self.matches(home, me);
        for i in shown(self.at, all.len(), cx) {
            let tone = if i == self.at { Tone::On } else { Tone::Text };
            let text = tail(&short(&all[i], me), cx.width.into());
            let name = Word::Folder(all[i].clone());
            lines.push(Line {
                tap: Some(Tap(Hit::Pick(name.clone()).tap())),
                ..Line::new(format!("folder {i}"), vec![word(tone, &text, name)])
            });
            lines.extend(thumb(cx));
        }
        lines
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const CX: Cx = Cx {
        width: 75,
        rows: 10,
        focused: true,
        now: crate::sample::NOW,
        utc_offset: 0,
        room: None,
        tall: false,
        tiles: false,
        beside: None,
    };

    #[test]
    fn a_release_has_the_number_that_people_say() {
        let said = |id| number(id).unwrap_or_default();
        assert_eq!(said("claude-opus-5-6"), "5.6");
        assert_eq!(said("claude-opus-6-20261224"), "6");
        assert_eq!(said("gpt-6.3.1-astra"), "6.3.1");
        assert_eq!(said("gemini-helium"), "");
    }

    /// The day of the drawings, with room for every model.
    pub(crate) fn sample() -> Home {
        let mut home = crate::sample::quiet();
        home.choices.folders = vec!["/Users/me/src/api".into(), "/Users/me/src/site".into()];
        for model in home.models.iter_mut().flat_map(|row| &mut row.models) {
            model.room = Room::Ready;
        }
        let logins = &mut home.usage.logins;
        logins.retain(|l| ["Claude A", "Codex A"].contains(&&*l.name));
        for login in logins {
            login.windows[0].left = if login.client == Client::Claude {
                62
            } else {
                18
            };
        }
        home
    }

    fn model(family: Family, effort: Effort) -> Choice {
        Choice {
            target: Target::Model(family),
            effort: Some(effort),
            ultra: false,
            folder: None,
            login: None,
        }
    }

    #[test]
    fn earlier_choices_leave_out_the_default_and_what_nobody_offers() {
        let mut home = sample();
        home.choices.recent = vec![
            model(Family::Opus, Effort::Max),
            model(Family::Local, Effort::High),
            model(Family::Sol, Effort::Ultra),
            // An earlier Vapor called the switch a level. Sol ran at max with it.
            model(Family::Sol, Effort::Max),
            model(Family::Astra, Effort::Low),
            Choice {
                target: Target::Mission,
                effort: None,
                ultra: false,
                folder: None,
                login: None,
            },
            model(Family::Terra, Effort::Low),
        ];
        let names = |home: &Home| recent(home).iter().map(words).collect::<Vec<_>>();
        assert_eq!(names(&home), ["Sol max", "Astra low", "Mission"]);
        // Another default lets the old one in.
        choice::make_default(&mut home.choices, &model(Family::Sol, Effort::Max));
        assert_eq!(names(&home), ["Opus max", "Astra low", "Mission"]);
    }

    #[test]
    fn a_chosen_login_counts_while_vapor_has_it_and_it_runs_the_model() {
        let mut home = sample();
        let id = |home: &Home, client: Client| {
            let login = home.usage.logins.iter().find(|l| l.client == client);
            login.unwrap().id.clone()
        };
        let (claude, codex) = (id(&home, Client::Claude), id(&home, Client::Codex));
        let on = |login: &str| Pick {
            login: Some(login.into()),
            ..Pick::default()
        };
        let pick = on(&claude);
        assert_eq!(pick.choice(&home).login, Some(claude.clone()));
        assert!(!pick.differs(&home), "a login never becomes the default");
        assert_eq!(Pick::after(&pick.choice(&home)).login, None);
        assert_eq!(on(&codex).choice(&home).login, None, "it can't run Opus");
        let mission = Pick {
            target: Some(Target::Mission),
            ..pick.clone()
        };
        assert_eq!(mission.choice(&home).login, None);

        // Enter starts it only on this login. Another one with room doesn't help.
        let mut full = home.clone();
        let login = full.usage.logins.iter_mut().find(|l| l.id == claude);
        login.unwrap().state = LoginState::Empty;
        assert_eq!(refusal(&Pick::default(), &full, &CX), None);
        assert_eq!(
            refusal(&pick, &full, &CX).as_deref(),
            Some("Claude A has no room for Opus.")
        );

        home.choices.recent = vec![pick.choice(&home)];
        let again = recent(&home);
        assert_eq!(
            again.len(),
            1,
            "the default without the login is another one"
        );
        let mut tab = Pick::default();
        tab.turn(&home);
        assert_eq!(tab.choice(&home).login, Some(claude.clone()));
        let mut taken = Pick::default();
        taken.take(&Word::Again(again[0].clone()), &home);
        assert_eq!(taken.choice(&home).login, Some(claude.clone()));
        home.usage.logins.retain(|login| login.id != claude);
        assert!(recent(&home).is_empty(), "the login is gone");
        assert_eq!(pick.choice(&home).login, None);
    }

    #[test]
    fn a_client_picks_its_own_model_or_the_first_one_it_has() {
        let mut home = sample();
        let pick = |home: &Home, client| {
            let mut pick = Pick::default();
            pick.take(&Word::Client(client), home);
            words(&pick.choice(home))
        };
        assert_eq!(pick(&home, Client::Antigravity), "Neon xhigh");
        assert_eq!(pick(&home, Client::OpenCode), "DeepSeek");
        choice::make_default(&mut home.choices, &model(Family::Carbon, Effort::Low));
        assert_eq!(pick(&home, Client::Antigravity), "Carbon low");
        // Only a local model is set up.
        home.models[3].models.truncate(1);
        home.models[3].models[0].family = Family::Local;
        assert_eq!(pick(&home, Client::OpenCode), "Local");
    }

    #[test]
    fn a_client_is_away_only_while_all_of_its_models_are() {
        let mut home = sample();
        let note = |home: &Home, target| {
            let note = note(&home.models[0], target, home, &CX);
            note.map(|n| match n {
                Piece::Text { text, tone, .. } => (text, tone),
                other => panic!("{other:?}"),
            })
        };
        let until = |hour: u64| Room::UsedUp {
            until: Some(CX.now + hour * 3_600),
        };
        let sol = Target::Model(Family::Sol);
        let left = Some(("62% left".to_owned(), Tone::Dim));
        assert_eq!(note(&home, sol), left);

        home.models[0].models[0].room = until(5);
        assert_eq!(note(&home, sol), left, "Opus and Sonnet have room");
        assert_eq!(
            note(&home, Target::Model(Family::Fable)),
            Some(("back at 8:20pm".into(), Tone::Low))
        );
        home.models[0].models[1].room = until(3);
        home.models[0].models[2].room = Room::NoLogin;
        assert_eq!(note(&home, sol), Some(("back at 6:20pm".into(), Tone::Dim)));
        home.models[0].models[0].room = Room::UsedUp { until: None };
        home.models[0].models[1].room = Room::NoLogin;
        assert_eq!(note(&home, sol), Some(("no room".into(), Tone::Dim)));
    }

    /// Claude has one login with room left, and the person put it on hold.
    pub(crate) fn hold_claude(home: &mut Home, until: Option<u64>) {
        let logins = &mut home.usage.logins;
        let login = logins
            .iter_mut()
            .find(|l| l.client == Client::Claude)
            .unwrap();
        login.state = LoginState::OnHold {
            until,
            reason: String::new(),
        };
        for model in &mut home.models[0].models {
            model.room = Room::UsedUp { until };
            model.order.clear();
        }
    }

    #[test]
    fn a_timed_hold_explains_the_wait_only_if_every_login_is_held() {
        let mut home = sample();
        hold_claude(&mut home, Some(CX.now + 3_600));
        let pick = Pick::default();
        let opus = pick.choice(&home).target;
        assert_eq!(away(opus, &home, &CX).as_deref(), Some("on hold"));
        assert_eq!(
            refusal(&pick, &home, &CX).as_deref(),
            Some("Every login for Opus is on hold. It's back at 4:20pm.")
        );

        let empty = |l: &Login| l.client == Client::Claude && l.state == LoginState::Empty;
        let other = crate::sample::quiet()
            .usage
            .logins
            .into_iter()
            .find(empty)
            .unwrap();
        home.usage.logins.push(other);
        assert_eq!(away(opus, &home, &CX).as_deref(), Some("back at 4:20pm"));
    }

    #[test]
    fn a_path_keeps_its_end() {
        let me = Some("/Users/me");
        assert_eq!(short("/Users/me", me), "~");
        assert_eq!(short("/Users/me/src/api", me), "~/src/api");
        assert_eq!(short("/Users/mean", me), "/Users/mean");
        assert_eq!(
            tail("~/src/vapor/lanes/prompt", 24),
            "~/src/vapor/lanes/prompt"
        );
        assert_eq!(tail("~/src/vapor/lanes/prompt", 20), "…/vapor/lanes/prompt");
        assert_eq!(tail("~/src/vapor/lanes/prompt", 15), "…/lanes/prompt");
        assert_eq!(tail("~/src/vapor/lanes/prompt", 5), "prom…");
        assert_eq!(tail("~/src/api", 0), "");
        assert_eq!(tail("/src/鍵/e\u{301}", 6), "…/鍵/e\u{301}");
        assert_eq!(tail("/src/api/", 3), "api");
    }

    #[test]
    fn a_long_path_measures_each_folder_at_most_once() {
        let path = "/a".repeat(50_000);
        let mut scanned = 0;
        let shown = tail_by(&path, 75, |part| {
            scanned += part.len();
            // One more folder than the 37 that fit is enough to stop.
            assert!(scanned <= 76);
            part.width()
        });
        assert_eq!(shown, format!("…{}", "/a".repeat(37)));

        let mut folders = Folders::open();
        folders.paste(&path);
        let home = sample();
        for width in [40, 60, 80] {
            let lines = folders.lines(&home, &Cx { width, ..CX }, None);
            let row = lines.iter().find(|line| line.key == "folder 0").unwrap();
            let end = "/a".repeat(usize::from(width / 2 - 1));
            assert_eq!(row.text().trim(), format!("…{end}"));
        }
        assert_eq!(folders.chosen(&home, None).as_deref(), Some(path.as_str()));
    }

    /// Local makes a fourth model in OpenCode's row, and every width has a place for it.
    #[test]
    fn every_word_fits_on_a_pane_of_any_width() {
        let mut home = sample();
        let mut local = home.models[3].models[0].clone();
        local.family = Family::Local;
        home.models[3].models.push(local);
        home.choices
            .folders
            .insert(0, format!("/src/{}", "long-".repeat(9)));
        for wide in 30..=120 {
            let cx = Cx { width: wide, ..CX };
            for row in &home.models {
                for model in &row.models {
                    let pick = Pick {
                        target: Some(Target::Model(model.family)),
                        ..Pick::default()
                    };
                    let mut lines = board(&pick, &home, &cx, false, None);
                    lines.push(choice_line(&pick, &home, &cx, true, None));
                    // The loop may cut what the board says about a mission.
                    for line in lines.iter().filter(|l| l.key != "Mission") {
                        let used = usize::from(line.indent) + width(&line.left);
                        let gap = if line.right.is_empty() { 0 } else { 2 };
                        let all = used + gap + width(&line.right);
                        // The spaces of the first and the last word hang over the edges.
                        assert!(all <= usize::from(wide) + 2, "{wide}: {}", line.text());
                    }
                    let name = |l: &Line| l.text().contains(model.family.name());
                    assert!(lines.iter().filter(|l| name(l)).count() >= 2, "{wide}");
                }
            }
        }
    }
}
