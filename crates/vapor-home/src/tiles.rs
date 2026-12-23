// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What a session did last: in a tile among the others, and in the preview.
//!
//! The words come from the client's own record of the conversation, so they look the same for
//! every client and wrap at any width.
//!
//! A tile answers one question before anyone reads it. A red ground needs the person, a lit
//! one works, and one without a ground is done. The mark before the title says the same
//! without colors. A lower tile first loses what the session did, then what it said, and then
//! its summary.

use crate::view::{Cx, Ground, Line, Piece, Tap, Tone, age, cut, wrap};
use unicode_width::UnicodeWidthStr;
use vapor_core::usage_outlook::{day, when};
use vapor_proto::home::{
    Chapter, Home, LineKind, Moment, MomentKind, Recent, Secs, Session, SessionState,
};

/// Rows of a tile above what its session said: the title, two rows of summary, and a blank one.
const HEAD: usize = 4;
/// A ground of its own needs a row of words and a blank one on each side. A lower tile has only
/// its head, and the ground lies behind that.
const LOWEST: usize = HEAD + 3;
/// The verbs stand in a column of their own, so that what they are about lines up.
const VERB: usize = 8;
/// The times of chapters do the same in a preview with this many columns.
const TIME: usize = 9;
const WIDE: u16 = 60;
/// Rows of a command, or of what the person asked. The session itself has the rest.
const LONG: usize = 6;

/// A session among the others, in at most `cx.rows` rows.
pub fn tile(session: &Session, recent: Option<&Recent>, home: &Home, cx: &Cx) -> Vec<Line> {
    let height = usize::from(cx.rows);
    let mut rows = vec![title(session, cx)];
    let room = height.saturating_sub(1).min(2);
    let summary = start(&doing(session, home, cx), under(cx), room);
    rows.extend(summary.into_iter().map(|row| words(Tone::Dim, row)));
    if height >= LOWEST {
        rows.resize(HEAD, Line::blank());
        rows.extend(body(session, past(session, recent), cx, height - HEAD));
    } else if height > 2 {
        rows.resize(height, Line::blank());
        rows = on(ground(session), 0, rows);
    }
    rows.truncate(height);
    for row in &mut rows {
        row.key.clone_from(&session.id);
        row.tap = Some(open(session));
    }
    rows
}

fn ground(session: &Session) -> Ground {
    match session.state {
        SessionState::NeedsYou => Ground::Alarm,
        SessionState::Working => Ground::Soft,
        _ => Ground::None,
    }
}

/// What a session said last and what it did since, on the ground that shows its state.
fn body(session: &Session, moments: &[Moment], cx: &Cx, height: usize) -> Vec<Line> {
    // One cell stays free at the right end of the ground.
    let width = under(cx).saturating_sub(1);
    let ground = ground(session);
    if ground == Ground::None {
        return gist(moments, width, 6, height, Tone::Dim);
    }
    // While it works, what it does matters more than what it said.
    let said = if ground == Ground::Soft { 3 } else { 6 };
    let mut rows = vec![Line::blank()];
    rows.extend(gist(moments, width, said, height - 2, Tone::Quiet));
    rows.resize(height, Line::blank());
    on(ground, 1, rows)
}

/// More about a session: where it runs, its chapters, and what it did last. `chapters` has the
/// newest one first. Everything fits in `cx.rows`, so the newest words are in view.
pub fn preview(
    session: &Session,
    recent: Option<&Recent>,
    chapters: &[&Chapter],
    home: &Home,
    cx: &Cx,
) -> Vec<Line> {
    let mut title = title(session, cx);
    title.tap = Some(open(session));
    let mut rows = vec![title];
    rows.extend(facts(session, under(cx)));
    rows.push(Line::blank());
    if chapters.is_empty() {
        let doing = start(&doing(session, home, cx), under(cx), 3);
        rows.extend(doing.into_iter().map(|row| words(Tone::Text, row)));
    } else {
        rows.extend(contents(chapters, cx));
    }
    rows.push(Line::blank());
    let left = usize::from(cx.rows).saturating_sub(rows.len());
    rows.extend(record(past(session, recent), cx.width, left));
    rows.truncate(usize::from(cx.rows));
    for row in &mut rows {
        row.key.clone_from(&session.id);
    }
    rows
}

