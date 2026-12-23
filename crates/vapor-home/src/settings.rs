// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The list of what Vapor does by itself. The first run shows the part of it that a careful
//! person may not want, and Settings under the logins shows all of it.
//!
//! Each item has a mark, a name, and a sentence that says what Vapor does. The sentence stands
//! beside the name, or under it in a narrower pane. Nobody has to look for it, because one of
//! them says where text goes and what that costs.
//!
//! The quality of new sessions stands above them. It has a value and no mark, because neither
//! of its values means off.

use crate::view::{Line, Piece, Tap, Tone, wrap};
use std::collections::BTreeMap;
use vapor_proto::home::HomeRequest;
use vapor_proto::settings::{Quality, Setting, Settings};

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

/// Cells before a value, and between the names and the sentences beside them.
const GAP: usize = 2;
/// Cells of a mark and the space after it.
const MARK: usize = 4;
/// With fewer cells than this, a sentence beside its name would be a tall and narrow column.
const LEAST: usize = 36;
/// A wide pane gives a sentence no more than this. Two short rows are quicker to read than one
/// long row, and they are the same in every pane that has room for them.
const MOST: usize = 44;

/// What an item says, or what it can say.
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

    const fn other(self) -> Self {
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
    fn take(&mut self, value: Value) {
        match value {
            Value::Quality(quality) => self.quality = Some(quality),
            Value::Switch(setting, on) => {
                self.to.insert(setting, on);
            }
        }
    }

    /// Gives this item its other value.
    pub fn turn(&mut self, item: &Item) {
        if !item.fixed {
            self.take(item.value.other());
        }
    }

    /// Takes in what was chosen after this.
    pub fn join(&mut self, later: Self) {
        self.quality = later.quality.or(self.quality);
        self.to.extend(later.to);
    }

    /// Asks the daemon for it. `confirm` says that the person saw the whole list.
    pub fn ask(self, confirm: bool) -> HomeRequest {
        HomeRequest::Set {
            to: self.to,
            quality: self.quality,
            confirm,
        }
    }
}

/// What these items say. Those that the person can't change stay out of it, because the daemon
/// can refuse the whole request for one of them.
impl<'a> FromIterator<&'a Item> for Chosen {
    fn from_iter<T: IntoIterator<Item = &'a Item>>(items: T) -> Self {
        let mut all = Self::default();
        for item in items.into_iter().filter(|item| !item.fixed) {
            all.take(item.value);
        }
        all
    }
}

/// One item as the person sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub value: Value,
    /// The person can't change it here, and the sentence says why.
    fixed: bool,
    says: String,
    /// It has no effect while the one above it is off.
    idle: bool,
}

/// The quality and these settings as they are, with what the person chose. One that the daemon
/// doesn't name is left out.
pub fn items(which: &[Setting], settings: &Settings, chosen: &Chosen) -> Vec<Item> {
    let item = |value, fixed: &Option<String>, says: String| Item {
        value,
        fixed: fixed.is_some(),
        says: fixed.clone().unwrap_or(says),
        idle: false,
    };
    let quality = settings.quality.iter().map(|row| {
        let mine = chosen.quality.filter(|_| row.fixed.is_none());
        let quality = mine.unwrap_or(row.value);
        let says = match row.means(quality) {
            "" => quality.says().into(),
            models => format!("New sessions start with {models}."),
        };
        item(Value::Quality(quality), &row.fixed, says)
    });
    let switches = which.iter().filter_map(|setting| {
        let row = settings.row(*setting)?;
        let mine = chosen.to.get(setting).filter(|_| row.fixed.is_none());
        let value = Value::Switch(*setting, *mine.unwrap_or(&row.on));
        Some(item(value, &row.fixed, setting.says().into()))
    });
    let mut items: Vec<_> = quality.chain(switches).collect();
    let stays = Value::Switch(Setting::SwitchLogins, false);
    if items.iter().any(|item| item.value == stays) {
        for item in &mut items {
            item.idle = matches!(item.value, Value::Switch(Setting::OtherClients, _));
        }
    }
    items
}

/// The rows of each item, and the first one has its name. A tap on any of them is a tap on the
/// item.
pub fn lines(items: &[Item], width: u16) -> Vec<Vec<Line>> {
    let width = usize::from(width);
    let names = items.iter().map(Item::ends).max().unwrap_or(0);
    let beside = Some(names + GAP).filter(|at| width >= at + LEAST);
    items.iter().map(|item| item.lines(beside, width)).collect()
}

impl Item {
    const fn indent(&self) -> usize {
        match self.value {
            Value::Switch(Setting::OtherClients, _) => 2,
            _ => 0,
        }
    }

    /// Its name, with a mark before it or a value after it. The narrowest phone has no room for
    /// the longest name in one row.
    fn head(&self, width: usize) -> Vec<Vec<Piece>> {
        let quiet = self.fixed || self.idle;
        let tone = if quiet { Tone::Dim } else { Tone::Text };
        let label = self.value.label();
        match self.value {
            // A tick means that something is chosen, as in the queue. The box says that it can
            // change, also without color.
            Value::Switch(_, on) => {
                let mark = if on { "[✓]" } else { "[ ]" };
                let rows = wrap(&format!("{mark} {label}"), width, MARK);
                rows.into_iter()
                    .map(|row| vec![Piece::new(tone, row)])
                    .collect()
            }
            Value::Quality(quality) => {
                let name = Piece::new(tone, format!("{label}{:GAP$}", ""));
                let value = Piece::new(tone, quality.label());
                if self.fixed {
                    return vec![vec![name, value]];
                }
                let arrow = |arrow: &str| Piece::new(Tone::Dim, arrow);
                vec![vec![name, arrow("‹ "), value, arrow(" ›")]]
            }
        }
    }

    /// The cell after its name and its value, when they have one row.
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
        let mut says = sentence(&self.says, room).into_iter();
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

/// A single word in the last row looks left over. So the rows above it get shorter, as long as
/// that takes no row more.
fn sentence(text: &str, room: usize) -> Vec<String> {
    let rows = wrap(text, room, 0);
    let count = rows.len();
    (1..=room)
        .rev()
        .map(|room| wrap(text, room, 0))
        .take_while(|rows| rows.len() == count)
        .find(|rows| count == 1 || rows[count - 1].contains(' '))
        .unwrap_or(rows)
}

#[cfg(test)]
mod tests;
