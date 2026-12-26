// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Portable, non-executable views. The source supplies measurements or choices.
//! The person owns edits. No terminal geometry, callbacks, or paths cross this API.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const ROUTE: &str = "/v1/views";
pub const MAX_BYTES: usize = 32 * 1024;
pub const MAX_ROWS: usize = 128;
pub const MAX_VALUE: u32 = 999_999_999;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Session(String),
    Mission(String),
}

impl Subject {
    pub fn id(&self) -> &str {
        match self {
            Self::Session(id) | Self::Mission(id) => id,
        }
    }

    pub fn key(&self) -> String {
        match self {
            Self::Session(id) => format!("session/{id}"),
            Self::Mission(id) => format!("mission/{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub previous: Option<u32>,
    /// An absent reading is unknown. Zero is a successful measurement.
    #[serde(default)]
    pub current: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Layout {
    Compare { unit: String, above: u32 },
    Choices,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub version: u8,
    pub title: String,
    pub layout: Layout,
    /// An author-supplied label for the run. The host assigns the revision.
    pub result: String,
    pub rows: Vec<Row>,
}

pub fn valid_text(s: &str, limit: usize) -> bool {
    s.len() <= limit
        && !s.trim().is_empty()
        && s.chars().all(|ch| {
            // Preserve joining characters used by scripts and emoji, but refuse
            // control sequences, directional overrides and Kitty placeholders.
            !ch.is_control()
                && !matches!(
                    ch,
                    '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
                        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
                        | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{10eeee}'
                )
        })
}

impl Document {
    pub fn check(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err("Use view version 1.".into());
        }
        if !valid_text(&self.title, 96) || !valid_text(&self.result, 64) {
            return Err("Give the view a title and result name of at most 96 and 64 bytes.".into());
        }
        if let Layout::Compare { unit, above } = &self.layout
            && (!valid_text(unit, 12) || *above > MAX_VALUE)
        {
            return Err("Use a unit of up to 12 bytes and a limit of up to nine digits.".into());
        }
        if self.rows.len() > MAX_ROWS {
            return Err(format!("Use at most {MAX_ROWS} rows."));
        }
        let mut ids = BTreeSet::new();
        for (i, row) in self.rows.iter().enumerate() {
            let index = i + 1;
            if row.id.is_empty()
                || row.id.len() > 64
                || !row
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                || !ids.insert(&row.id)
            {
                return Err(format!(
                    "Row {index} needs a unique ID of up to 64 letters, digits, dots, underscores, or hyphens."
                ));
            }
            if !valid_text(&row.label, 192) || (!row.note.is_empty() && !valid_text(&row.note, 512))
            {
                return Err(format!(
                    "Check row {index}. Use one line, up to 192 bytes for the label and 512 for the note."
                ));
            }
            if [row.previous, row.current]
                .into_iter()
                .flatten()
                .any(|value| value > MAX_VALUE || self.layout == Layout::Choices)
            {
                return Err(format!(
                    "Row {index} has a measurement outside the layout. Only comparisons take numbers of up to nine digits."
                ));
            }
        }
        if serde_json::to_vec(self).map_err(|e| e.to_string())?.len() > MAX_BYTES {
            return Err("Keep a view within 32 KiB.".into());
        }
        Ok(())
    }

    pub fn preferences(&self) -> Preferences {
        Preferences {
            above: match self.layout {
                Layout::Compare { above, .. } => Some(above),
                Layout::Choices => None,
            },
            ..Preferences::default()
        }
    }

    pub fn project(&self, prefs: &Preferences) -> Projection<'_> {
        let mut rows = Vec::new();
        let mut missing = 0;
        let mut over = 0;
        let mut kept = 0;
        let mut max = 1;
        for row in &self.rows {
            let selected = prefs.kept.contains(&row.id);
            kept += usize::from(selected);
            if let Some(above) = prefs.above {
                match row.current {
                    None => missing += 1,
                    Some(value) => {
                        max = max.max(value);
                        over += usize::from(value > above);
                        if prefs.filtered && value <= above {
                            continue;
                        }
                    }
                }
            } else if prefs.filtered && !selected {
                continue;
            }
            rows.push(row);
        }
        match prefs.order {
            Order::Source => (),
            Order::Label => rows.sort_by_key(|r| &r.label),
            Order::Priority => rows.sort_by_key(|r| match prefs.above {
                Some(_) => r.current.map(std::cmp::Reverse),
                None => Some(std::cmp::Reverse(u32::from(prefs.kept.contains(&r.id)))),
            }),
        }
        Projection {
            rows,
            missing,
            over,
            kept,
            max,
        }
    }
}

pub struct Projection<'a> {
    pub rows: Vec<&'a Row>,
    pub missing: usize,
    pub over: usize,
    pub kept: usize,
    pub max: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    #[default]
    Priority,
    Source,
    Label,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    pub above: Option<u32>,
    pub filtered: bool,
    pub order: Order,
    pub hide_bars: bool,
    pub kept: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub revision: u64,
    pub document: Document,
    pub at: u64,
    pub author: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct View {
    pub revision: u64,
    pub active: Option<Published>,
    pub offered: Option<Published>,
    pub pinned: bool,
    pub prefs: Preferences,
    pub undo: Option<Preferences>,
}

/// Only this bounded preview travels on the screen feed. The reader requests the rest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub subject: Subject,
    pub revision: u64,
    pub pinned: bool,
    pub offer: bool,
    pub active: bool,
    pub title: String,
    pub result: String,
    pub at: u64,
    pub finding: String,
    pub rows: Vec<Row>,
    pub selected: Vec<bool>,
    pub unit: Option<String>,
    pub above: Option<u32>,
    pub max: u32,
    pub order: Order,
    pub filtered: bool,
    pub bars: bool,
    pub remaining: usize,
}

impl Projection<'_> {
    pub fn finding(&self, doc: &Document, prefs: &Preferences) -> String {
        let total = doc.rows.len();
        match (&doc.layout, prefs.above) {
            (Layout::Compare { .. }, _) if total == 0 => "No readings".into(),
            (Layout::Compare { unit, .. }, Some(above)) => {
                format!("{} >{} {unit} · {} missing", self.over, above, self.missing)
            }
            _ => format!("{} kept of {total}", self.kept),
        }
    }
}

