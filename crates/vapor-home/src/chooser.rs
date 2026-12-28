// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The list of models under the prompt, which Tab opens and closes.
//!
//! Moving is choosing, so the heading above the prompt always says what Enter starts. No word
//! changes its place while the choice changes.

use crate::ends;
use crate::names::{Word, words};
use crate::picker::{self, Hit, Pick, around, away, find, recent, room, space, thumb, width};
use crate::view::{CellWidth, Code, Cx, LIST, Line, Piece, Tap, Tone, cut, wrap};
use vapor_core::strength;
use vapor_proto::connection::Selection;
use vapor_proto::home::{Choice, Client, Cost, Effort, Home, Model, ModelRow, Room, Target};

/// From this width on, the names of the clients are written out.
const WIDE: u16 = 75;
/// Below this width, only the shortest names of the clients fit.
const TINY: u16 = 33;

/// The list while it is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chooser {
    /// What Esc goes back to.
    pub(crate) before: Pick,
    at: At,
    /// The column that Up and Down keep to, also past a mission, which has none.
    column: usize,
    /// Keep the opening order of recommended revisions until the list closes.
    /// A change of default must not move the next row under an arrow or a tap.
    first: Vec<Selection>,
}

/// What the arrows move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum At {
    Model,
    Level,
    Ultra,
}

/// The client's models, the strongest first.
fn best_first(row: &ModelRow) -> Vec<&Model> {
    let strongest = strength::models(row.client);
    let mut models: Vec<_> = row.models.iter().collect();
    models.sort_by_key(|m| {
        let at = strongest.iter().position(|family| *family == m.family);
        at.unwrap_or(strongest.len())
    });
    models
}

/// The row and the column of a target. A mission stands below the clients.
fn place(target: Target, home: &Home) -> (usize, Option<usize>) {
    if let Target::Model(family) = target {
        for (r, row) in home.models.iter().enumerate() {
            if let Some(c) = best_first(row).iter().position(|m| m.family == family) {
                return (r, Some(c));
            }
        }
    }
    (home.models.len(), None)
}

/// The levels of the chosen model, and whether it offers Ultra.
fn levels(target: Target, home: &Home) -> (Vec<Effort>, bool) {
    let Target::Model(family) = target else {
        return (Vec::new(), false);
    };
    let offered = find(home, family).map_or(&[][..], |m| &m.efforts);
    let mut steps: Vec<_> = offered
        .iter()
        .copied()
        .filter(|level| level.is_step())
        .collect();
    if offered.contains(&Effort::Persistent) {
        steps.push(Effort::Persistent);
    }
    (steps, offered.contains(&Effort::Ultra))
}

