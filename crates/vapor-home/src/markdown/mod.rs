// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.chapters] Agent prose becomes screen pieces, never terminal escapes.
//! Parse before clipping. The reader caches the result by revision and width.

use crate::grid::Safe;
use crate::view::{CellWidth, Inline, Line, Piece, Tone};
use linkify::{LinkFinder, LinkKind};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, TextMergeWithOffset};
use runs::Runs;
use table::Table;
pub use web::WebLink;

mod runs;
mod table;
#[cfg(test)]
mod tests;
mod web;

pub(crate) fn lines(text: &str, width: usize) -> Vec<Line> {
    lines_in(text, width, Tone::Text)
}

pub(crate) fn lines_in(text: &str, width: usize, tone: Tone) -> Vec<Line> {
    render(text, width, tone, Format::Reader)
}

/// A single slot fills its width even when the author broke a sentence
/// across lines. Join the rendered pieces, keeping styles and taps.
pub(crate) fn preview(text: &str, width: usize, most: usize, tone: Tone) -> Vec<Line> {
    if most != 1 {
        return excerpt(text, width, most, tone);
    }
    if width == 0 {
        return Vec::new();
    }
    let mut left = Vec::new();
    let mut used = 0;
    for line in render(text, usize::MAX / 2, tone, Format::Single(width)) {
        if line.left.is_empty() {
            continue;
        }
        if !left.is_empty() {
            left.push(Piece::new(tone, " "));
            used += 1;
        }
        used += line.left.iter().map(Piece::width).sum::<usize>();
        left.extend(line.left);
        if used > width {
            break;
        }
    }
    if left.is_empty() {
        return Vec::new();
    }
    let mut line = Line::new("", left);
    if used > width {
        ellipsis(&mut line, width, tone);
    }
    vec![line]
}

/// A summary keeps its natural word wrapping even when only its first row fits.
pub(crate) fn excerpt(text: &str, width: usize, most: usize, tone: Tone) -> Vec<Line> {
    if width == 0 || most == 0 {
        return Vec::new();
    }
    let mut lines = render(text, width, tone, Format::Card(most));
    if lines.len() > most {
        lines.truncate(most);
        ellipsis(lines.last_mut().unwrap(), width, tone);
    }
    lines
}

/// Mark a cut without making the ellipsis a button.
fn ellipsis(last: &mut Line, width: usize, tone: Tone) {
    let mut room = width - 1;
    last.left.retain_mut(|piece| {
        if room == 0 {
            return false;
        }
        if let Piece::Text { text, .. } = piece {
            if text.width() > room {
                let mut end = 0;
                for (letter, cells) in crate::view::letters(text) {
                    if cells > room {
                        break;
                    }
                    end += letter.len();
                    room -= cells;
                }
                text.truncate(end);
                room = 0;
                return end > 0;
            }
            room -= text.width();
        }
        true
    });
    last.left.push(Piece::new(tone, "…"));
}

/// For a search match or a one-line label that supplies its own emphasis.
pub fn plain(text: &str) -> String {
    if simple(text) {
        return Safe::new(text.trim_end()).as_str().to_owned();
    }
    let rows = render(text, usize::MAX / 2, Tone::Text, Format::Plain);
    rows.iter()
        .map(Line::text)
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_owned()
}

/// The line-oriented CLI has no link inspector. Put each destination after the
/// report once, even if its label has several spans or it was cited twice.
pub fn report(text: &str) -> String {
    if !text.contains("://") {
        return plain(text);
    }
    let rows = render(text, usize::MAX / 2, Tone::Text, Format::Plain);
    let mut words = rows.iter().map(Line::text).collect::<Vec<_>>().join("\n");
    for url in visible_links(&rows) {
        words.push('\n');
        words.push_str(url.as_str());
    }
    words
}

fn visible_links(rows: &[Line]) -> impl Iterator<Item = WebLink> + '_ {
    let mut shown = std::collections::HashSet::new();
    rows.iter()
        .flat_map(|line| &line.left)
        .filter_map(move |piece| {
            let Piece::Text { tap: Some(tap), .. } = piece else {
                return None;
            };
            if !shown.insert(tap) {
                return None;
            }
            WebLink::from_tap(tap)
        })
}

/// Native readers use the same destinations as a printed report. Code,
/// HTML, image sources and malformed addresses remain ordinary text.
#[cfg(feature = "desktop")]
pub(crate) fn addresses(text: &str, room: usize) -> Vec<WebLink> {
    let rows = render(text, usize::MAX / 2, Tone::Text, Format::Plain);
    visible_links(&rows).take(room).collect()
}

fn simple(text: &str) -> bool {
    let start = text.trim_start();
    !text.contains([
        '*', '_', '~', '`', '[', '<', '>', '\\', '&', '#', '|', ':', '\t', '\r', '\n',
    ]) && !start.starts_with(['-', '+', '='])
        && !text.starts_with("    ")
        && !start.starts_with(|c: char| c.is_ascii_digit())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Reader,
    Card(usize),
    Single(usize),
    Plain,
}