/// What a session did, on its ground, in at most `rows` rows of a preview. The newest moments
/// are there in full, and the ones before them have a row each.
pub fn record(moments: &[Moment], width: u16, rows: usize) -> Vec<Line> {
    let width = usize::from(width).saturating_sub(4);
    let mut free = rows.saturating_sub(2);
    let mut parts: Vec<Vec<Line>> = Vec::new();
    let mut first = moments.len();
    while let Some(at) = first.checked_sub(1) {
        let mut part = told(&moments[at], width);
        // Words have a blank row around them. Steps stand together.
        let next = moments.get(first);
        if next.is_some_and(|next| is_words(next) || is_words(&moments[at])) {
            part.push(Line::blank());
        }
        if part.len() > free {
            if !parts.is_empty() || free < 2 {
                break;
            }
            // Even the last one is too long. An agent says first what matters most.
            let more = part.len() - (free - 1);
            part.truncate(free - 1);
            part.push(words(Tone::Dim, format!("{more} more lines")));
        }
        free -= part.len();
        parts.push(part);
        first = at;
    }
    if parts.is_empty() {
        return Vec::new();
    }
    let before = &moments[first.saturating_sub(free.saturating_sub(1))..first];
    if !before.is_empty() {
        let mut part: Vec<_> = before.iter().map(|m| one_row(m, Tone::Text)).collect();
        part.push(Line::blank());
        parts.push(part);
    }
    parts.push(vec![Line::blank()]);
    let mut rows: Vec<_> = parts.into_iter().rev().flatten().collect();
    rows.push(Line::blank());
    on(Ground::Soft, 2, rows)
}

/// What a session does: its request, why it waits, or its newest summary.
pub fn doing(session: &Session, home: &Home, cx: &Cx) -> String {
    match session.state {
        SessionState::NeedsYou => {
            let mut needs = home.needs.iter();
            let need = needs.find(|need| need.session.as_ref() == Some(&session.id));
            let text = need.map_or(&*session.summary, |need| &need.text);
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        SessionState::WaitingForUsage { until } => match until.filter(|at| *at > cx.now) {
            Some(at) => {
                let at = when(at, cx.now, cx.utc_offset);
                format!("No usage left. It returns {at}.")
            }
            None => "No usage left.".into(),
        },
        _ => session.summary.clone(),
    }
}

/// What happened so far. A step that waits for the person's leave hasn't happened yet.
fn past<'a>(session: &Session, recent: Option<&'a Recent>) -> &'a [Moment] {
    let moments = recent.map_or(&[][..], |recent| &recent.moments[..]);
    match moments.split_last() {
        Some((last, before))
            if session.state == SessionState::NeedsYou
                && !is_words(last)
                && last.lines.is_empty() =>
        {
            before
        }
        _ => moments,
    }
}

// ---- Rows ----

fn open(session: &Session) -> Tap {
    Tap(format!("open {}", session.id))
}

fn title(session: &Session, cx: &Cx) -> Line {
    let updated = match session.state {
        SessionState::Closed => day(session.updated, cx.utc_offset),
        _ => age(cx.now, session.updated),
    };
    let left = vec![
        Piece::state(session.state),
        Piece::new(Tone::Text, " "),
        Piece::new(Tone::Title, &*session.title),
    ];
    Line::new("", left).right(vec![Piece::new(Tone::Dim, updated)])
}

/// Cells for words under the title.
fn under(cx: &Cx) -> usize {
    usize::from(cx.width).saturating_sub(2)
}

/// A row under the title. It starts where the title does.
fn words(tone: Tone, text: impl Into<String>) -> Line {
    Line {
        indent: 2,
        ..Line::new("", vec![Piece::new(tone, text)])
    }
}

/// A row with something in the column of the verbs.
fn step(verb: &str, tone: Tone, text: impl Into<String>) -> Line {
    let mut row = words(tone, text);
    let verb = Piece::new(Tone::Dim, format!("{verb:VERB$}"));
    row.left.insert(0, verb);
    row
}

/// Puts rows on a ground. What stands at the right keeps `edge` cells free.
fn on(ground: Ground, edge: usize, mut rows: Vec<Line>) -> Vec<Line> {
    for row in &mut rows {
        row.ground = ground;
        if !row.right.is_empty() {
            row.right.push(Piece::new(Tone::Dim, " ".repeat(edge)));
        }
    }
    rows
}

/// The first rows of a text, without the blank ones. The last ends in `…` when more follows.
fn start(text: &str, width: usize, most: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for paragraph in text.lines().filter(|line| !line.trim().is_empty()) {
        // An agent can write a page without a break, and nobody sees more of it than this.
        let near: String = paragraph.chars().take(width * (most + 1)).collect();
        for row in wrap(&near, width, 0) {
            if rows.len() == most {
                if let Some(last) = rows.last_mut() {
                    *last = cut(&format!("{last}…"), width);
                }
                return rows;
            }
            rows.push(row);
        }
    }
    rows
}

