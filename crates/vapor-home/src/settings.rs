// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The list of what Vapor does by itself. The first run shows the part of it that a careful
//! person may not want, and Settings under the logins shows all of it.
//!
//! Each item has a mark, a name, and a sentence that says what Vapor does. The sentence stands
//! beside the name, or under it in a narrower pane. Nobody has to look for it, because one of
//! them says where text goes and what that costs.
//!
//! The quality of new sessions stands above them. Each of its values has a row of its own with
//! the models that it means, and a round mark, because choosing one lets go of the other.

use crate::view::{CellWidth, Cx, Line, Piece, Tap, Tone, wrap};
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
/// What a switch says while the one that it belongs to is off.
const IDLE: &str = "Only while the switch above is on.";
/// What stands above the switches.
const SWITCHES: &str = "Vapor does these without asking.";

/// Cells between the names and the sentences beside them.
const GAP: usize = 2;
/// Cells of a mark and the space after it.
const MARK: usize = 4;
/// With fewer cells than this, a sentence beside its name would be a tall and narrow column.
const LEAST: usize = 36;
/// A wide pane gives a sentence no more than this. Two short rows are quicker to read than one
/// long row, and they are the same in every pane that has room for them.
const MOST: usize = 44;

/// What an item is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    /// One of the values that the quality can have.
    Quality(Quality),
    Switch(Setting),
}

impl What {
    /// Names the item in a tap and for the highlight.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Quality(quality) => quality.name(),
            Self::Switch(setting) => setting.name(),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Quality(quality) => quality.label(),
            Self::Switch(setting) => setting.label(),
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
    /// Chooses this quality, or gives the switch its other value. One that the person can't
    /// change keeps its own.
    pub fn turn(&mut self, item: &Item) {
        match item.what {
            What::Quality(quality) if !item.fixed && !item.on => self.quality = Some(quality),
            What::Switch(setting) if !item.fixed => {
                self.to.insert(setting, !item.on);
            }
            _ => {}
        }
    }