impl Chooser {
    pub(crate) fn open(pick: &Pick, home: &Home) -> Self {
        let choice = pick.choice(home);
        let first = if picker::connections_only(&choice, home) {
            picker::connections(&choice, home)
                .filter(|c| picker::default_label(home, c).is_some())
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let mut list = Self {
            before: pick.clone(),
            at: At::Model,
            column: 0,
            first,
        };
        list.follow(pick, home);
        list
    }

    // [prompt.default] Arrows and rows use the same order. Only a current
    // selection from the daemon can appear, even when a name was reused.
    fn connections<'a>(&self, choice: &Choice, home: &'a Home) -> Vec<&'a Selection> {
        let mut rows: Vec<_> = picker::connections(choice, home).collect();
        if !self.first.is_empty() && picker::connections_only(choice, home) {
            rows.sort_by_key(|entry| {
                self.first
                    .iter()
                    .position(|c| c == *entry)
                    .unwrap_or(usize::MAX)
            });
        }
        rows
    }

    /// The highlight starts on the levels, when the chosen model has some.
    pub(crate) fn go_to_levels(&mut self, pick: &Pick, home: &Home) {
        let choice = pick.choice(home);
        if !picker::connections_only(&choice, home) && !levels(choice.target, home).0.is_empty() {
            self.at = At::Level;
        }
    }

    /// Keeps to the column of a choice that didn't come from an arrow.
    pub(crate) fn follow(&mut self, pick: &Pick, home: &Home) {
        let choice = pick.choice(home);
        let target = choice.target;
        if let Some(column) = place(target, home).1 {
            self.column = column;
        }
        let (steps, ultra) = levels(target, home);
        if picker::connections_only(&choice, home)
            || steps.is_empty()
            || (self.at == At::Ultra && !ultra)
        {
            self.at = At::Model;
        }
    }

    pub(crate) fn on_ultra(&self) -> bool {
        self.at == At::Ultra
    }

    /// An arrow moves to the neighbour that the person sees. Past the last model come the
    /// levels, and past the highest level comes Ultra. False for any other key.
    pub(crate) fn step(&mut self, code: Code, pick: &mut Pick, home: &Home) -> bool {
        let choice = pick.choice(home);
        let (steps, ultra) = levels(choice.target, home);
        let right = code == Code::Right;
        match (self.at, code) {
            (At::Model, Code::Up | Code::Down) => {
                let only = picker::connections_only(&choice, home);
                let first = if only { 0 } else { home.models.len() };
                let connections = self.connections(&choice, home);
                let mission = first + connections.len();
                let len = mission + usize::from(!only);
                let down = code == Code::Down;
                let row = match choice.target {
                    _ if pick.unselected() => None,
                    Target::Connection(_) => connections
                        .iter()
                        .position(|c| choice.login.as_ref() == Some(&c.token()))
                        .map(|at| first + at),
                    _ if only => None,
                    Target::Mission => Some(mission),
                    _ => Some(place(choice.target, home).0),
                };
                let to = match row {
                    Some(row) => around(row, len, down),
                    None if pick.unselected() && !only => {
                        if down {
                            0
                        } else {
                            mission
                        }
                    }
                    None if connections.is_empty() => 0,
                    None if down => first,
                    None => mission - 1,
                };
                if (first..mission).contains(&to) {
                    let choice = Choice::on_connection(connections[to - first]);
                    pick.take(&Word::Again(choice), home);
                } else if !only {
                    self.go(to, pick, home);
                }
            }
            (At::Model, Code::Left | Code::Right) if picker::connections_only(&choice, home) => {}
            (At::Model, Code::Left | Code::Right) => {
                let (row, Some(column)) = place(choice.target, home) else {
                    return true;
                };
                let across = home.models[row].models.len();
                if right && column + 1 == across && !steps.is_empty() {
                    self.at = At::Level;
                } else {
                    self.column = around(column, across, right);
                    self.go(row, pick, home);
                }
            }
            (_, Code::Up) => self.at = At::Model,
            (_, Code::Down) => {}
            (At::Level, Code::Left | Code::Right) => {
                let at = steps.iter().position(|level| Some(*level) == choice.effort);
                // A level that has no place in the row stands above all of them.
                let at = at.unwrap_or(steps.len());
                let to = if right { at + 1 } else { at.wrapping_sub(1) };
                match steps.get(to) {
                    Some(level) => pick.take(&Word::Effort(*level), home),
                    None if right && ultra => self.at = At::Ultra,
                    None if !right => self.at = At::Model,
                    None => {}
                }
            }
            (At::Ultra, Code::Left) => self.at = At::Level,
            (At::Ultra, Code::Right) => {}
            (At::Ultra, Code::Char(' ')) => pick.switch_ultra(home),
            _ => return false,
        }
        true
    }

    /// Chooses the model of this row that stands nearest to the column.
    fn go(&self, row: usize, pick: &mut Pick, home: &Home) {
        let models = home.models.get(row).map_or_else(Vec::new, best_first);
        let last = models.len().saturating_sub(1);
        let model = models.get(self.column.min(last));
        let target = model.map_or(Target::Mission, |m| Target::Model(m.family));
        pick.take(&Word::Target(target), home);
    }
}

// ---- Drawing ----