fn render(text: &str, width: usize, tone: Tone, format: Format) -> Vec<Line> {
    let plain = format == Format::Plain;
    let limit = match format {
        // Each row in a single-line summary contributes at least one space.
        Format::Card(rows) | Format::Single(rows) => Some(rows),
        Format::Reader | Format::Plain => None,
    };
    if text.is_empty() {
        return Vec::new();
    }
    let width = width.max(1);
    if simple(text) {
        return Line::flow("", tone, Safe::new(text).as_str(), width);
    }
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH;
    let events = Parser::new_ext(text, options).into_offset_iter();
    let mut doc = Document {
        width,
        tone,
        rows: Vec::new(),
        current: Runs::default(),
        hang: 0,
    };
    let mut marks = vec![Inline::default()];
    let mut lists = Vec::new();
    let mut quotes = 0usize;
    let mut code = false;
    let mut image = 0;
    let mut label: Option<(String, Runs)> = None;
    let mut table = Table::default();
    let mut literal = 0;
    let mut finder = LinkFinder::new();
    finder.kinds(&[LinkKind::Url]);

    for (event, range) in TextMergeWithOffset::new(events) {
        if limit.is_some_and(|most| doc.rows.len() > most) {
            break;
        }
        if literal > 0 {
            match event {
                Event::Start(_) => literal += 1,
                Event::End(_) => literal -= 1,
                _ => {}
            }
            continue;
        }
        let mark = *marks.last().unwrap();
        let before = &text[..range.start];
        let after = &text[range.end..];
        let source = &text[range];
        let block = matches!(
            event,
            Event::Start(
                Tag::Heading { .. }
                    | Tag::Paragraph
                    | Tag::List(_)
                    | Tag::Item
                    | Tag::BlockQuote(_)
                    | Tag::CodeBlock(_)
                    | Tag::Table(_)
                    | Tag::HtmlBlock
            ) | Event::Rule
        );
        if block {
            if !matches!(event, Event::Start(Tag::Paragraph)) {
                doc.finish();
            }
            if limit.is_none() && before.trim_end_matches([' ', '\t']).ends_with("\n\n") {
                doc.gap();
            }
        }
        let caption = label.is_some();
        let runs = match &mut label {
            Some((_, runs)) => runs,
            None => &mut doc.current,
        };
        match event {
            // Unquoted globs and array calls are common in coding sessions.
            Event::Start(Tag::Strong | Tag::Emphasis)
                if source.starts_with('*')
                    && (before.ends_with('/')
                        || source.starts_with("**/") && after.starts_with('/')) =>
            {
                runs.push(Safe::new(source).as_str(), mark, None);
                literal = 1;
            }
            Event::Start(Tag::Link { .. })
                if before.ends_with(char::is_alphanumeric)
                    && source.starts_with('[')
                    && !source.contains("://") =>
            {
                runs.push(Safe::new(source).as_str(), mark, None);
                literal = 1;
            }
            Event::Start(Tag::Heading { .. } | Tag::Strong | Tag::TableHead) => {
                marks.push(Inline { bold: true, ..mark })
            }
            Event::Start(Tag::Emphasis) => marks.push(Inline {
                italic: true,
                ..mark
            }),
            Event::Start(Tag::Strikethrough) => marks.push(Inline {
                strike: true,
                ..mark
            }),
            Event::End(TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough) => {
                marks.pop();
            }
            Event::End(TagEnd::Heading(_)) => {
                marks.pop();
                doc.finish();
            }
            Event::Start(Tag::List(first)) => lists.push(first),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
                doc.hang = 0;
            }
            Event::Start(Tag::Item) => {
                let depth = lists.len().saturating_sub(1).min(8);
                let bullet = match lists.last_mut() {
                    Some(Some(n)) => {
                        let bullet = format!("{n}. ");
                        *n += 1;
                        bullet
                    }
                    _ if plain => "- ".to_owned(),
                    _ => "• ".to_owned(),
                };
                let pad = (depth * 2).min(width.saturating_sub(4));
                let prefix = " ".repeat(pad) + &bullet;
                doc.hang = prefix.width();
                runs.push(&prefix, mark, None);
            }
            Event::TaskListMarker(checked) => {
                if let Some((_, rest)) = runs.text.rsplit_once('•')
                    && rest == " "
                {
                    let pad = " ".repeat(runs.text.len() - "• ".len());
                    *runs = Runs::default();
                    runs.push(&pad, mark, None);
                }
                runs.push(if checked { "☑ " } else { "☐ " }, mark, None);
            }
            Event::Start(Tag::BlockQuote(_)) => {
                quotes += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                doc.finish();
                quotes -= 1;
                doc.hang = 0;
            }
            Event::Start(Tag::Paragraph) if quotes > 0 && runs.text.is_empty() => {
                doc.continue_block(quotes, mark);
            }
            // A separate paragraph inside a list is often an indented command.
            Event::Start(Tag::Paragraph) if !lists.is_empty() && runs.text.is_empty() => {
                let pad = before.rsplit('\n').next().unwrap_or_default();
                if !pad.is_empty() && pad.bytes().all(|c| c == b' ') {
                    doc.hang = pad.len();
                    runs.push(pad, mark, None);
                }
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::HtmlBlock) => doc.finish(),
            Event::Start(Tag::CodeBlock(_)) => {
                code = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                code = false;
                doc.finish();
            }
            Event::Start(Tag::Link { dest_url, .. }) if image == 0 => {
                label = Some((dest_url.into_string(), Runs::default()));
            }
            Event::End(TagEnd::Link) if image == 0 => {
                if let Some((url, caption)) = label.take() {
                    doc.current.link(caption, &url, mark);
                }
            }
            Event::Start(Tag::Image { .. }) => {
                image += 1;
            }
            Event::End(TagEnd::Image) => {
                image -= 1;
            }
            Event::Code(text) => runs.push(
                Safe::new(&text).as_str(),
                Inline { code: true, ..mark },
                None,
            ),
            Event::Text(text) if code => doc.literal(&text, Inline { code: true, ..mark }),
            // A chapter excerpt can end after a table header, before its separator.
            Event::Text(text)
                if plain
                    && !caption
                    && table.align.is_empty()
                    && text.starts_with('|')
                    && text.ends_with('|')
                    && text.len() > 1 =>
            {
                let parts = text.split('|').map(str::trim).filter(|t| !t.is_empty());
                let header = parts.collect::<Vec<_>>().join("   ");
                runs.push(Safe::new(&header).as_str(), mark, None);
            }
            Event::Html(text) => doc.literal(&text, mark),
            Event::InlineHtml(text) => runs.push(Safe::new(&text).as_str(), mark, None),
            Event::Text(text) if image == 0 && !caption && text.contains("://") => {
                for part in finder.spans(&text) {
                    if part.kind().is_some()
                        && let Some(link) = WebLink::parse(part.as_str())
                    {
                        runs.web(Runs::default(), link, mark);
                    } else {
                        runs.push(Safe::new(part.as_str()).as_str(), mark, None);
                    }
                }
            }
            Event::Text(text) => runs.push(Safe::new(&text).as_str(), mark, None),
            Event::SoftBreak | Event::HardBreak if caption => runs.push(" ", mark, None),
            Event::SoftBreak | Event::HardBreak => {
                doc.finish();
                doc.continue_block(quotes, mark);
            }
            Event::Rule if !plain && limit.is_none() => {
                doc.rows.push(Line::new(
                    "",
                    vec![Piece::new(Tone::Dim, "─".repeat(width.min(32)))],
                ));
            }
            Event::Start(Tag::Table(align)) => table.align = align,
            Event::End(TagEnd::TableCell) => table.cell(std::mem::take(&mut doc.current)),
            Event::End(TagEnd::TableHead) => {
                marks.pop();
                table.end_row();
            }
            Event::End(TagEnd::TableRow) => table.end_row(),
            Event::End(TagEnd::Table) => {
                // A single row or a text label has no columns to align.
                let compact = matches!(format, Format::Single(_) | Format::Plain);
                doc.rows
                    .extend(std::mem::take(&mut table).lines(width, tone, compact));
            }
            _ => {}
        }
    }
    doc.finish();
    doc.rows
}