/// An agent writes Markdown. This leaves out the signs around bold words and code, before a
/// heading, and at the ends of a block of code.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut block = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            block = !block;
            continue;
        }
        if block {
            out.push_str(line);
        } else {
            let heading = line.trim_start_matches('#').strip_prefix(' ');
            let heading = heading.filter(|_| line.starts_with('#'));
            unmark(heading.unwrap_or(line), &mut out);
        }
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out
}

/// Adds a line without the signs around bold words and code.
fn unmark(line: &str, out: &mut String) {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    let (mut code, mut before) = (false, None);
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        let bold = rest.strip_prefix("**").filter(|tail| {
            // `src/**/*.rs` and `2**3` have two stars, too.
            let after = tail.chars().next();
            let path = [before, after].contains(&Some('/'));
            let inside = word(before) && word(after) || space(before) && space(after);
            !code && !path && !inside
        });
        if let Some(tail) = bold {
            (rest, before) = (tail, Some('*'));
            continue;
        }
        if c == '`' {
            code = !code;
        } else {
            out.push(c);
        }
        (rest, before) = (&rest[c.len_utf8()..], Some(c));
    }
}

// ---- Moments ----

const fn verb(kind: MomentKind) -> &'static str {
    match kind {
        MomentKind::Asked => "You",
        MomentKind::Said => "",
        MomentKind::Ran => "Ran",
        MomentKind::Read => "Read",
        MomentKind::Edited => "Edited",
        MomentKind::Used => "Used",
    }
}

/// How many lines an edit changed, such as `+10  -2`.
fn changed(moment: &Moment) -> Vec<Piece> {
    let counts = [('+', moment.added), ('-', moment.removed)].into_iter();
    let counts = counts.filter_map(|(sign, lines)| Some((sign, lines.filter(|n| *n > 0)?)));
    let counts: Vec<_> = counts.map(|(sign, n)| format!("{sign}{n}")).collect();
    if counts.is_empty() {
        return Vec::new();
    }
    vec![Piece::new(Tone::Dim, counts.join("  "))]
}

/// A moment in one row.
fn one_row(moment: &Moment, ink: Tone) -> Line {
    let mut lines = moment.text.lines();
    let mut text = lines.next().unwrap_or_default().to_owned();
    if lines.next().is_some() {
        text.push('…');
    }
    if moment.kind == MomentKind::Said {
        return words(ink, plain(&text));
    }
    step(verb(moment.kind), ink, text).right(changed(moment))
}

/// What a session said last, in at most `said` rows, and a row for each thing it did since. The
/// last of them also has the newest line that came back.
fn gist(moments: &[Moment], width: usize, said: usize, height: usize, ink: Tone) -> Vec<Line> {
    let last = moments.iter().rposition(|m| m.kind == MomentKind::Said);
    let text = last.map_or(String::new(), |at| {
        // An agent can write pages. A tile shows a few rows, and it is drawn often.
        let near = moments[at].text.chars().take(4 * width * said);
        plain(&near.collect::<String>())
    });
    let text = start(&text, width, said.min(height)).into_iter();
    let mut rows: Vec<_> = text.map(|row| words(ink, row)).collect();
    let gap = usize::from(!rows.is_empty());
    let since = &moments[last.map_or(0, |at| at + 1)..];
    let free = height.saturating_sub(rows.len() + gap);
    let newest = since
        .last()
        .filter(|m| free > 1 && m.kind != MomentKind::Edited);
    let newest = newest.and_then(|m| m.lines.last());
    let steps = since.len().min(free - usize::from(newest.is_some()));
    if steps > 0 {
        rows.extend(std::iter::repeat_n(Line::blank(), gap));
        let steps = &since[since.len() - steps..];
        rows.extend(steps.iter().map(|m| one_row(m, ink)));
        rows.extend(newest.map(|line| step("", Tone::Dim, line.text.trim())));
    }
    rows
}