/// A word to click, with the space on both sides that the highlight needs.
fn word(tone: Tone, text: &str, hit: &Hit) -> Piece {
    Piece::tap(tone, format!(" {text} "), hit.tap())
}

fn is_on(piece: &Piece) -> bool {
    matches!(piece, Piece::Text { tone: Tone::On, .. })
}

fn client(client: Client, cx: &Cx) -> &'static str {
    match (client, cx.width) {
        (_, WIDE..) => client.name(),
        (Client::Claude, ..TINY) => "Cld",
        (Client::Codex, ..TINY) => "Cdx",
        (Client::Antigravity, ..TINY) => "Agy",
        (Client::OpenCode, ..TINY) => "Opn",
        (Client::Antigravity, _) => "Antgrv",
        (Client::OpenCode, _) => "OpnCde",
        _ => client.name(),
    }
}

/// Where the words of the list begin.
struct Grid {
    width: usize,
    /// The first letters of the words. They come from the names and never from the choice.
    columns: Vec<usize>,
    gap: usize,
}

impl Grid {
    /// `rows` has the cells of the names in each row, and `ends` those of its right end.
    fn new(rows: &[Vec<usize>], ends: usize, cx: &Cx) -> Self {
        let label = match cx.width {
            _ if cx.pictures && !rows.is_empty() => 5,
            ..TINY => 5,
            WIDE.. => 13,
            _ => 8,
        };
        let width = usize::from(cx.width);
        let columns = |gap: usize| {
            let most = rows.iter().map(Vec::len).max().unwrap_or(0);
            let mut columns = vec![label];
            for at in 0..most {
                let longest = rows.iter().filter_map(|row| row.get(at)).max();
                columns.push(columns[at] + longest.unwrap_or(&0) + gap);
            }
            columns
        };
        let fits = |gap: &usize| {
            let end = columns(*gap).last().map_or(0, |end| end - gap);
            end + if ends > 0 { ends + 2 } else { 0 } <= width
        };
        // Every word has a space on both sides, so two cells are the least.
        let gap = if fits(&3) { 3 } else { 2 };
        let mut columns = columns(gap);
        columns.pop();
        if columns.is_empty() {
            columns.push(label);
        }
        Self {
            width,
            columns,
            gap,
        }
    }

    /// The words from the first column on, each in the next free one. Past the last column,
    /// a word follows the one before it.
    fn row(&self, key: &str, label: Option<Piece>, words: &[Vec<Piece>], flow: bool) -> Line {
        let columns = &self.columns[..if flow { 1 } else { self.columns.len() }];
        let mut used = label.as_ref().map_or(0, Piece::width);
        let mut line = Line::new(key, label.into_iter().collect());
        for word in words {
            // A mark such as `$` has no space after it.
            let taken = used + usize::from(word.len() > 1);
            let next = columns.iter().copied().find(|c| *c > taken);
            let column = next.unwrap_or(taken + self.gap - 1);
            line.left.extend(space(column - 1 - used));
            used = column - 1 + width(word);
            line.left.extend(word.iter().cloned());
        }
        line
    }

    /// How many of these words fit in a row whose right end has `end` cells. The loop cuts a
    /// single word that doesn't.
    fn fit(&self, words: &[Vec<Piece>], flow: bool, end: usize) -> usize {
        let end = if end > 0 { end + 2 } else { 0 };
        let fits = |n: &usize| {
            // The space after the last name may hang over the end of the row only when nothing
            // stands at the right end.
            let over = usize::from(words[n - 1].len() == 1 && end == 0);
            width(&self.row("", None, &words[..*n], flow).left) + end <= self.width + over
        };
        (1..=words.len()).take_while(fits).last().unwrap_or(1)
    }
}

