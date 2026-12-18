// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A read-only projection for a complete document. Keep the source for editing,
//! streaming, and exact copies. No URL or attachment in this model is an action.

mod chunks;
mod forum_image;
pub use forum_image::ForumImage;

use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};
use std::fmt::Write;
use std::ops::Range;

const MAX_BYTES: usize = 128 * 1024;
const MAX_DEPTH: usize = 32;
const MAX_BLOCKS: usize = 2048;
const MAX_PARTS: usize = 8192;
const MAX_TEXT: usize = MAX_BYTES * 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "surface", derive(uniffi::Enum))]
pub enum MarkdownKind {
    Paragraph,
    Heading,
    Code,
    TableHeader,
    TableRow,
    Rule,
    Literal,
}

#[derive(Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "surface", derive(uniffi::Record))]
pub struct MarkdownRun {
    pub text: String,
    pub strong: bool,
    pub emphasis: bool,
    pub strike: bool,
    pub code: bool,
    /// Includes the destination in the visible text. Never hand it to a URL loader.
    pub destination: bool,
}

#[derive(Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "surface", derive(uniffi::Record))]
pub struct MarkdownCell {
    pub runs: Vec<MarkdownRun>,
}

/// A leaf with its list and quote context. Source coordinates are half-open
/// UTF-8 byte ranges. The start offset also identifies this block within the body.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(feature = "surface", derive(uniffi::Record))]
pub struct MarkdownBlock {
    pub kind: MarkdownKind,
    pub start: u64,
    pub end: u64,
    /// Heading rank (zero for other blocks).
    pub level: u8,
    pub indent: u8,
    pub quote_depth: u8,
    pub marker: String,
    pub info: String,
    pub runs: Vec<MarkdownRun>,
    pub cells: Vec<MarkdownCell>,
}

impl MarkdownBlock {
    fn new(kind: MarkdownKind, span: &Range<usize>) -> Self {
        Self {
            kind,
            start: span.start as u64,
            end: span.end as u64,
            level: 0,
            indent: 0,
            quote_depth: 0,
            marker: String::new(),
            info: String::new(),
            runs: Vec::new(),
            cells: Vec::new(),
        }
    }
}

// spec[impl markdown.rich.shared]
// spec[impl markdown.source.utf8]
// spec[impl markdown.budget.degrade]
#[cfg_attr(feature = "surface", uniffi::export)]
pub fn markdown_document(source: &str) -> Vec<MarkdownBlock> {
    let doc = if source.len() <= MAX_BYTES {
        parse(source).unwrap_or_default()
    } else {
        Vec::new()
    };
    chunks::project(source, doc)
}

/// Preserve Markdown punctuation while showing characters that would alter
/// direction, command spelling, or the terminal state.
#[cfg_attr(feature = "surface", uniffi::export)]
pub fn markdown_source(source: &str) -> String {
    visible(source, true)
}

// spec[impl markdown.text.control]
// spec[impl markdown.text.invisible-shown]
fn visible(source: &str, exact: bool) -> String {
    let mut out = String::with_capacity(source.len());
    for ch in source.chars() {
        push_visible(&mut out, ch, exact);
    }
    out
}

fn push_visible(out: &mut String, ch: char, exact: bool) {
    match ch {
        '\n' | '\t' => out.push(ch),
        '\u{061c}'
        | '\u{200b}'
        | '\u{200e}'
        | '\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{feff}'
        | '\u{e0000}'..='\u{e007f}' => {
            let _ = write!(out, "⟦U+{:04X}⟧", ch as u32);
        }
        _ if ch.is_control()
            || (exact
                && matches!(ch, '\u{200c}' | '\u{200d}' | '\u{ad}' | '\u{34f}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0100}'..='\u{e01ef}')) =>
        {
            let _ = write!(out, "⟦U+{:04X}⟧", ch as u32);
        }
        _ => out.push(ch),
    }
}

#[derive(Default)]
struct Reader<'s> {
    source: &'s str,
    shell_line: bool,
    prompt_marker: bool,
    blocks: Vec<MarkdownBlock>,
    current: Option<MarkdownBlock>,
    lists: Vec<Option<u64>>,
    item: Option<(usize, String)>,
    quotes: u8,
    strong: u8,
    emphasis: u8,
    strike: u8,
    parts: usize,
    bytes: usize,
    text_limit: usize,
}

