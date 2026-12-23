// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The list of what Vapor does by itself. The first run shows the part of it that a careful
//! person may not want, and Settings under the logins shows all of it.
//!
//! Each item has a mark, a name, and a sentence that says what Vapor does. The sentence stands
//! beside the name, or under it in a narrower pane. Nobody has to look for it, because one of
//! them says where text goes and what that costs.
//!
//! The quality of new sessions stands above them, with both of its values side by side. It has
//! no mark, because neither of them means off.

use crate::view::{Code, Line, Piece, Tap, Tone, wrap};
use std::collections::BTreeMap;
use vapor_proto::home::HomeRequest;
use vapor_proto::settings::{Quality, QualityRow, Setting, Settings};

/// All of them. What belongs to another one stands under it.
pub const ALL: [Setting; 7] = [
    Setting::ClaimResets,
    Setting::ApprovePermissions,
    Setting::ContinueTurns,
    Setting::SwitchLogins,
    Setting::OtherClients,
    Setting::SummarizeSessions,
    Setting::RenewSignIns,
];

/// What switching says while it may also go to another client.
const TO_CLIENTS: &str = "The conversation goes along, also to another client.";

/// Cells between the names and the sentences beside them.
const GAP: usize = 2;
/// Cells of a mark and the space after it.
const MARK: usize = 4;
/// With fewer cells than this, a sentence beside its name would be a tall and narrow column.
const LEAST: usize = 36;
/// A wide pane gives a sentence no more than this. Two short rows are quicker to read than one
/// long row, and they are the same in every pane that has room for them.
const MOST: usize = 44;

/// What an item is set to, or can be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    Quality(Quality),
    Switch(Setting, bool),
}

impl Value {
    /// Names the item in a tap and for the highlight, whatever its value is.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Quality(_) => Quality::NAME,
            Self::Switch(setting, _) => setting.name(),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Quality(_) => Quality::LABEL,
            Self::Switch(setting, _) => setting.label(),
        }
    }

    pub const fn other(self) -> Self {
        match self {
            Self::Quality(Quality::Best) => Self::Quality(Quality::Balanced),
            Self::Quality(Quality::Balanced) => Self::Quality(Quality::Best),
            Self::Switch(setting, on) => Self::Switch(setting, !on),
        }
    }
}

/// What the person chose on this screen. It goes before what the daemon says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    pub quality: Option<Quality>,
    pub to: BTreeMap<Setting, bool>,
}

impl Chosen {
    /// Gives this item another value. One that the person can't change keeps its own.
    pub fn turn(&mut self, item: &Item, to: Value) {
        if item.fixed || item.value == to {
            return;
        }
        match to {
            Value::Quality(quality) => self.quality = Some(quality),
            Value::Switch(setting, on) => {
                self.to.insert(setting, on);
            }
        }
    }

    /// First run sends the whole list. Settings sends one item. Each answer goes with the
    /// sentence the person saw. Leave their quality default alone unless they changed it.
    #[must_use]
    pub fn ask(&self, items: &[Item], confirm: bool) -> HomeRequest {
        let mut to = BTreeMap::new();
        let mut quality = None;
        for item in items.iter().filter(|item| !item.fixed) {
            match item.value {
                Value::Quality(_) => quality = self.quality,
                Value::Switch(setting, on) => {
                    let on = self.to.get(&setting).copied().unwrap_or(on);
                    to.insert(setting.answer(on, &item.says), on);
                }
            }
        }
        HomeRequest::Set {
            to,
            quality,
            confirm,
        }
    }

    /// Both answers about summaries belong to the same switch.
    pub fn join(&mut self, mut later: Self) {
        self.quality = later.quality.or(self.quality);
        if let Some(on) = later
            .to
            .remove(&Setting::SummarizeWithClaudeCodexAntigravity)
        {
            later.to.insert(Setting::SummarizeSessions, on);
        }
        self.to.extend(later.to);
    }
}