impl Chooser {
    /// The rows of the list. `text` says whether there is a prompt to start.
    pub(crate) fn lines(&self, pick: &Pick, home: &Home, cx: &Cx, text: bool) -> Vec<Line> {
        let choice = pick.choice(home);
        let mut lines = vec![heading(pick, home, cx, text)];
        if picker::connections_only(&choice, home) {
            lines.extend(connection_rows(self, &choice, home, cx));
            return lines;
        }
        // The OpenCode row can include local models or models billed per use.
        if home.choices.connections.is_empty() {
            lines.extend(stale_defaults(home, cx));
            if !home.choices.connection_policy.managed {
                lines.extend(picker::add_hint(cx.width));
            }
        } else if home.models.iter().any(|row| row.client != Client::OpenCode) {
            lines.extend(note(picker::switching(home), cx));
        }
        lines.extend(self.models(pick, &choice, home, cx));
        if !pick.unselected() && !matches!(choice.target, Target::Connection(_)) {
            lines.extend(self.levels(&choice, home, cx));
        }
        lines.extend(recent_row(home, cx));
        if cx.narrow() {
            // The row stays when there is nothing to save, so that nothing moves.
            let tap = Hit::MakeDefault.tap();
            let save = Line {
                tap: Some(Tap(tap.clone())),
                ..Line::new(
                    "default",
                    vec![Piece::tap(Tone::Text, "Make this the default", tap)],
                )
            };
            let differs = pick.differs(home);
            lines.push(if differs { save } else { Line::blank() });
        }
        lines
    }

    /// One row for each client with its models, and one for a mission.
    fn models(&self, pick: &Pick, choice: &Choice, home: &Home, cx: &Cx) -> Vec<Line> {
        // A model without room is dim, and can be looked at.
        let tone = |target: Target| match room(target, home) {
            _ if !pick.unselected() && target == choice.target && self.at == At::Model => Tone::On,
            _ if !pick.unselected() && target == choice.target => Tone::Title,
            Room::Ready => Tone::Text,
            _ => Tone::Dim,
        };
        let name = |at: usize, m: &Model| {
            let number = match cx.width {
                WIDE.. => true,
                _ => at == 0 && !cx.narrow(),
            };
            if number {
                picker::full(m.family, home)
            } else {
                picker::name(m.family, home)
            }
        };
        let rows: Vec<_> = home.models.iter().map(best_first).collect();
        let names: Vec<Vec<_>> = rows
            .iter()
            .map(|row| row.iter().enumerate().map(|(i, m)| name(i, m)).collect())
            .collect();

        // The end of a row is about its chosen model, or else about the first one with room.
        let about = |row: &Vec<&Model>| {
            if row.iter().any(|m| choice.target == Target::Model(m.family)) {
                return pick.shown(home);
            }
            let model = row
                .iter()
                .find(|m| m.room == Room::Ready)
                .or_else(|| row.first());
            model.map(|m| pick.with(Target::Model(m.family)).choice(home))
        };
        let ends = if cx.narrow() {
            vec![Vec::new(); rows.len()]
        } else {
            let nothing = || pick.with(Target::Mission).choice(home);
            let choices = rows.iter().map(|row| about(row).unwrap_or_else(nothing));
            let choices: Vec<_> = choices.collect();
            ends::column(&choices, usize::from(cx.width) / 3, home, cx)
        };
        let widest = ends.iter().map(|end| width(end)).max().unwrap_or(0);

        // The names of the services that are paid by use are the longest ones. They follow
        // each other when they would push the columns apart.
        let cells = |names: &Vec<String>| names.iter().map(|n| n.width()).collect::<Vec<_>>();
        let subscriptions = |row: &ModelRow| row.client != Client::OpenCode;
        let sizes = home.models.iter().zip(&names);
        let sizes: Vec<_> = sizes
            .filter(|(row, _)| subscriptions(row))
            .map(|(_, names)| cells(names))
            .collect();
        let grid = Grid::new(&sizes, widest, cx);

        let mut lines = Vec::new();
        for (((row, models), names), end) in home.models.iter().zip(&rows).zip(&names).zip(ends) {
            let words: Vec<_> = models
                .iter()
                .zip(names)
                .map(|(m, name)| {
                    let target = Target::Model(m.family);
                    let hit = Hit::Pick(Word::Target(target));
                    let mut pieces = vec![word(tone(target), name, &hit)];
                    let mark = match m.cost() {
                        Cost::Included => None,
                        Cost::PerRequest => Some("$"),
                        Cost::Local if name == m.family.name() => None,
                        Cost::Local => Some("local"),
                    };
                    pieces.extend(mark.map(|mark| Piece::tap(Tone::Dim, mark, hit.tap())));
                    pieces
                })
                .collect();
            let choose = Hit::Pick(Word::Client(row.client)).tap();
            let mut label = Some(if cx.pictures {
                Piece::Mark(crate::view::Mark::Client(row.client))
            } else {
                Piece::tap(Tone::Dim, client(row.client, cx), &choose)
            });
            // Names that are too long for the columns follow each other instead.
            let flow = grid.fit(&words, false, width(&end)) < words.len();
            let (mut rest, mut end) = (&words[..], Some(end));
            while !rest.is_empty() {
                let room = end.as_ref().map_or(0, |end| width(end));
                let (now, after) = rest.split_at(grid.fit(rest, flow, room));
                let icon = cx.pictures && label.is_some();
                let mut line = grid.row(row.client.name(), label.take(), now, flow);
                if icon {
                    // The model names have their own targets over the client row.
                    line.tap = Some(Tap(choose.clone()));
                }
                line.marked = now.iter().flatten().any(is_on);
                line.right = end.take().unwrap_or_default();
                lines.push(line);
                lines.extend(thumb(cx));
                rest = after;
            }
        }

        if !home.choices.connections.is_empty() {
            lines.push(Line::heading("connections", "API or cloud connections"));
            lines.extend(connection_rows(self, choice, home, cx));
        }
        let mission = Hit::Pick(Word::Target(Target::Mission));
        let on = !pick.unselected() && choice.target == Target::Mission;
        let mut left = vec![word(tone(Target::Mission), "Mission", &mission)];
        let about = ["a manager picks the models", "a manager picks"];
        let start = grid.columns[0].max("Mission  ".len());
        let room = grid.width.saturating_sub(start);
        let about = about.into_iter().find(|words| words.len() <= room);
        left.extend(space(start - "Mission ".len()));
        left.push(Piece::new(Tone::Dim, about.unwrap_or_default()));
        lines.push(Line {
            tap: Some(Tap(mission.tap())),
            marked: on,
            ..Line::new("Mission", left)
        });
        lines.extend(thumb(cx));
        lines
    }