struct Document {
    width: usize,
    tone: Tone,
    rows: Vec<Line>,
    current: Runs,
    hang: usize,
}

impl Document {
    /// A line break in the source stays inside its list item or quotation.
    fn continue_block(&mut self, quotes: usize, mark: Inline) {
        let prefix = if quotes > 0 {
            let prefix = "│ ".repeat(quotes.min(4));
            self.hang = prefix.width();
            prefix
        } else {
            " ".repeat(self.hang)
        };
        self.current.push(&prefix, mark, None);
    }

    fn finish(&mut self) {
        if !self.current.text.is_empty() {
            let runs = std::mem::take(&mut self.current);
            self.rows
                .extend(runs.wrap(self.tone, self.width, self.hang));
        }
    }

    fn gap(&mut self) {
        if self.rows.last().is_some_and(|row| !row.left.is_empty()) {
            self.rows.push(Line::blank());
        }
    }

    fn literal(&mut self, text: &str, mark: Inline) {
        for part in text.split_inclusive('\n') {
            let line = part.trim_end_matches('\n').replace('\t', "    ");
            self.current.push(Safe::new(&line).as_str(), mark, None);
            if part.ends_with('\n') {
                if self.current.text.is_empty() {
                    self.rows.push(Line::blank());
                } else {
                    self.finish();
                }
            }
        }
    }
}