/// One item as the person sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub value: Value,
    /// The person can't change it here, and the sentence says why.
    fixed: bool,
    says: String,
    /// What it says with each of its values. It always has the rows of the longest one, so that
    /// nothing moves when somebody turns it.
    all: Vec<String>,
    /// It has no effect while the one above it is off.
    idle: bool,
}

/// What new sessions start with, and what that does to the limits. Without a client there are no
/// models to name.
fn starts(row: &QualityRow, quality: Quality) -> String {
    let starts = match row.means(quality) {
        "" => quality.says().into(),
        models => format!("New sessions start with {models}."),
    };
    let limits = match quality {
        Quality::Best => "They use up your limits sooner.",
        Quality::Balanced => "Your limits last longer.",
    };
    format!("{starts} {limits}")
}

/// The quality and these settings as they are, with what the person chose. One that the daemon
/// doesn't name is left out.
pub fn items(which: &[Setting], settings: &Settings, chosen: &Chosen) -> Vec<Item> {
    let quality = settings.quality.iter().map(|row| {
        let mine = chosen.quality.filter(|_| row.fixed.is_none());
        let quality = mine.unwrap_or(row.value);
        let (says, all) = match &row.fixed {
            Some(why) => (why.clone(), Vec::new()),
            None => {
                let all = Quality::ALL.map(|quality| starts(row, quality));
                (starts(row, quality), all.into())
            }
        };
        Item {
            value: Value::Quality(quality),
            fixed: row.fixed.is_some(),
            says,
            all,
            idle: false,
        }
    });
    let on = |setting: Setting| {
        let row = settings.row(setting)?;
        let mine = chosen.to.get(&setting).filter(|_| row.fixed.is_none());
        Some(*mine.unwrap_or(&row.on))
    };
    let switches = which.iter().filter_map(|&setting| {
        let row = settings.row(setting)?;
        let says = match setting {
            Setting::SwitchLogins if on(Setting::OtherClients) == Some(true) => TO_CLIENTS,
            Setting::SummarizeSessions => Setting::SummarizeWithClaudeCodexAntigravity.says(),
            setting => setting.says(),
        };
        // The first run asks for a yes to the sentence, so nothing takes its place there.
        // A reply can beat the feed. The old readers no longer describe the switch then.
        let note = row.note.as_deref().filter(|_| {
            settings.confirmed
                && (setting != Setting::SummarizeSessions
                    || row.on && !chosen.to.contains_key(&setting))
        });
        let idle = setting == Setting::OtherClients && on(Setting::SwitchLogins) == Some(false);
        Some(Item {
            value: Value::Switch(setting, on(setting)?),
            fixed: row.fixed.is_some(),
            says: row.fixed.as_deref().or(note).unwrap_or(says).into(),
            all: Vec::new(),
            idle,
        })
    });
    quality.chain(switches).collect()
}

/// The cell where the sentences begin, when they have room beside the names.
pub fn beside(items: &[Item], width: u16) -> Option<usize> {
    let names = items.iter().map(Item::ends).max().unwrap_or(0);
    Some(names + GAP).filter(|at| usize::from(width) >= at + LEAST)
}

/// The rows of each item, and the first one has its name. A tap on any of them is a tap on the
/// item.
pub fn lines(items: &[Item], width: u16) -> Vec<Vec<Line>> {
    let beside = beside(items, width);
    let rows = |item: &Item| item.lines(beside, width.into());
    items.iter().map(rows).collect()
}

impl Item {
    /// What this key gives it: Enter and Space its other value, and an arrow the word on that
    /// side.
    pub const fn pressed(&self, code: Code) -> Option<Value> {
        match (self.value, code) {
            (value, Code::Enter | Code::Char(' ')) => Some(value.other()),
            (Value::Quality(_), Code::Left) => Some(Value::Quality(Quality::Best)),
            (Value::Quality(_), Code::Right) => Some(Value::Quality(Quality::Balanced)),
            _ => None,
        }
    }