    /// The levels, each in its own place whether the chosen model has it or not, and Ultra.
    fn levels(&self, choice: &Choice, home: &Home, cx: &Cx) -> Vec<Line> {
        let (steps, ultra) = levels(choice.target, home);
        let open = steps.contains(&Effort::Persistent);
        let separate = cx.narrow()
            || (cx.width < 56
                && picker::models(home).any(|m| m.efforts.contains(&Effort::Persistent)));
        let tone = |level| match self.at {
            _ if choice.effort != Some(level) => Tone::Dim,
            At::Level => Tone::On,
            _ => Tone::Title,
        };
        let persistent = || {
            let level = Effort::Persistent;
            word(tone(level), level.name(), &Hit::Pick(Word::Effort(level)))
        };
        let mut words = Vec::new();
        if steps.is_empty() {
            let who = match choice.target {
                Target::Mission => "The manager sets it",
                Target::Connection(_) => return Vec::new(),
                Target::Model(_) => "The model sets it",
            };
            words.push(Piece::new(Tone::Dim, who));
        } else {
            let all = Effort::ALL.into_iter().filter(|level| level.is_step());
            let any = |level: &Effort| picker::models(home).any(|m| m.efforts.contains(level));
            for level in all.filter(any) {
                let name = match level {
                    Effort::Medium if cx.width < WIDE => "med",
                    level => level.name(),
                };
                words.push(if steps.contains(&level) {
                    word(tone(level), name, &Hit::Pick(Word::Effort(level)))
                } else {
                    // A row that begins with a word to click starts one cell early.
                    let early = usize::from(words.is_empty());
                    Piece::new(Tone::Dim, " ".repeat(name.len() + 2 - early))
                });
            }
            if open && !separate {
                words.push(persistent());
            }
        }
        let high = choice.effort.is_none_or(picker::goes_with_ultra);
        let state = |needs: bool| {
            let tone = match (self.at, choice.ultra) {
                (At::Ultra, _) => Tone::On,
                (_, true) => Tone::Title,
                _ => Tone::Quiet,
            };
            let name = match choice.ultra {
                true => "Ultra on",
                false if needs && !high && choice.effort != Some(Effort::Persistent) => {
                    "Ultra needs xhigh"
                }
                false => "Ultra off",
            };
            word(tone, name, &Hit::Ultra)
        };

        let cycle = if cx.width < WIDE {
            "⇧⇥ cycle"
        } else {
            "Shift+Tab cycle"
        };
        let cycle = (!steps.is_empty()).then_some((cycle, Hit::Raise));
        let does = ends::keys(cycle.as_slice());
        let mut lines = vec![Line::heading("efforts", "Effort").right(does)];
        let mut row = Line {
            marked: self.at == At::Level,
            ..Line::new("effort", words)
        };
        if separate {
            let selected = self.at == At::Level && choice.effort == Some(Effort::Persistent);
            row.marked &= !selected;
            lines.push(row);
            lines.extend(thumb(cx));
            // Its row stays for the models without it, so that nothing moves.
            let mut modes: Vec<_> = open.then(persistent).into_iter().collect();
            if ultra {
                modes.push(state(!open || cx.width >= 34));
            }
            lines.push(Line {
                marked: selected || self.at == At::Ultra,
                tap: (ultra && !open).then(|| Tap(Hit::Ultra.tap())),
                ..Line::new("ultra", modes)
            });
            lines.extend(thumb(cx));
        } else {
            row.marked |= self.at == At::Ultra;
            if ultra {
                let key = || Piece::tap(Tone::Dim, "U", Hit::Ultra.tap());
                let right = |needs| [key(), Piece::new(Tone::Dim, " "), state(needs)].to_vec();
                let fits =
                    |right: &Vec<Piece>| width(&row.left) + width(right) < usize::from(cx.width);
                let needs = Some(right(true)).filter(fits);
                row.right = needs.unwrap_or_else(|| right(false));
            }
            lines.push(row);
        }
        lines
    }
}