/// A moment with everything that came back.
fn told(moment: &Moment, width: usize) -> Vec<Line> {
    if moment.kind == MomentKind::Said {
        let rows = wrap(&plain(&moment.text), width, 0).into_iter();
        return rows.map(|row| words(Tone::Text, row)).collect();
    }
    let hang = if moment.kind == MomentKind::Ran { 4 } else { 0 };
    let text = wrap(&moment.text, width.saturating_sub(VERB), hang);
    let more = text.len().saturating_sub(LONG);
    let mut verb = verb(moment.kind);
    let mut rows = Vec::new();
    for row in text.into_iter().take(LONG) {
        rows.push(step(std::mem::take(&mut verb), Tone::Text, row));
    }
    rows[0].right = changed(moment);
    if more > 0 {
        rows.push(step("", Tone::Dim, format!("{more} more lines")));
    }
    let edit = moment.kind == MomentKind::Edited;
    let lines = moment.lines.iter();
    let lines: Vec<_> = lines
        .map(|line| (line.kind, line.text.replace('\t', "    ")))
        .collect();
    // The space that all changed lines start with is only their place in the file.
    let full = lines
        .iter()
        .filter(|(_, text)| edit && !text.trim().is_empty());
    let deep = full.map(|(_, text)| text.len() - text.trim_start_matches(' ').len());
    let deep = deep.min().unwrap_or(0);
    for (kind, text) in &lines {
        let (sign, tone) = match kind {
            LineKind::Added => ("+ ", Tone::Added),
            LineKind::Removed => ("- ", Tone::Removed),
            LineKind::Failed => ("", Tone::Removed),
            LineKind::Plain if edit => ("  ", Tone::Dim),
            LineKind::Plain => ("", Tone::Dim),
        };
        let text = text.get(deep..).unwrap_or_default();
        rows.push(step("", tone, format!("{sign}{text}")));
    }
    rows
}

/// Somebody wrote it. Everything else is a step.
fn is_words(moment: &Moment) -> bool {
    matches!(moment.kind, MomentKind::Asked | MomentKind::Said)
}

// ---- Above the record, in the preview ----

fn model(session: &Session) -> String {
    match (session.family, session.effort) {
        (Some(family), Some(effort)) => format!("{} {}", family.name(), effort.name()),
        (Some(family), None) => family.name().into(),
        (None, _) => session.client.name().into(),
    }
}

/// What runs the session and where, in as few rows as fit. No fact breaks in two.
fn facts(session: &Session, width: usize) -> Vec<Line> {
    let mut rows: Vec<String> = Vec::new();
    for fact in [model(session), session.folder.clone()] {
        match rows.last_mut() {
            Some(row) if row.width() + 3 + fact.width() <= width => {
                row.push_str("   ");
                row.push_str(&fact);
            }
            _ => rows.push(fact),
        }
    }
    rows.into_iter().map(|row| words(Tone::Dim, row)).collect()
}

/// When something happened: `3:09pm` today, and `22 Dec` before.
fn time(at: Secs, now: Secs, utc_offset: i32) -> String {
    const DAY: i64 = 86_400;
    let wall = |at: Secs| at.cast_signed().saturating_add(i64::from(utc_offset));
    if wall(at).div_euclid(DAY) != wall(now).div_euclid(DAY) {
        return day(at, utc_offset);
    }
    let minutes = wall(at).rem_euclid(DAY) / 60;
    let half = if minutes < 720 { "am" } else { "pm" };
    let hour = (minutes / 60 + 11) % 12 + 1;
    format!("{hour}:{:02}{half}", minutes % 60)
}

/// The chapters, in about a third of the preview. The record needs the rest.
fn contents(chapters: &[&Chapter], cx: &Cx) -> Vec<Line> {
    let most = usize::from(cx.rows / 3);
    let column = if cx.width >= WIDE { TIME } else { 0 };
    let mut rows = Vec::new();
    for (i, chapter) in chapters.iter().enumerate() {
        let time = time(chapter.at, cx.now, cx.utc_offset);
        let mut title = words(Tone::Text, &*chapter.title);
        if column == 0 {
            title.right = vec![Piece::new(Tone::Dim, time)];
        } else {
            let time = Piece::new(Tone::Dim, format!("{time:>7}  "));
            title.left.insert(0, time);
        }
        // The first one is what the session works on.
        let tone = if i == 0 { Tone::Text } else { Tone::Dim };
        let summary = start(&chapter.summary, under(cx).saturating_sub(column), 3);
        if i > 0 && rows.len() + 1 + summary.len() > most {
            let earlier = chapters.len() - i;
            rows.push(words(Tone::Dim, format!("{earlier} earlier")));
            break;
        }
        rows.push(title);
        rows.extend(summary.into_iter().map(|row| Line {
            indent: 2 + column as u16,
            ..words(tone, row)
        }));
    }
    rows
}

#[cfg(test)]
#[path = "tiles_tests.rs"]
mod tests;