impl Card {
    pub fn fits(&self, layout: &Layout) -> bool {
        self.active
            && match layout {
                Layout::Choices => self.unit.is_none(),
                Layout::Compare { unit, .. } => self.unit.as_ref() == Some(unit),
            }
    }

    /// Copy display settings without transferring the source, rows, or personal choices.
    pub fn copy_layout(&self, prefs: &mut Preferences) {
        prefs.order = self.order;
        prefs.filtered = self.filtered;
        prefs.above = self.above;
        prefs.hide_bars = !self.bars;
    }
}

impl View {
    pub fn card(&self, subject: Subject) -> Option<Card> {
        let publication = self.active.as_ref().or(self.offered.as_ref())?;
        let doc = &publication.document;
        let defaults = doc.preferences();
        let prefs = if self.active.is_some() {
            &self.prefs
        } else {
            &defaults
        };
        let results = doc.project(prefs);
        let unit = match &doc.layout {
            Layout::Compare { unit, .. } => Some(unit.clone()),
            Layout::Choices => None,
        };
        let finding = results.finding(doc, prefs);
        let selected = results
            .rows
            .iter()
            .take(4)
            .map(|r| prefs.kept.contains(&r.id))
            .collect();
        let rows = results
            .rows
            .iter()
            .take(4)
            .map(|&r| Row {
                note: String::new(),
                ..r.clone()
            })
            .collect();
        Some(Card {
            subject,
            revision: self.revision,
            pinned: self.pinned,
            offer: self.offered.is_some(),
            active: self.active.is_some(),
            title: doc.title.clone(),
            result: doc.result.clone(),
            at: publication.at,
            unit,
            finding,
            rows,
            selected,
            above: prefs.above,
            max: results.max,
            order: prefs.order,
            filtered: prefs.filtered,
            bars: !prefs.hide_bars,
            remaining: results.rows.len().saturating_sub(4),
        })
    }