fn note(words: &str, cx: &Cx) -> Vec<Line> {
    wrap(words, usize::from(cx.width), 0)
        .into_iter()
        .map(|line| Line::new("hint", vec![Piece::new(Tone::Dim, line)]))
        .collect()
}

fn stale_defaults(home: &Home, cx: &Cx) -> Vec<Line> {
    use vapor_proto::ProviderKind;
    let mut lines = Vec::new();
    for (provider, default) in &home.choices.connection_policy.defaults {
        if !default.stale {
            continue;
        }
        let (client, command) = match provider {
            ProviderKind::Claude => ("Claude", "claude"),
            ProviderKind::Codex => ("Codex", "codex"),
            ProviderKind::Antigravity => ("Antigravity", "agy"),
        };
        if default.admin {
            lines.extend(note(
                &format!("The {client} default changed. Ask your administrator."),
                cx,
            ));
        } else {
            lines.extend(note(&format!("Your {client} default changed."), cx));
            let command = format!("vapor connections forget {command}");
            lines.push(Line::new("forget", vec![Piece::new(Tone::Text, command)]));
        }
    }
    lines
}

/// A tap and a row both name the exact revision, even when a name is reused.
fn connection_rows(list: &Chooser, choice: &Choice, home: &Home, cx: &Cx) -> Vec<Line> {
    if let Some(reason) = picker::blocked(home) {
        let mut lines = note(reason, cx);
        lines.push(Line::new(
            "check",
            vec![Piece::new(Tone::Text, picker::check_command(home))],
        ));
        if !home.choices.connections_invalid {
            lines.extend(stale_defaults(home, cx));
        }
        return lines;
    }
    let mut lines = Vec::new();
    let bound = picker::binding(choice, home);
    if let Some(id) = bound {
        lines.extend(note(&format!("This folder requires {id}."), cx));
        lines.extend(picker::command(
            "To change, see",
            picker::CHECK_FOLDER,
            cx.width,
        ));
    } else {
        lines.extend(stale_defaults(home, cx));
        if picker::connections_only(choice, home)
            && !home.choices.connection_policy.connections_only
        {
            lines.extend(note("Choose one for this session.", cx));
        }
    }
    let rule = if home.choices.connection_policy.connections_only && bound.is_none() {
        let full = "Team connections only. No switching or paid fallback.";
        if full.width() <= usize::from(cx.width) {
            full
        } else {
            "Team only. No switching or fallback."
        }
    } else {
        "No switching or paid fallback."
    };
    lines.extend(note(rule, cx));
    lines.extend(note("Payer is a label. Charges may apply.", cx));
    for c in list.connections(choice, home) {
        let target = Choice::on_connection(c);
        let on = choice.login == target.login && choice.target == target.target;
        let tone = if on { Tone::On } else { Tone::Text };
        let client = client(Client::for_connection(c), cx);
        let hit = Hit::Pick(Word::Again(target));
        // Keep the configured payer before spending space on the client and model.
        let room = usize::from(cx.width).saturating_sub(4);
        let available = room.saturating_sub(c.id.width().min(8));
        let payer = format!("Payer · {}", c.payer);
        let payer = if payer.width() <= available {
            payer
        } else {
            cut(&c.payer, available)
        };
        let id = cut(&c.id, room.saturating_sub(payer.width()).max(1));
        let detail = room.saturating_sub(id.width() + payer.width());
        let mut left = vec![word(tone, &id, &hit)];
        if client.width() + 2 + c.model.width() <= detail {
            left.push(Piece::new(Tone::Dim, format!("{client}  {}", c.model)));
        } else if c.model.width() <= detail {
            left.push(Piece::new(Tone::Dim, &c.model));
        } else if client.width() <= detail {
            left.push(Piece::new(Tone::Dim, client));
        }
        lines.push(Line {
            tap: Some(Tap(hit.tap())),
            marked: on,
            right: vec![Piece::new(Tone::Dim, payer)],
            ..Line::new(c.token(), left)
        });
        if let Some(label) = picker::default_label(home, c) {
            let words = format!("{} · {label}", Client::for_connection(c).name());
            lines.push(Line {
                tap: Some(Tap(hit.tap())),
                ..Line::new(c.token(), vec![Piece::new(Tone::Changed, words)])
            });
        } else {
            lines.extend(thumb(cx));
        }
    }
    lines
}