impl Reader<'_> {
    fn finish(&mut self) -> Option<()> {
        if let Some(block) = self.current.take() {
            if self.blocks.len() >= MAX_BLOCKS {
                return None;
            }
            if let Some(last) = self.blocks.last_mut() {
                if last.start >= block.start {
                    return None;
                }
                last.end = last.end.min(block.start);
            }
            self.blocks.push(block);
        }
        Some(())
    }

    fn open(&mut self, kind: MarkdownKind, span: &Range<usize>) -> Option<()> {
        self.finish()?;
        self.new_line();
        let mut block = MarkdownBlock::new(kind, span);
        block.indent = self.lists.len() as u8;
        block.quote_depth = self.quotes;
        // The parser removes reference definitions before the first rendered
        // child. Leave that prefix in the gap for preserve_notes to draw.
        if let Some((start, marker)) = self.item.take()
            && !self.source.get(start..span.start)?.contains("]:")
        {
            block.start = start as u64;
            block.indent = block.indent.saturating_sub(1);
            block.marker = marker;
        }
        self.current = Some(block);
        Some(())
    }

    fn new_line(&mut self) {
        self.shell_line = false;
        self.prompt_marker = false;
    }

    fn part(&mut self) -> Option<()> {
        self.parts += 1;
        (self.parts <= MAX_PARTS).then_some(())
    }

    fn text(
        &mut self,
        text: &str,
        span: &Range<usize>,
        code: bool,
        destination: bool,
    ) -> Option<()> {
        if self.current.is_none() {
            self.open(MarkdownKind::Paragraph, span)?;
        }
        self.part()?;
        let block = self.current.as_mut()?;
        block.end = block.end.max(span.end as u64);
        let code = code || block.kind == MarkdownKind::Code;
        // Emphasis, entities, and links split one command across parser events.
        // The prompt and its following space can arrive in separate events too.
        let trimmed = text.trim_start();
        self.shell_line |= (self.prompt_marker && text.starts_with([' ', '\t']))
            || trimmed
                .strip_prefix(['$', '%'])
                .is_some_and(|s| s.starts_with([' ', '\t']));
        self.prompt_marker = matches!(trimmed, "$" | "%");
        let text = visible(text, code || destination || self.shell_line);
        self.bytes += text.len();
        if self.bytes > self.text_limit {
            return None;
        }
        let runs = match block.cells.last_mut() {
            Some(cell) => &mut cell.runs,
            None => &mut block.runs,
        };
        let run = MarkdownRun {
            text,
            code,
            destination,
            emphasis: self.emphasis > 0,
            strong: self.strong > 0,
            strike: self.strike > 0,
        };
        if let Some(prev) = runs.last_mut()
            && prev.code == run.code
            && prev.destination == run.destination
            && prev.strong == run.strong
            && prev.emphasis == run.emphasis
            && prev.strike == run.strike
        {
            prev.text.push_str(&run.text);
        } else {
            runs.push(run);
        }
        Some(())
    }
}

fn set_checkbox(marker: &mut String, checkbox: &str) {
    if marker == "•" {
        marker.clear();
    } else if !marker.is_empty() {
        marker.push(' ');
    }
    marker.push_str(checkbox);
}

