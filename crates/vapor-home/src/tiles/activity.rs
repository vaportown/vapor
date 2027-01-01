// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Keep the agent's words visible while its tools run. The approval view
//! keeps the detailed commands and edits that a person needs to review.

use super::*;
use MomentKind::{Agent, Asked, Edited, Ran, Read, ReasoningSummary, Said, Update, Used};

fn tool(m: &Moment) -> bool {
    matches!(m.kind, Ran | Read | Edited | Used)
}

pub(crate) fn summarize(moments: &[Moment]) -> bool {
    moments
        .iter()
        .any(|m| matches!(m.kind, Agent | Update | ReasoningSummary))
        || moments.iter().rev().take_while(|m| tool(m)).count() >= 3
}

/// A final reply can predate the current request. Older progress and reasoning
/// summaries belong to the previous turn and should not look current.
struct Activity<'a> {
    answer: Option<&'a Moment>,
    update: Option<&'a Moment>,
    thinking: Option<&'a Moment>,
    agents: Vec<&'a Moment>,
    tools: Vec<&'a Moment>,
}

impl<'a> Activity<'a> {
    fn new(moments: &'a [Moment]) -> Self {
        let answer = moments.iter().rfind(|m| m.kind == Said);
        let turn = moments
            .iter()
            .rposition(|m| matches!(m.kind, Asked | Said))
            .map_or(0, |at| at + 1);
        let recent = &moments[turn..];
        let request = moments.iter().rposition(|m| m.kind == Asked).unwrap_or(0);
        let mut agents: Vec<_> = moments
            .iter()
            .enumerate()
            .rev()
            .filter(|(i, m)| m.kind == Agent && (m.open || *i >= request))
            .map(|(_, m)| m)
            .collect();
        agents.sort_by_key(|m| !m.open);
        Self {
            answer,
            update: recent.iter().rfind(|m| m.kind == Update),
            thinking: recent.iter().rfind(|m| m.kind == ReasoningSummary),
            agents,
            tools: recent.iter().filter(|m| tool(m)).collect(),
        }
    }

    /// Group completed calls. A refusal, failure, or pending command keeps
    /// its own row so it can't be mistaken for a success.
    fn calls(&self, width: usize, room: usize) -> Vec<Line> {
        if room == 0 || self.tools.is_empty() {
            return Vec::new();
        }
        let important = self
            .tools
            .iter()
            .rev()
            .find(|m| m.open || m.lines.iter().any(|line| line.kind == LineKind::Failed));
        let mut rows = Vec::new();
        let last = self.tools.last().unwrap();
        if let Some(m) = important
            && !std::ptr::eq(*m, *last)
            && room > 2
        {
            rows.push(one_row(m, width, Tone::Text));
        }
        // A single example identifies the group without replaying the output.
        if room > 1 || important.is_some() {
            let m = if room == 1 {
                important.unwrap_or(last)
            } else {
                last
            };
            rows.extend(told(m, width.saturating_sub(2)).0.into_iter().take(1));
        }
        if rows.len() == room {
            return rows;
        }
        let mut groups = Vec::new();
        for (kind, label) in [
            (Ran, "command"),
            (Read, "read"),
            (Edited, "edit"),
            (Used, "tool call"),
        ] {
            let n = self
                .tools
                .iter()
                .filter(|m| m.kind == kind && !m.open)
                .count();
            if n > 0 {
                let s = if n == 1 { "" } else { "s" };
                groups.push(format!("{n} {label}{s}"));
            }
        }
        if !groups.is_empty() {
            rows.push(words(Tone::Dim, cut(&groups.join(" · "), width)));
        }
        rows
    }

    fn grid(&self, width: usize, room: usize) -> Vec<Line> {
        if room == 0 || self.agents.is_empty() {
            return Vec::new();
        }
        let count = self.agents.len();
        let label = format!("Agents · {count}");
        let compact = room == 1;
        let prefix = if compact { label.width() + 2 } else { 0 };
        let width = width.saturating_sub(prefix);
        let columns = (width / 22).clamp(1, 3).min(self.agents.len());
        let cell = width / columns;
        let mut rows = Vec::new();
        if !compact {
            rows.push(Line::heading("", &label));
        }
        for group in self.agents.chunks(columns).take(room - rows.len()) {
            let mut pieces = Vec::new();
            if compact {
                pieces.push(Piece::new(Tone::Dim, format!("{label}  ")));
            }
            for agent in group {
                let (sign, tone) = if agent.open {
                    ("●", Tone::Working)
                } else if agent.lines.iter().any(|l| l.kind == LineKind::Failed) {
                    ("×", Tone::NeedsYou)
                } else {
                    ("○", Tone::Dim)
                };
                let name = cut(
                    agent.text.lines().next().unwrap_or_default(),
                    cell.saturating_sub(4),
                );
                let pad = cell.saturating_sub(2 + name.width());
                pieces.push(Piece::new(tone, sign));
                pieces.push(Piece::new(
                    Tone::Text,
                    format!(" {name}{}", " ".repeat(pad)),
                ));
            }
            rows.push(row(pieces));
        }
        rows
    }
}