/// `Models` and what the keys do here.
fn heading(pick: &Pick, home: &Home, cx: &Cx, text: bool) -> Line {
    let choice = pick.choice(home);
    let only = picker::connections_only(&choice, home);
    if only || pick.unselected() || matches!(choice.target, Target::Connection(_)) {
        let label = if only { "Connections" } else { "Models" };
        if picker::selected(&choice, home).is_none() {
            let mut keys = ends::keys(&[("Esc undo", Hit::Undo)]);
            if picker::blocked(home).is_none() {
                keys.insert(0, Piece::new(Tone::Dim, "↑↓ pick · "));
            }
            return Line::heading(LIST, label).right(keys);
        }
        let key = if text {
            ends::key(cx, "Enter start", "↵ start")
        } else {
            ends::key(cx, "Enter choose", "↵ choose")
        };
        return Line::heading(LIST, label)
            .right(ends::keys(&[(key, Hit::Start), ("Esc undo", Hit::Undo)]));
    }
    if choice.searches_openrouter() {
        let key = ends::key(cx, "Enter search", "↵ search");
        return Line::heading(LIST, "Models")
            .right(ends::keys(&[(key, Hit::Start), ("Esc undo", Hit::Undo)]));
    }
    // With nothing written, Enter only keeps the choice.
    let does = if text { "start" } else { "choose" };
    let (enter, save) = match cx.width {
        WIDE.. => (format!("Enter {does}"), "Ctrl+S default"),
        _ => (format!("↵ {does}"), "⌃S default"),
    };
    let mut words = ends::keys(&[(enter.as_str(), Hit::Start), (save, Hit::MakeDefault)]);
    if !cx.narrow() {
        words.insert(0, Piece::new(Tone::Dim, "arrows · "));
    }
    if pick.differs(home)
        && let Some(last) = words.last_mut()
    {
        *last = Piece::tap(Tone::Text, save, Hit::MakeDefault.tap());
    }
    Line::heading(LIST, "Models").right(words)
}

