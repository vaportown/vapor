// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Put live pull request details in the space a session title already has.

use crate::grid::Safe;
use crate::layout::{Frame, Region, Row, Spot, What};
use crate::view::{Form, Metadata, Tone, Which};
use std::collections::HashMap;
use vapor_proto::home::{Home, Live, PullState};

/// Which detail to show in a session title.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Style {
    #[default]
    Default,
    Checks,
    Pull,
}

/// A single change to displayed metadata. Coordinates count cells from zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub session: String,
    /// Empty when the title had spare cells.
    pub before: String,
    pub after: String,
    pub row: u16,
    pub col: u16,
}

/// What would change on the visible titles.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub eligible: usize,
    pub visible: usize,
    pub replaced: usize,
    pub hidden: usize,
    pub safe: bool,
    pub changes: Vec<Change>,
}

#[derive(Clone, Copy)]
enum Label {
    Checks(u32, u32),
    Pull(u64),
}

impl Label {
    fn from_live(live: &[Live], style: Style) -> Option<Self> {
        let mut pulls = live.iter().filter(|l| matches!(l, Live::Pull { .. }));
        let &Live::Pull {
            number,
            state,
            passed,
            checks,
            ..
        } = pulls.next()?
        else {
            return None;
        };
        if pulls.next().is_some() || number == 0 || passed > checks {
            return None;
        }
        match style {
            Style::Pull => Some(Self::Pull(number)),
            Style::Checks if state == PullState::Checking && checks > 0 => {
                Some(Self::Checks(passed, checks))
            }
            _ => None,
        }
    }

    fn text(self) -> String {
        match self {
            Self::Checks(passed, checks) => format!("{passed}/{checks}"),
            Self::Pull(number) => format!("#{number}"),
        }
    }

    /// Reserve enough cells for 11/11 even while the count reads 9/11.
    fn cells(self) -> u16 {
        match self {
            Self::Checks(_, checks) => 3 + 2 * checks.ilog10() as u16,
            Self::Pull(number) => 2 + number.ilog10() as u16,
        }
    }

    // The preview may add only a label the formatter could have written.
    fn displayed(spot: &Spot) -> Option<Self> {
        let What::Words(word, Tone::Text) = &spot.what else {
            return None;
        };
        let text = word.as_str();
        if spot.tap.is_some() || usize::from(spot.width) != text.len() {
            return None;
        }
        let label = if let Some(n) = text.strip_prefix('#') {
            let n = n.parse().ok()?;
            (n > 0).then_some(Self::Pull(n))?
        } else {
            let (passed, checks) = text.split_once('/')?;
            let (passed, checks) = (passed.parse().ok()?, checks.parse().ok()?);
            (checks > 0 && passed <= checks).then_some(Self::Checks(passed, checks))?
        };
        (label.text() == text).then_some(label)
    }
}

fn title(row: &Row) -> bool {
    row.metadata != Metadata::Fixed
        && row.which == Which::Sessions
        && row.region != Region::Side
        && row.form == Form::Row
        && !row.asks
        && !row.more
        && row.cursor.is_none()
        && !row.key.is_empty()
        && row.tap.as_ref().and_then(|tap| tap.0.strip_prefix("open ")) == Some(row.key.as_str())
}

struct Place {
    at: usize,
    col: u16,
    replace: bool,
}

fn place(row: &Row, cells: u16) -> Option<Place> {
    // Compact cards use a single space on either side of a badge. Keep
    // the two-cell gap after titles in the wider search table.
    let gap = if row.region == Region::Tiles { 2 } else { 3 };
    for (i, pair) in row.spots.windows(2).enumerate() {
        let end = pair[0].x.checked_add(pair[0].width)?;
        if pair[1].x.saturating_sub(end) >= cells + gap && pair[1].tap.is_none() {
            return Some(Place {
                at: i + 1,
                col: pair[1].x - cells - 1,
                replace: false,
            });
        }
    }
    let Metadata::Word(at) = row.metadata else {
        return None;
    };
    let spot = row.spots.get(at)?;
    if spot.tap.is_some() || spot.width < cells || !matches!(spot.what, What::Words(_, Tone::Dim)) {
        return None;
    }
    Some(Place {
        at,
        col: spot.x,
        replace: true,
    })
}

/// A live line for the same ID twice is ambiguous even when one has no PR.
fn labels(home: &Home, style: Style) -> HashMap<&str, Option<Label>> {
    let mut labels = HashMap::with_capacity(home.live.len());
    for now in &home.live {
        labels
            .entry(now.id.as_str())
            .and_modify(|label| *label = None)
            .or_insert_with(|| Label::from_live(&now.live, style));
    }
    labels
}