/// The expanded session row in a pane without a side preview.
pub(crate) fn inline(
    session: &Session,
    moments: &[Moment],
    width: usize,
    room: usize,
) -> Vec<Line> {
    let active = Activity::new(moments);
    let mut rows = Vec::new();
    for (label, source) in [
        ("Summary", Some(session.summary.as_str())),
        ("Answer", active.answer.map(|m| m.text.as_str())),
        ("Update", active.update.map(|m| m.text.as_str())),
        ("Thinking", active.thinking.map(|m| m.text.as_str())),
    ] {
        if let Some(text) = source.filter(|s| !s.is_empty()) {
            let room = width.saturating_sub(label.len() + 2);
            // The row keeps its place even when only its label fits.
            let mut line = prose(text, room, 1, Tone::Text)
                .pop()
                .unwrap_or_else(|| row(Vec::new()));
            line.left
                .insert(0, Piece::new(Tone::Dim, cut(&format!("{label}  "), width)));
            rows.push(line);
        }
    }
    let local = needs_excerpt(session)
        && moments
            .last()
            .and_then(|m| final_words(session, m))
            .is_some();
    if local && room >= 2 && !rows.is_empty() {
        // Keep the answer and the space for an incoming summary. A short
        // answer can use the second row for the question it answered.
        if let Some(ask) = moments.iter().rfind(|m| m.kind == Asked) {
            rows.push(row(vec![Piece::new(
                Tone::Dim,
                cut(&format!("You  {}", ask.text), width),
            )]));
        } else {
            rows.insert(0, row(vec![Piece::new(Tone::Dim, cut("Latest", width))]));
        }
    } else if session.summary.is_empty() && !local {
        // Keep the list still when a first summary arrives. Until then the
        // answer gets the first available line.
        rows.push(row(vec![Piece::new(
            Tone::Dim,
            cut("No summary yet", width),
        )]));
    }
    rows.truncate(room);
    rows.extend(active.grid(width, room.saturating_sub(rows.len()).min(5)));
    rows
}

pub(super) fn preview(moments: &[Moment], width: usize, room: usize) -> Vec<Line> {
    let active = Activity::new(moments);
    let sections = [
        ("Latest answer", active.answer, 6),
        ("Update", active.update, 3),
        ("Thinking summary", active.thinking, 3),
    ];
    let mut rows = Vec::new();
    let mut needed = sections.iter().filter(|(_, m, _)| m.is_some()).count() * 2;
    let tool_rows = 2 * usize::from(!active.tools.is_empty());
    needed += tool_rows + 2 * usize::from(!active.agents.is_empty());
    for (title, message, max) in sections {
        let Some(message) = message else { continue };
        needed -= 2;
        let left = room.saturating_sub(rows.len());
        if left == 0 {
            break;
        }
        let header = usize::from(left > 1);
        if header > 0 {
            rows.push(Line::heading("", title));
        }
        let limit = left.saturating_sub(needed + header).clamp(1, max);
        rows.extend(said(message, width, limit, Tone::Text));
    }
    let left = room.saturating_sub(rows.len() + tool_rows);
    rows.extend(active.grid(width, left.min(5)));
    rows.extend(active.calls(width, room.saturating_sub(rows.len())));
    rows
}

pub(super) fn tile(moments: &[Moment], width: usize, room: usize, ink: Tone) -> Vec<Line> {
    let active = Activity::new(moments);
    let mut rows = Vec::new();
    for m in [active.answer, active.update, active.thinking]
        .into_iter()
        .flatten()
    {
        let left = room.saturating_sub(rows.len());
        if left == 0 {
            break;
        }
        rows.extend(said(m, width, left.min(3), ink));
    }
    rows.extend(active.calls(width, room.saturating_sub(rows.len())));
    rows.extend(active.grid(width, room.saturating_sub(rows.len())));
    rows
}