/// `Opus max Ultra`, with the name that the list has for the model, and with the login if the
/// person chose one.
fn listed(choice: &Choice, home: &Home) -> String {
    let mut words = words(choice);
    if choice.openrouter_model.is_none()
        && let Target::Model(family) = choice.target
    {
        words = words.replacen(family.name(), &picker::name(family, home), 1);
    }
    let chosen = choice
        .login
        .as_ref()
        .and_then(|_| ends::login(choice, home));
    chosen.map_or(words.clone(), |login| {
        format!("{words} {}", ends::code(login))
    })
}

/// The last different choices, each with the digit that takes it.
fn recent_row(home: &Home, cx: &Cx) -> Vec<Line> {
    let grid = Grid::new(&[], 0, cx);
    let ready = |choice: &Choice| match away(choice.target, home, cx) {
        None => Tone::Text,
        Some(_) => Tone::Dim,
    };
    let again = |(i, choice): (usize, Choice)| {
        let text = format!("{} {}", i + 1, listed(&choice, home));
        vec![word(ready(&choice), &text, &Hit::Pick(Word::Again(choice)))]
    };
    let all: Vec<_> = recent(home).into_iter().enumerate().map(again).collect();
    if all.is_empty() {
        return Vec::new();
    }
    let flow = Grid { gap: 2, ..grid };
    let fit = flow.fit(&all, true, 0);
    let label = if cx.width < TINY { "Last" } else { "Recent" };
    let row = flow.row(
        "Recent",
        Some(Piece::new(Tone::Dim, label)),
        &all[..fit],
        true,
    );
    [row].into_iter().chain(thumb(cx)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::picker::tests::{CX, sample};
    use vapor_proto::home::Family;

    #[test]
    fn a_row_is_about_its_chosen_model_or_the_first_one_with_room() {
        fn set(home: &mut Home, family: Family, room: Room) {
            let mut models = home.models.iter_mut().flat_map(|row| &mut row.models);
            models.find(|m| m.family == family).unwrap().room = room;
        }
        /// The right end of Claude's row.
        fn claude(home: &Home, target: Family) -> String {
            let pick = Pick::default().with(Target::Model(target));
            let lines = Chooser::open(&pick, home).lines(&pick, home, &CX, true);
            let row = lines
                .into_iter()
                .find(|line| line.key == Client::Claude.name())
                .expect("Claude has a row");
            Line::new("", row.right).text()
        }
        let mut home = sample();
        assert!(claude(&home, Family::Sol).starts_with("cla 62%"));

        // It is 3:20pm. Opus is empty, and Sonnet has room.
        let until = Some(CX.now + 5 * 3_600);
        set(&mut home, Family::Opus, Room::UsedUp { until });
        assert!(claude(&home, Family::Sol).starts_with("cla 62%"));
        assert_eq!(claude(&home, Family::Opus), "back at 8:20pm");

        set(&mut home, Family::Sonnet, Room::NoLogin);
        set(&mut home, Family::Fable, Room::NoLogin);
        assert_eq!(claude(&home, Family::Sol), "back at 8:20pm");
        set(&mut home, Family::Opus, Room::UsedUp { until: None });
        assert_eq!(claude(&home, Family::Sol), "no room");
    }
}