/// The report can quote only the short or full model that the host put there.
/// Check all requested replacements in one pass over the sessions.
fn models_match(home: &Home, mut words: HashMap<&str, &str>) -> bool {
    if words.is_empty() {
        return true;
    }
    for session in &home.sessions {
        let Some(word) = words.remove(session.id.as_str()) else {
            continue;
        };
        let short = session.family.map_or(session.client.name(), |f| f.name());
        if crate::ends::apart(session.effort, session.ultra).1
            || (word != short && word != crate::tiles::model(session, home))
        {
            return false;
        }
        if words.is_empty() {
            return true;
        }
    }
    false
}

/// Use the available gap first, then the optional model label.
pub fn apply(frame: &mut Frame, home: &Home, style: Style) -> Report {
    fit(frame, home, style, false)
}

/// Apply a preference to a freshly laid out frame. Keeping the model allows only
/// the gap between the two ends of the title. Default takes no pass over the rows.
pub fn fit(frame: &mut Frame, home: &Home, style: Style, keep_model: bool) -> Report {
    let mut result = Report {
        safe: true,
        ..Report::default()
    };
    if style == Style::Default
        || !home
            .live
            .iter()
            .flat_map(|n| &n.live)
            .any(|l| matches!(l, Live::Pull { .. }))
    {
        return result;
    }
    let labels = labels(home, style);
    let mut models = HashMap::new();
    let mut edits = Vec::new();
    for (i, row) in frame.rows.iter().enumerate().filter(|(_, row)| title(row)) {
        let Some(Some(label)) = labels.get(row.key.as_str()) else {
            continue;
        };
        result.eligible += 1;
        let Some(slot) = place(row, label.cells()).filter(|p| !keep_model || !p.replace) else {
            result.hidden += 1;
            continue;
        };
        let before = if slot.replace {
            let What::Words(word, _) = &row.spots[slot.at].what else {
                return Report::default();
            };
            if models.insert(row.key.as_str(), word.as_str()).is_some() {
                return Report::default();
            }
            result.replaced += 1;
            word.as_str().to_owned()
        } else {
            String::new()
        };
        let after = label.text();
        let spot = Spot {
            x: slot.col,
            width: after.len() as u16,
            what: What::Words(Safe::new(&after), Tone::Text),
            tap: None,
        };
        result.changes.push(Change {
            session: row.key.clone(),
            before,
            after,
            row: row.y,
            col: slot.col,
        });
        edits.push((i, slot, spot));
    }
    // A stale or invalid model marker cancels the entire plan before the first write.
    if !models_match(home, models) {
        return Report::default();
    }
    result.visible = edits.len();
    for (i, slot, spot) in edits {
        let row = &mut frame.rows[i];
        if slot.replace {
            row.spots[slot.at] = spot;
        } else {
            row.spots.insert(slot.at, spot);
        }
        row.metadata = Metadata::Fixed;
    }
    result
}

/// Ask the screen which session would receive this tap, without dispatching it.
pub fn tap_session(frame: &Frame, col: u16, row: u16) -> Option<String> {
    let hit = crate::targets::hit(frame, col, row)?;
    if hit.which != Which::Sessions {
        return None;
    }
    let id = hit.tap.0.strip_prefix("open ")?;
    (frame.rows[hit.row].key == id).then(|| id.to_owned())
}

/// Compare a fresh layout and its preview. Reversing only the allowed label change
/// must recover every action, word, coordinate, and focus flag of the original frame.
pub fn same_behavior(a: &Frame, b: &Frame) -> bool {
    a.cols == b.cols
        && a.whole == b.whole
        && a.thumbs == b.thumbs
        && a.rows.len() == b.rows.len()
        && a.rows
            .iter()
            .zip(&b.rows)
            .all(|(left, right)| left == right || restored(left, right) == Some(true))
}

fn restored(original: &Row, preview: &Row) -> Option<bool> {
    if !title(original) || preview.metadata != Metadata::Fixed {
        return None;
    }
    let i = original
        .spots
        .iter()
        .zip(&preview.spots)
        .position(|(a, b)| a != b)?;
    let word = &preview.spots[i];
    let label = Label::displayed(word)?;
    let slot = place(original, label.cells())?;
    if i != slot.at || word.x != slot.col {
        return None;
    }
    let mut restored = preview.clone();
    if slot.replace {
        restored.spots[i] = original.spots[i].clone();
    } else {
        restored.spots.remove(i);
    }
    restored.metadata = original.metadata;
    Some(restored == *original)
}

#[cfg(test)]
mod tests;