    /// An identical retry after a dropped reply succeeds without another write.
    pub fn submit(&mut self, author: &str, submission: Submission, now: u64) -> Result<(), String> {
        let Submission {
            base,
            publish,
            document,
        } = submission;
        document.check()?;
        let existing = if publish { &self.active } else { &self.offered };
        if base.checked_add(1) == Some(self.revision)
            && existing.as_ref().is_some_and(|old| {
                old.revision == self.revision && old.author == author && old.document == document
            })
        {
            return Ok(());
        }
        if base != self.revision {
            return Err(STALE.into());
        }
        let next = Published {
            revision: base + 1,
            document,
            author: author.into(),
            at: now,
        };
        if publish {
            let Some(old) = self.active.as_ref() else {
                return Err("Review the proposal in Vapor first.".into());
            };
            if self.offered.is_some()
                || old.author != author
                || old.document.layout != next.document.layout
                || old.document.title != next.document.title
            {
                return Err("The source or layout changed, or a proposal awaits review. Propose the view again.".into());
            }
            let retain = |p: &mut Preferences| {
                p.kept
                    .retain(|id| next.document.rows.iter().any(|row| &row.id == id))
            };
            retain(&mut self.prefs);
            if let Some(prev) = &mut self.undo {
                retain(prev);
            }
            self.active = Some(next);
        } else {
            self.offered = Some(next);
        }
        self.revision += 1;
        Ok(())
    }

    pub fn edit(&mut self, base: u64, action: Edit) -> Result<(), String> {
        if self.revision != base {
            return Err(STALE.into());
        }
        match action {
            Edit::Accept => {
                let doc = self.offered.take().ok_or(STALE)?;
                self.prefs = doc.document.preferences();
                self.active = Some(doc);
                self.undo = None;
            }
            Edit::Decline => {
                self.offered.take().ok_or(STALE)?;
            }
            Edit::Remove => {
                *self = Self {
                    revision: base,
                    ..Self::default()
                };
            }
            _ if self.active.is_none() => return Err(STALE.into()),
            Edit::Pin(on) => self.pinned = on,
            Edit::Set(prefs) => {
                let doc = &self.active.as_ref().unwrap().document;
                if prefs.above.is_some() != matches!(doc.layout, Layout::Compare { .. })
                    || prefs.above.is_some_and(|x| x > MAX_VALUE)
                    || prefs.kept.len() > MAX_ROWS
                    || prefs
                        .kept
                        .iter()
                        .any(|id| !doc.rows.iter().any(|r| &r.id == id))
                {
                    return Err("These choices no longer fit the view. Reopen it.".into());
                }
                self.undo = Some(std::mem::replace(&mut self.prefs, prefs));
            }
            Edit::Undo => self.prefs = self.undo.take().ok_or("There is no edit to undo.")?,
        }
        self.revision += 1;
        Ok(())
    }
}

const STALE: &str = "The view changed. Read its latest revision and try again.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Edit {
    Accept,
    Decline,
    Pin(bool),
    Set(Preferences),
    Undo,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub base: u64,
    pub publish: bool,
    pub document: Document,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// A person may name a subject. A session can only address its own task
    /// or, for a mission chat, that mission.
    pub subject: Option<Subject>,
    pub mission: bool,
    pub submit: Option<Submission>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub subject: Subject,
    pub revision: u64,
    pub active: bool,
    pub proposed: bool,
}