fn parse(source: &str) -> Option<Vec<MarkdownBlock>> {
    // Do not activate extensions that discard or relocate references. In particular,
    // the body stays in reading order and HTML is always displayed literally.
    let options =
        Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let mut reader = Reader {
        source,
        text_limit: (source.len() * 4).clamp(4096, MAX_TEXT),
        ..Default::default()
    };
    let mut depth = 0usize;
    let mut links = Vec::new();
    let mut cell_end = 0;
    for (event, span) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return None;
                }
                match tag {
                    Tag::Paragraph | Tag::HtmlBlock => {
                        reader.open(MarkdownKind::Paragraph, &span)?
                    }
                    Tag::Heading { level, .. } => {
                        reader.open(MarkdownKind::Heading, &span)?;
                        reader.current.as_mut()?.level = level as u8;
                    }
                    Tag::CodeBlock(kind) => {
                        reader.open(MarkdownKind::Code, &span)?;
                        if let CodeBlockKind::Fenced(lang) = kind {
                            reader.current.as_mut()?.info = visible(&lang, true);
                        }
                    }
                    Tag::BlockQuote(_) => {
                        reader.finish()?;
                        reader.quotes += 1;
                    }
                    Tag::List(number) => {
                        if reader.item.is_some() {
                            reader.open(MarkdownKind::Paragraph, &span)?;
                        }
                        reader.finish()?;
                        reader.lists.push(number);
                    }
                    Tag::Item => {
                        reader.finish()?;
                        let marker = match reader.lists.last_mut()? {
                            Some(n) => {
                                let marker = format!("{n}.");
                                *n = n.saturating_add(1);
                                marker
                            }
                            None => "•".to_owned(),
                        };
                        reader.item = Some((span.start, marker));
                    }
                    Tag::Table(columns) => {
                        // A header is repeated per visible row on narrow displays.
                        if columns.len() > 24 {
                            return None;
                        }
                        reader.finish()?;
                    }
                    Tag::TableHead => reader.open(MarkdownKind::TableHeader, &span)?,
                    Tag::TableRow => reader.open(MarkdownKind::TableRow, &span)?,
                    Tag::TableCell => {
                        reader.new_line();
                        cell_end = span.end;
                        reader.part()?;
                        reader.current.as_mut()?.cells.push(MarkdownCell::default());
                    }
                    Tag::Strong => reader.strong += 1,
                    Tag::Emphasis => reader.emphasis += 1,
                    Tag::Strikethrough => reader.strike += 1,
                    Tag::Link {
                        link_type,
                        dest_url,
                        ..
                    }
                    | Tag::Image {
                        link_type,
                        dest_url,
                        ..
                    } => {
                        links.push((link_type, dest_url));
                    }
                    _ => return None,
                }
            }
            Event::End(tag) => {
                depth = depth.checked_sub(1)?;
                if matches!(
                    tag,
                    TagEnd::Strong
                        | TagEnd::Emphasis
                        | TagEnd::Strikethrough
                        | TagEnd::Link
                        | TagEnd::Image
                ) && let Some(block) = reader.current.as_mut()
                {
                    // Tight list items have no enclosing paragraph event.
                    block.end = block.end.max(span.end as u64);
                }
                if matches!(tag, TagEnd::TableHead | TagEnd::TableRow) {
                    // GFM drops fields beyond the header width. Preserve the source
                    // instead of hiding a value or attaching it to the wrong column.
                    let suffix = source.get(cell_end..span.end)?.trim_ascii();
                    if !matches!(suffix, "" | "|") {
                        return None;
                    }
                }
                match tag {
                    TagEnd::Paragraph
                    | TagEnd::Heading(_)
                    | TagEnd::CodeBlock
                    | TagEnd::TableHead
                    | TagEnd::TableRow
                    | TagEnd::HtmlBlock => reader.finish()?,
                    TagEnd::Item => {
                        if reader.item.is_some() {
                            if source.get(span.clone())?.contains("]:") {
                                // A definition by itself produces no text event.
                                reader.item = None;
                            } else {
                                reader.open(MarkdownKind::Paragraph, &span)?;
                            }
                        }
                        reader.finish()?;
                    }
                    TagEnd::BlockQuote(_) => {
                        reader.finish()?;
                        reader.quotes = reader.quotes.checked_sub(1)?;
                    }
                    TagEnd::List(_) => {
                        reader.finish()?;
                        reader.lists.pop()?;
                    }
                    TagEnd::Strong => reader.strong = reader.strong.checked_sub(1)?,
                    TagEnd::Emphasis => reader.emphasis = reader.emphasis.checked_sub(1)?,
                    TagEnd::Strikethrough => reader.strike = reader.strike.checked_sub(1)?,
                    TagEnd::Link | TagEnd::Image => {
                        let (kind, url) = links.pop()?;
                        if !matches!(kind, LinkType::Autolink | LinkType::Email) {
                            reader.text(&format!(" ({url})"), &span, false, true)?;
                        }
                    }
                    TagEnd::Table => {
                        reader.blocks.last_mut()?.end = span.end as u64;
                    }
                    TagEnd::TableCell => {}
                    _ => return None,
                }
            }
            Event::Text(text) => {
                let destination = links
                    .last()
                    .is_some_and(|(kind, _)| matches!(kind, LinkType::Autolink | LinkType::Email));
                reader.text(&text, &span, false, destination)?;
            }
            Event::Html(text) | Event::InlineHtml(text) | Event::Code(text) => {
                reader.text(&text, &span, true, false)?
            }
            Event::SoftBreak | Event::HardBreak => {
                reader.text(
                    if matches!(event, Event::SoftBreak) && !reader.shell_line {
                        " "
                    } else {
                        "\n"
                    },
                    &span,
                    false,
                    false,
                )?;
                reader.new_line();
            }
            Event::Rule => {
                reader.open(MarkdownKind::Rule, &span)?;
                reader.finish()?;
            }
            Event::TaskListMarker(done) => {
                let marker = if done { "☑" } else { "☐" };
                if let Some((_, pending)) = reader.item.as_mut() {
                    set_checkbox(pending, marker);
                } else {
                    set_checkbox(&mut reader.current.as_mut()?.marker, marker);
                }
            }
            _ => return None,
        }
    }
    reader.finish()?;
    Some(reader.blocks)
}

#[cfg(test)]
mod tests;