    /// What a tap gives it: a word of its own what it says, and any other place its other value.
    pub fn tapped(&self, tap: &Tap) -> Option<Value> {
        if tap.0 == self.value.name() {
            return Some(self.value.other());
        }
        let word = Quality::named(&tap.0).map(Value::Quality)?;
        (word.name() == self.value.name()).then_some(word)
    }

    const fn indent(&self) -> usize {
        match self.value {
            Value::Switch(Setting::OtherClients, _) => 2,
            _ => 0,
        }
    }

    /// Its name, with a mark before it or its values after it. The narrowest phone has no room
    /// for the longest in one row.
    fn head(&self, width: usize) -> Vec<Vec<Piece>> {
        let quiet = self.fixed || self.idle;
        let tone = if quiet { Tone::Dim } else { Tone::Text };
        let label = self.value.label();
        let words = match self.value {
            // A tick means that something is chosen, as in the queue. The box says that it can
            // change, also without color.
            Value::Switch(_, true) => format!("[✓] {label}"),
            Value::Switch(_, false) => format!("[ ] {label}"),
            Value::Quality(quality) if self.fixed => format!("{label}  {}", quality.label()),
            // The chosen one is filled, like the level of a model on the board.
            Value::Quality(chosen) => {
                let word = |quality: Quality| {
                    let on = quality == chosen;
                    let tone = if on { Tone::On } else { Tone::Text };
                    Piece::tap(tone, format!(" {} ", quality.label()), quality.name())
                };
                let mut name = vec![Piece::new(tone, format!("{label} "))];
                let words = Quality::ALL.map(word);
                let cells: usize = name.iter().chain(&words).map(Piece::width).sum();
                if cells > width {
                    return vec![name, words.into()];
                }
                name.extend(words);
                return vec![name];
            }
        };
        let rows = wrap(&words, width, MARK).into_iter();
        rows.map(|row| vec![Piece::new(tone, row)]).collect()
    }

    /// The cell after its name and its values, when they have one row.
    fn ends(&self) -> usize {
        let head = self.head(usize::MAX);
        self.indent() + head.iter().flatten().map(Piece::width).sum::<usize>()
    }

    /// The sentence begins at the cell `beside` of the row with the name, or else under the name.
    fn lines(&self, beside: Option<usize>, width: usize) -> Vec<Line> {
        let mark = match self.value {
            Value::Switch(..) => MARK,
            Value::Quality(_) => 0,
        };
        let at = beside.unwrap_or(self.indent() + mark);
        let room = width.saturating_sub(at).min(MOST);
        let least = self.all.iter().map(|says| wrap(says, room, 0).len());
        let mut says = sentence(&self.says, room, least.max().unwrap_or(1)).into_iter();
        let mut head = self.head(width.saturating_sub(self.indent()));
        if let (Some(at), Some(row)) = (beside, head.first_mut()) {
            let space = " ".repeat(at - self.ends());
            let words = says.next().unwrap_or_default();
            row.push(Piece::new(Tone::Dim, space + &words));
        }
        let head = head.into_iter().map(|row| (self.indent(), row));
        let says = says.map(|row| (at, vec![Piece::new(Tone::Dim, row)]));
        let name = self.value.name();
        head.chain(says)
            .map(|(indent, left)| Line {
                indent: u16::try_from(indent).unwrap_or(u16::MAX),
                tap: Some(Tap(name.into())),
                ..Line::new(name, left)
            })
            .collect()
    }
}

/// The text in as few rows as it needs, and in no fewer than `least`. A single word in the last
/// row looks left over, so the rows above it get shorter, as long as that takes no row more.
fn sentence(text: &str, room: usize, least: usize) -> Vec<String> {
    let rows = wrap(text, room, 0);
    let count = rows.len().max(least);
    (1..=room)
        .rev()
        .map(|room| wrap(text, room, 0))
        .skip_while(|rows| rows.len() < count)
        .take_while(|rows| rows.len() == count)
        .find(|rows| count == 1 || rows[count - 1].contains(' '))
        .unwrap_or(rows)
}

#[cfg(test)]
pub(crate) mod tests;