    /// First run sends the whole list. Settings sends one item. Each answer goes with the
    /// sentence the person saw. Leave their quality default alone unless they changed it.
    #[must_use]
    pub fn ask(&self, items: &[Item], confirm: bool) -> HomeRequest {
        let mut to = BTreeMap::new();
        let mut quality = None;
        for item in items.iter().filter(|item| !item.fixed) {
            match item.what {
                What::Quality(_) => quality = self.quality,
                What::Switch(setting) => {
                    let on = self.to.get(&setting).copied().unwrap_or(item.on);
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
    pub what: What,
    /// The switch is on, or this is the chosen quality.
    pub on: bool,
    /// The person can't change it here, and the list says why.
    fixed: bool,
    says: String,
    /// It has no effect while the one above it is off.
    idle: bool,
}

/// The list as the person sees it.
#[derive(Debug)]
pub struct List {
    /// The values of the quality come first.
    pub items: Vec<Item>,
    /// What stands beside the name of the quality, and then what else can stand there on this
    /// screen. It has the rows of the longest one, so that nothing moves when somebody chooses.
    about: Vec<String>,
}

/// The rows of the list.
#[derive(Debug)]
pub struct Rows {
    pub lines: Vec<Line>,
    /// The first row of each item.
    pub at: Vec<usize>,
    /// How many more there is room for. A list that scrolls has room for any number.
    pub spare: usize,
}

/// What stands above the values of the quality.
fn quality_heading() -> String {
    format!("{} for new sessions", Quality::LABEL)
}

/// What the stronger one costs, or what goes before both of them until the person has `chosen`
/// one. What nobody can change here says only why.
fn about(row: &QualityRow, chosen: bool) -> Vec<String> {
    if let Some(why) = &row.fixed {
        return vec![why.clone()];
    }
    let [best, balanced] = Quality::ALL.map(Quality::label);
    let mut says = vec![format!("{best} uses up your limits sooner.")];
    let saved = row.saved.as_ref().map(|saved| {
        format!("You saved {saved}. Choose {best} or {balanced} to use that instead.")
    });
    says.extend(row.note.clone().or(saved));
    if !chosen {
        says.reverse();
    }
    says
}

impl List {
    /// The quality and these switches as they are, with what the person chose. One that the
    /// daemon doesn't name is left out.
    pub fn of(which: &[Setting], settings: &Settings, chosen: &Chosen) -> Self {
        let (mut items, mut says) = (Vec::new(), Vec::new());
        if let Some(row) = &settings.quality {
            let mine = chosen.quality.filter(|_| row.fixed.is_none());
            // A default that the person saved goes before both words.
            let value = mine.or(row.saved.is_none().then_some(row.value));
            says = about(row, mine.is_some());
            items.extend(Quality::ALL.map(|quality| {
                let models = row.means(quality);
                Item {
                    what: What::Quality(quality),
                    on: value == Some(quality),
                    fixed: row.fixed.is_some(),
                    // Without a client there are no models to name.
                    says: match models {
                        "" => String::new(),
                        models => format!("{models}."),
                    },
                    idle: false,
                }
            }));
        }
        let on = |setting: Setting| {
            let row = settings.row(setting)?;
            let mine = chosen.to.get(&setting).filter(|_| row.fixed.is_none());
            Some(*mine.unwrap_or(&row.on))
        };
        items.extend(which.iter().filter_map(|&setting| {
            let row = settings.row(setting)?;
            let idle = setting == Setting::OtherClients && on(Setting::SwitchLogins) == Some(false);
            let says = match setting {
                _ if idle => IDLE,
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
            Some(Item {
                what: What::Switch(setting),
                on: on(setting)?,
                fixed: row.fixed.is_some(),
                says: row.fixed.as_deref().or(note).unwrap_or(says).into(),
                idle,
            })
        }));
        Self { items, about: says }
    }

    /// The cell where the sentences begin, when they have room beside the names.
    pub fn beside(&self, width: u16) -> Option<usize> {
        let heading = self.about.first().map(|_| quality_heading().width());
        let names = self.items.iter().map(Item::ends).chain(heading).max()?;
        Some(names + GAP).filter(|at| usize::from(width) >= at + LEAST)
    }

    /// All of it in this much `room`. Space goes where it helps most to tell one thing from the
    /// next. A pane that can't show the whole list scrolls, and shows it as it is in a larger
    /// one. On a phone, everything to press has space under it for a thumb.
    pub fn rows(&self, cx: &Cx, room: usize) -> Rows {
        let width = usize::from(cx.width);
        let beside = self.beside(cx.width);
        let is_value = |item: &&Item| matches!(item.what, What::Quality(_));
        let values = self.items.iter().take_while(is_value).count();
        let switches = self.items.len() - values;
        // The values are short words, so their models have room beside them in more panes.
        let models = beside.or_else(|| {
            let values = &self.items[..values];
            let at = values.iter().map(Item::ends).max()? + GAP;
            let fit = values.iter().all(|item| at + item.says.width() <= width);
            fit.then_some(at)
        });
        let rows = |(n, item): (usize, &Item)| {
            let beside = if n < values { models } else { beside };
            item.lines(beside, width)
        };
        let items: Vec<_> = self.items.iter().enumerate().map(rows).collect();
        let mut lines = self.heading(beside, width);

        let used = lines.len() + usize::from(switches > 0);
        let used = used + items.iter().map(Vec::len).sum::<usize>();
        let mut spare = room
            .checked_sub(used)
            .filter(|_| !cx.narrow())
            .unwrap_or(usize::MAX);
        let mut fits = |rows: usize| {
            let rest = spare.checked_sub(rows);
            spare = rest.unwrap_or(0);
            rest.is_some()
        };
        let apart = fits(usize::from(values > 0));
        let airy = fits(switches.saturating_sub(1));
        let under = fits(1);

        let mut at = Vec::new();
        for (n, rows) in items.into_iter().enumerate() {
            let space = match n {
                n if n < values => cx.narrow(),
                n if n == values => apart && n > 0,
                _ => airy,
            };
            if space {
                lines.push(Line::blank());
            }
            if n == values {
                let rows = wrap(SWITCHES, width, 0).into_iter();
                lines.extend(rows.map(|row| Line::new("list", vec![Piece::new(Tone::Text, row)])));
                if under {
                    lines.push(Line::blank());
                }
            }
            at.push(lines.len());
            lines.extend(rows);
        }
        Rows { lines, at, spare }
    }

    /// The name of the quality, and what stands beside it or under it.
    fn heading(&self, beside: Option<usize>, width: usize) -> Vec<Line> {
        let Some(says) = self.about.first() else {
            return Vec::new();
        };
        let words = |tone| move |row: String| vec![Piece::new(tone, row)];
        let room = width.saturating_sub(beside.unwrap_or(0)).min(MOST);
        let rows = self.about.iter().map(|says| wrap(says, room, 0).len());
        let says = sentence(says, room, rows.max().unwrap_or(1)).into_iter();
        let name = wrap(&quality_heading(), width, 0).into_iter();
        let name = name.map(words(Tone::Text)).collect();
        rows_of(
            "list",
            (0, name),
            says.map(words(Tone::Dim)).collect(),
            beside,
            0,
        )
    }
}

impl Item {
    /// What Enter does to it, when it does something.
    pub const fn enter(&self) -> &'static str {
        match self.what {
            _ if self.fixed => "",
            What::Quality(_) if self.on => "",
            What::Quality(_) => "Enter chooses it.",
            What::Switch(_) if self.on => "Enter turns it off.",
            What::Switch(_) => "Enter turns it on.",
        }
    }

    const fn indent(&self) -> usize {
        match self.what {
            What::Switch(Setting::OtherClients) => 2,
            _ => 0,
        }
    }

    /// Its mark and its name. The narrowest phone has no room for the longest in one row.
    fn name(&self, width: usize) -> Vec<Vec<Piece>> {
        let quiet = self.fixed || self.idle;
        let tone = if quiet { Tone::Dim } else { Tone::Text };
        // A tick means that something is chosen, as in the queue. The box says that it can
        // change, also without color.
        let mark = match (self.what, self.on) {
            (What::Quality(_), true) => "(•)",
            (What::Quality(_), false) => "( )",
            (What::Switch(_), true) => "[✓]",
            (What::Switch(_), false) => "[ ]",
        };
        let words = format!("{mark} {}", self.what.label());
        let rows = wrap(&words, width, MARK).into_iter();
        rows.map(|row| vec![Piece::new(tone, row)]).collect()
    }

    /// The cell after its name, when that has one row.
    fn ends(&self) -> usize {
        self.indent() + cells(&self.name(usize::MAX).concat())
    }

    /// Its sentence. Most people don't expect that a push can go through, so that stands out
    /// while it is so.
    fn says(&self, room: usize) -> Vec<Vec<Piece>> {
        if self.says.is_empty() {
            return Vec::new();
        }
        let approve = Setting::ApprovePermissions;
        let mut first =
            self.on && self.what == What::Switch(approve) && self.says == approve.says();
        let rows = sentence(&self.says, room, 1).into_iter();
        rows.map(|row| {
            let end = row.find('.').map(|at| at + 1);
            let at = if first { end.unwrap_or(row.len()) } else { 0 };
            first &= end.is_none();
            let (first, rest) = row.split_at(at);
            let words = [(Tone::Text, first), (Tone::Dim, rest)].into_iter();
            let words = words.filter(|(_, words)| !words.is_empty());
            words.map(|(tone, words)| Piece::new(tone, words)).collect()
        })
        .collect()
    }

    /// The sentence begins at the cell `beside` of the row with the name, or else under the name.
    /// A tap on any of the rows is a tap on the item.
    fn lines(&self, beside: Option<usize>, width: usize) -> Vec<Line> {
        let under = self.indent() + MARK;
        let room = width.saturating_sub(beside.unwrap_or(under)).min(MOST);
        let name = self.name(width.saturating_sub(self.indent()));
        let key = self.what.name();
        let mut lines = rows_of(key, (self.indent(), name), self.says(room), beside, under);
        for line in &mut lines {
            line.tap = Some(Tap(key.into()));
            // Turning summaries on is a yes to their readers and price.
            line.asks = !self.on && self.what == What::Switch(Setting::SummarizeSessions);
        }
        lines
    }
}

fn cells(pieces: &[Piece]) -> usize {
    pieces.iter().map(Piece::width).sum()
}

/// A name with its indent, and its sentence: from the cell `beside` of the same row on, or from
/// the cell `under` of the next one.
fn rows_of(
    key: &str,
    (indent, mut name): (usize, Vec<Vec<Piece>>),
    says: Vec<Vec<Piece>>,
    beside: Option<usize>,
    under: usize,
) -> Vec<Line> {
    let mut says = says.into_iter();
    if let (Some(at), Some(row)) = (beside, name.first_mut())
        && let Some(first) = says.next()
    {
        let space = at.saturating_sub(indent + cells(row));
        row.push(Piece::new(Tone::Dim, " ".repeat(space)));
        row.extend(first);
    }
    let name = name.into_iter().map(|row| (indent, row));
    let says = says.map(|row| (beside.unwrap_or(under), row));
    name.chain(says)
        .map(|(indent, left)| Line {
            indent: u16::try_from(indent).unwrap_or(u16::MAX),
            ..Line::new(key, left)
        })
        .collect()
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
