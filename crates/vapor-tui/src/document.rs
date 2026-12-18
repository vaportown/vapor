// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Shared Markdown, laid out for terminal cells. Keep styling separate from
//! the displayed bytes so a scroll can borrow just the visible row slices.

pub(crate) mod flow;
mod sketch;

use std::{
    cell::{Cell, Ref, RefCell},
    ops::Range,
    sync::Arc,
};

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use vapor_app_core::markdown::{
    ForumImage, MarkdownBlock, MarkdownCell, MarkdownKind, MarkdownRun, markdown_document,
    markdown_source,
};
use vapor_proto::{missions::Mission, surface};

use crate::ui::color;

/// Terminal spans cannot send literal tabs or terminal control sequences.
// spec[impl markdown.text.invisible-shown]
pub(crate) fn source_text(source: &str) -> String {
    let text = markdown_source(source);
    if text.contains('\t') {
        text.replace('\t', "    ")
    } else {
        text
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Document {
    text: String,
    /// Exclusive byte ends, rounded to the end of a grapheme at a style change.
    styles: Vec<(usize, Style)>,
    narrow: Option<(usize, Box<Document>)>,
}

impl Document {
    // spec[impl markdown.rich.shared]
    // spec[impl markdown.text.control]
    pub(crate) fn read(source: &str) -> Self {
        Self::render_document(source, &markdown_document(source))
    }

    // spec[impl forum.page.rich]
    pub(crate) fn forum(source: &str, images: &mut Vec<ForumImage>) -> Self {
        let mut blocks = markdown_document(source);
        for block in &mut blocks {
            if let Some(image) = ForumImage::from_block(source, block) {
                let label = if images.len() < 8 {
                    images.push(image.clone());
                    format!("Image {} · ", images.len())
                } else {
                    "Image · Description only · ".into()
                };
                block.kind = MarkdownKind::Paragraph;
                block.runs = vec![
                    MarkdownRun {
                        text: label,
                        strong: true,
                        ..Default::default()
                    },
                    MarkdownRun {
                        text: image.alt,
                        ..Default::default()
                    },
                ];
            }
        }
        Self::with_citations(source, blocks)
    }

    /// Keep the original address in the source and the reader's target.
    /// The rendered reply can use the same app and page labels as Forum.
    pub(crate) fn reply(source: &str) -> Self {
        Self::with_citations(source, markdown_document(source))
    }

    fn with_citations(source: &str, mut blocks: Vec<MarkdownBlock>) -> Self {
        for run in blocks.iter_mut().flat_map(|block| {
            block
                .runs
                .iter_mut()
                .chain(block.cells.iter_mut().flat_map(|cell| &mut cell.runs))
        }) {
            if run.destination
                && !run.code
                && let Some(url) = run
                    .text
                    .strip_prefix(" (")
                    .and_then(|s| s.strip_suffix(')'))
                && let Some(label) = vapor_library::references::citation_label(url)
            {
                run.text = format!(" ({label})");
            }
        }
        Self::render_document(source, &blocks)
    }

    fn render_document(source: &str, blocks: &[MarkdownBlock]) -> Self {
        let allowance = source.len().saturating_mul(8).min(64 * 1024);
        let (mut doc, width) = Self::render(source, blocks, allowance, false);
        if width > 0 {
            let (narrow, _) = Self::render(source, blocks, allowance, true);
            doc.narrow = Some((width, Box::new(narrow)));
        }
        doc
    }

    pub(crate) fn for_width(&self, width: usize) -> &Document {
        match &self.narrow {
            Some((minimum, narrow)) if width < *minimum => narrow,
            _ => self,
        }
    }

    fn render(
        source: &str,
        mut blocks: &[MarkdownBlock],
        mut allowance: usize,
        stacked: bool,
    ) -> (Self, usize) {
        let mut doc = Self::default();
        let mut width = 0;
        let mut previous_literal = None;
        while let Some((block, rest)) = blocks.split_first() {
            let literal = block.kind == MarkdownKind::Literal;
            let continued = literal && previous_literal == Some(block.start);
            if !continued && !doc.text.is_empty() && !doc.text.ends_with('\n') {
                doc.push("\n", Style::default());
            }
            if let Some(columns) = sketch::draw(&mut doc, block, source, stacked, &mut allowance) {
                width = width.max(columns);
                blocks = rest;
            } else if block.kind == MarkdownKind::TableHeader {
                let rows = 1 + rest
                    .iter()
                    .take_while(|b| b.kind == MarkdownKind::TableRow)
                    .count();
                width = width.max(doc.table(&blocks[..rows], &mut allowance, stacked));
                blocks = &blocks[rows..];
            } else {
                if !stacked
                    && let Some(columns) = flow::draw(&mut doc, block, source, &mut allowance)
                {
                    width = width.max(columns);
                }
                doc.block(block);
                blocks = rest;
            }
            previous_literal = literal.then_some(block.end);
        }
        if doc.styles.len() > 1 && !doc.text.is_ascii() {
            // A style delimiter may separate a letter and its combining marks.
            // Ratatui paints spans separately, so keep the entire cluster together.
            let mut boundaries = doc.text.grapheme_indices(true).map(|(i, _)| i).peekable();
            for (end, _) in &mut doc.styles {
                while boundaries.peek().is_some_and(|b| *b < *end) {
                    boundaries.next();
                }
                *end = boundaries.peek().copied().unwrap_or(doc.text.len());
            }
        }
        (doc, width)
    }

    pub(crate) fn changes(&self, source: &str) -> bool {
        self.text != source || self.styles.iter().any(|(_, s)| *s != Style::default())
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn push(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        // The core marks control characters except for line breaks and tabs.
        if text.contains('\t') {
            self.text.push_str(&text.replace('\t', "    "));
        } else {
            self.text.push_str(text);
        }
        let end = self.text.len();
        if let Some(last) = self.styles.last_mut()
            && last.1 == style
        {
            last.0 = end;
        } else {
            self.styles.push((end, style));
        }
    }

    fn prefix(&mut self, block: &MarkdownBlock) {
        let muted = Style::default().fg(color(surface::MUTED));
        let accent = Style::default().fg(color(surface::ACCENT));
        for _ in 0..block.quote_depth.min(4) {
            self.push("│ ", muted);
        }
        for _ in 0..block.indent.min(6) {
            self.push("  ", muted);
        }
        if !block.marker.is_empty() {
            self.push(&block.marker, accent);
            self.push(" ", accent);
        }
    }

    fn block(&mut self, block: &MarkdownBlock) {
        let muted = Style::default().fg(color(surface::MUTED));
        self.prefix(block);
        match block.kind {
            MarkdownKind::Rule => self.push("────", muted),
            MarkdownKind::Code => {
                if !block.info.is_empty() {
                    self.push(&block.info, muted);
                    self.push("\n", muted);
                }
                self.runs(&block.runs, false);
            }
            _ => self.runs(&block.runs, block.kind == MarkdownKind::Heading),
        }
    }

    // spec[impl markdown.table.narrow]
    fn table(&mut self, rows: &[MarkdownBlock], allowance: &mut usize, stacked: bool) -> usize {
        fn cells(cell: &MarkdownCell) -> usize {
            let text: String = cell.runs.iter().map(|r| r.text.as_str()).collect();
            if text.contains('\t') {
                text.replace('\t', "    ").width()
            } else {
                text.width()
            }
        }
        let header = &rows[0];
        let mut widths = Vec::<usize>::new();
        for row in rows {
            widths.resize(widths.len().max(row.cells.len()), 0);
            for (width, cell) in widths.iter_mut().zip(&row.cells) {
                *width = (*width).max(cells(cell));
            }
        }
        // A single long cell must not multiply padding or labels across every row.
        let width = widths.iter().sum::<usize>() + 3 * widths.len().saturating_sub(1);
        let labels: usize = header
            .cells
            .iter()
            .flat_map(|c| &c.runs)
            .map(|r| r.text.len() + 16)
            .sum();
        let cost = width.max(labels).saturating_mul(rows.len());
        let expand = cost <= *allowance;
        if expand {
            *allowance -= cost;
        }
        let repeat = stacked && expand && rows.len() > 1;
        let muted = Style::default().fg(color(surface::MUTED));
        for (index, row) in rows.iter().skip(usize::from(repeat)).enumerate() {
            if index > 0 {
                self.push(if stacked { "\n\n" } else { "\n" }, muted);
            }
            self.prefix(if index == 0 { header } else { row });
            for (i, cell) in row.cells.iter().enumerate() {
                if i > 0 {
                    self.push(if stacked { "\n" } else { " │ " }, muted);
                }
                if repeat && let Some(label) = header.cells.get(i) {
                    self.runs(&label.runs, true);
                    self.push("  ", muted);
                } else if stacked && !expand {
                    self.push(&format!("{}  ", i + 1), muted);
                }
                self.runs(&cell.runs, row.kind == MarkdownKind::TableHeader);
                if !stacked && expand && i + 1 < row.cells.len() {
                    self.push(&" ".repeat(widths[i] - cells(cell)), muted);
                }
            }
        }
        width
            + 2 * usize::from(header.indent.min(6) + header.quote_depth.min(4))
            + header.marker.width()
            + usize::from(!header.marker.is_empty())
    }

    // Destinations are ordinary text. Only the separate Workflow picker takes an action.
    // spec[impl markdown.remote.no-fetch]
    fn runs(&mut self, runs: &[MarkdownRun], heading: bool) {
        for run in runs {
            let mut style = Style::default();
            if heading || run.strong {
                style = style.add_modifier(Modifier::BOLD);
            }
            if run.emphasis {
                style = style.add_modifier(Modifier::ITALIC);
            }
            if run.strike {
                style = style.add_modifier(Modifier::CROSSED_OUT);
            }
            if run.code {
                style = style.bg(color(surface::SELECTION));
            }
            if run.destination {
                style = style.fg(color(surface::MUTED));
            }
            self.push(&run.text, style);
        }
    }

    fn line(&self, range: Range<usize>) -> Line<'_> {
        let mut start = range.start;
        let first = self.styles.partition_point(|(end, _)| *end <= start);
        let mut line = Line::default();
        for &(end, style) in &self.styles[first..] {
            if start >= range.end {
                break;
            }
            let stop = end.min(range.end);
            if stop > start {
                line.push_span(Span::styled(&self.text[start..stop], style));
                start = stop;
            }
        }
        line
    }

    pub(crate) fn row(&self, starts: &[usize], row: usize) -> Line<'_> {
        let start = starts[row];
        let end = starts.get(row + 1).copied().unwrap_or(self.text.len());
        let slice = &self.text[start..end];
        let visible = slice.strip_suffix('\n').unwrap_or(slice);
        self.line(start..start + visible.len())
    }
}

/// Every offset is a UTF-8 grapheme boundary. Preserve whitespace and prefer word breaks.
pub(crate) fn row_starts(text: &str, width: usize) -> Vec<usize> {
    let mut starts = vec![0];
    let mut base = 0;
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        if body.len() > width || !body.is_ascii() {
            let mut row_width = 0;
            let mut last_break = None;
            for (i, grapheme) in body.grapheme_indices(true) {
                let cells = grapheme.width();
                if row_width > 0 && row_width + cells > width {
                    if let Some((after_space, used)) = last_break.take() {
                        starts.push(base + after_space);
                        row_width -= used;
                    }
                    if row_width > 0 && row_width + cells > width {
                        starts.push(base + i);
                        row_width = 0;
                    }
                }
                row_width += cells;
                if grapheme.chars().all(char::is_whitespace) {
                    last_break = Some((i + grapheme.len(), row_width));
                }
            }
        }
        base += line.len();
        if line.ends_with('\n') {
            starts.push(base);
        }
    }
    starts
}

#[cfg(test)]
thread_local! {
    static WORKFLOW_SCANS: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn mission_links(mission: &Mission) -> Vec<String> {
    let body = &mission.brief.instructions;
    if !body.contains("://") {
        return Vec::new();
    }
    #[cfg(test)]
    WORKFLOW_SCANS.set(WORKFLOW_SCANS.get() + 1);
    vapor_app_core::workflow_preview::links(body)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MissionRows {
    width: usize,
    pub(crate) brief: Vec<usize>,
    pub(crate) latest: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MissionReading {
    selected: RefCell<Option<Arc<MissionPage>>>,
    links: RefCell<crate::app::panel::Citations>,
    rows: RefCell<MissionRows>,
    pub(crate) source: Cell<bool>,
    pub(crate) expanded: Cell<bool>,
}

#[derive(Debug)]
pub(crate) struct MissionPage {
    host: String,
    id: String,
    instructions: String,
    result: Option<String>,
    summary: Option<String>,
    source: bool,
    workflow_hint: bool,
    pub(crate) brief: Document,
    pub(crate) latest: Option<Document>,
    pub(crate) excerpt: Option<String>,
}

// The host supplies last_result verbatim. Keep this literal preview distinct
// from generated summaries, including a question even if it comes after a log.
fn mission_excerpt(doc: &Document) -> Option<String> {
    let text = doc.text().trim();
    if text.len() <= 180 && text.lines().count() <= 3 {
        return None;
    }
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next()?;
    let mut excerpt: String = first.graphemes(true).take(96).collect();
    let rest = &text[excerpt.len()..];
    if !rest.is_empty() {
        excerpt.push('…');
    }
    // A checkpoint can be one long paragraph. Keep the latest question
    // even if the agent added a closing sentence on that same line.
    if let Some((i, mark)) = rest.rmatch_indices(['?', '？', '؟']).next() {
        let through_question = &rest[..i + mark.len()];
        let line = through_question.lines().next_back()?.trim();
        let question = line[..line.len() - mark.len()]
            .rmatch_indices(['.', '!', '?', '。', '！', '？', '؟'])
            .find_map(|(pos, sep)| {
                let rest = &line[pos + sep.len()..];
                let suffix = rest.trim_start();
                ((!sep.is_ascii() || rest != suffix) && suffix.len() > mark.len()).then_some(suffix)
            })
            .unwrap_or(line);
        let start = question
            .grapheme_indices(true)
            .rev()
            .nth(95)
            .map_or(0, |(i, _)| i);
        excerpt.push('\n');
        if start > 0 {
            excerpt.push('…');
        }
        excerpt.push_str(&question[start..]);
    }
    Some(excerpt)
}

impl MissionReading {
    pub(crate) fn toggle_result(&self, mission: &Mission) -> bool {
        let matches = self.selected.borrow().as_ref().is_some_and(|page| {
            page.host == mission.host
                && page.id == mission.id
                && page.result == mission.last_result
                && page.summary == mission.last_summary
                && page.excerpt.is_some()
        });
        if matches {
            self.expanded.set(!self.expanded.get());
        }
        matches
    }

    pub(crate) fn links(&self, mission: &Mission) -> Option<Ref<'_, crate::app::panel::Citations>> {
        let selected = self.selected.borrow();
        let page = selected.as_ref()?;
        (page.id == mission.id && page.host == mission.host && page.result == mission.last_result)
            .then(|| self.links.borrow())
    }

    pub(crate) fn clear(&self) {
        self.selected.take();
        self.links.take();
        self.rows.take();
        self.source.set(false);
        self.expanded.set(false);
    }

    // Show the hint for the displayed brief. Pressing W reads the current
    // links again in case a refresh withdrew one after this frame.
    pub(crate) fn shows_workflows(&self, mission: &Mission) -> bool {
        self.selected.borrow().as_ref().is_some_and(|page| {
            page.workflow_hint
                && page.host == mission.host
                && page.id == mission.id
                && page.instructions == mission.brief.instructions
        })
    }

    // Keep one index per selected body and width. A fuel update or a scroll
    // changes the viewport without measuring earlier paragraphs again.
    pub(crate) fn layout(
        &self,
        mission: &Mission,
        width: u16,
    ) -> (Arc<MissionPage>, Ref<'_, MissionRows>) {
        let page = self.page(mission);
        let width = usize::from(width.max(1));
        let show_result = self.expanded.get() || page.excerpt.is_none();
        let rows = self.rows.borrow();
        let reindex =
            rows.width != width || (show_result && page.latest.is_some() && rows.latest.is_empty());
        drop(rows);
        if reindex {
            let wrap = |doc: &Document| {
                let text = doc.for_width(width).text();
                row_starts(text.strip_suffix('\n').unwrap_or(text), width)
            };
            self.rows.replace(MissionRows {
                width,
                brief: wrap(&page.brief),
                latest: page
                    .latest
                    .as_ref()
                    .filter(|_| show_result)
                    .map(wrap)
                    .unwrap_or_default(),
            });
        }
        (page, self.rows.borrow())
    }

    fn page(&self, mission: &Mission) -> Arc<MissionPage> {
        // Read addresses only from the permitted original. A summary or a
        // fuel update must not add links or reset the selected citation.
        if self.links(mission).is_none() {
            self.links.replace(crate::app::panel::Citations::result(
                mission.last_result.as_deref(),
            ));
        }
        let mut selected = self.selected.borrow_mut();
        // A refresh may correct a result or redact text without changing the revision.
        if let Some(page) = selected.as_ref() {
            if page.host != mission.host
                || page.id != mission.id
                || page.result != mission.last_result
            {
                self.expanded.set(false);
            }
            if page.host != mission.host || page.id != mission.id {
                self.source.set(false);
            } else if page.source == self.source.get()
                && page.instructions == mission.brief.instructions
                && page.result == mission.last_result
                && page.summary == mission.last_summary
            {
                return Arc::clone(page);
            }
        }
        let source = self.source.get();
        let read = |body: &str| {
            if !source {
                return Document::read(body);
            }
            let text = source_text(body);
            Document {
                styles: vec![(text.len(), Style::default())],
                text,
                narrow: None,
            }
        };
        let latest = mission.last_result.as_deref().map(read);
        // spec[impl summary.mission.replies]
        // A preview can change while someone is reading the same original.
        let excerpt = latest.as_ref().and_then(|doc| {
            mission
                .result_summary()
                .map(source_text)
                .or_else(|| mission_excerpt(doc))
        });
        let page = Arc::new(MissionPage {
            host: mission.host.clone(),
            id: mission.id.clone(),
            instructions: mission.brief.instructions.clone(),
            result: mission.last_result.clone(),
            summary: mission.last_summary.clone(),
            source,
            workflow_hint: !mission_links(mission).is_empty(),
            brief: read(&mission.brief.instructions),
            latest,
            excerpt,
        });
        self.rows.take();
        *selected = Some(Arc::clone(&page));
        page
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GraphicsMode, TuiState};
    use crossterm::event::KeyCode;

    fn open_mission() -> TuiState {
        let mut state = TuiState::new(Default::default(), GraphicsMode::UnicodeTruecolor, "", "");
        state.handle_key(KeyCode::Char('5'));
        state.missions.push(
            serde_json::from_value(serde_json::json!({
                "id":"guide", "host":"desk", "revision":1, "status":"active",
                "brief":{"title":"Guide","project":"Demo","instructions":"# Steps","cwd":"/demo",
                    "work_class":"taste","daily_microfuel":40,"capacity_microfuel":80,
                    "estimate_microfuel":10,"wake":{"kind":"manual"}},
                "balance_microfuel":40, "goals":[], "last_result":"**First**","pending_wake":false
            }))
            .unwrap(),
        );
        state.handle_key(KeyCode::Enter);
        state
    }

    #[test]
    fn forum_shortens_only_local_destinations_without_changing_the_source() {
        let saved = "vapor://library/0123456789abcdef0123456789abcdef#page-2";
        let source =
            format!("[Map]({saved}) [More](https://example.org) [Other](vapor://library/missing)");
        let doc = Document::forum(&source, &mut Vec::new());
        assert!(doc.text().contains("Map (Links · p2)"));
        assert!(doc.text().contains("https://example.org"));
        assert!(doc.text().contains("vapor://library/missing"));
        assert_eq!(source_text(&source), source);
        assert!(Document::read(&source).text().contains(saved));
        let mixed = format!(
            "| Map | Step |\n| --- | --- |\n| [North]({saved}) | [{saved}](https://example.org) |\n\n`{saved}`\n\n{source}"
        );
        let reply = Document::reply(&mixed);
        assert!(
            reply.text().contains("North (Links · p2)"),
            "{}",
            reply.text()
        );
        assert!(reply.text().contains("Map (Links · p2)"));
        assert!(reply.text().contains("vapor://library/missing"));
        assert_eq!(reply.text().matches(saved).count(), 2);
        assert_eq!(reply.text().matches("https://example.org").count(), 2);
    }

    // spec[verify markdown.client.every-form] spec[verify markdown.diagram.inert]
    #[test]
    fn only_a_complete_plain_flow_adds_an_inline_picture_and_keeps_its_code() {
        let edge = "A[Edit] --> B[Publish]";
        let source = format!("Plan\n\n~~~mermaid\nflowchart LR\n{edge}\n~~~\n\nNext");
        for source in [source.clone(), source.replace("~~~", "```")] {
            for source in [source.clone(), source.replace('\n', "\r\n")] {
                let doc = Document::reply(&source);
                let wide = doc.for_width(50).text();
                assert!(wide.contains("│ Edit │──→│ Publish │"), "{wide:?}");
                assert!(wide.contains(edge) && wide.ends_with("Next"));
                let narrow = doc.for_width(16).text();
                assert!(!narrow.contains('→'));
                assert!(narrow.contains(edge) && narrow.ends_with("Next"));
            }
        }
        for source in [
            "```mermaid\nflowchart LR\nA-->B\n",
            "```mermaid\nflowchart LR\nA-->B\nclick A callback\n```",
            "```mermaid\nflowchart LR\nA-->B-->A\n```",
            "```text\nflowchart LR\nA-->B\n```",
            "> ```mermaid\n> flowchart LR\n> A-->B\n> ```",
        ] {
            let doc = Document::reply(source);
            assert!(!doc.text().contains('→'), "{source:?}");
            assert!(doc.text().contains("A-->B"), "{source:?}");
        }
    }

    #[test]
    fn a_checkpoint_question_survives_a_long_single_paragraph() {
        for question in ["Keep version 1.5?", "保存しますか？", "احفظ هذا؟"] {
            let text = format!(
                "Reviewed the change. {} {question} End of report.",
                "Evidence. ".repeat(4096)
            );
            let preview = mission_excerpt(&Document::read(&text)).unwrap();
            assert!(preview.starts_with("Reviewed the change."));
            assert!(preview.ends_with(question));
            assert!(preview.graphemes(true).count() <= 195);
        }
        let text = format!("Keep this change? {}", "Evidence. ".repeat(50));
        assert_eq!(
            mission_excerpt(&Document::read(&text))
                .unwrap()
                .matches("Keep this change?")
                .count(),
            1
        );
    }

    #[test]
    fn workflow_hint_reuses_the_visible_brief_but_the_key_reads_the_current_one() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut state = open_mission();
        let link = vapor_app_core::workflow_preview::catalog()[0]
            .link(1)
            .unwrap();
        state.missions[0].brief.instructions = link;
        let mut terminal = Terminal::new(TestBackend::new(72, 24)).unwrap();
        WORKFLOW_SCANS.set(0);
        for _ in 0..3 {
            terminal.draw(|f| crate::ui::draw_frame(f, &state)).unwrap();
        }
        assert_eq!(WORKFLOW_SCANS.get(), 1);
        state.missions[0].brief.instructions = "See https://example.invalid/".into();
        state.handle_key(KeyCode::Char('W'));
        assert_eq!(WORKFLOW_SCANS.get(), 2);
        assert!(state.workflows.is_none());
    }

    #[test]
    fn dismissing_detail_or_losing_the_selection_releases_the_previous_passes_and_body() {
        let mut state = open_mission();
        state.mission_history.push("Previous pass".into());
        state.handle_key(KeyCode::Esc);
        assert!(state.mission_history.is_empty());
        state.handle_key(KeyCode::Enter);
        state.mission_reading.layout(&state.missions[0], 30);
        state.mission_detail = false;
        state.recheck_mission_workflows();
        assert!(state.mission_reading.selected.borrow().is_none());
        assert!(state.mission_reading.rows.borrow().brief.is_empty());
    }

    #[test]
    fn leaving_detail_resets_mission_scroll_without_moving_another_page() {
        let mut state = open_mission();
        state.page_scroll.set(30);
        state.mission_detail = false;
        state.recheck_mission_workflows();
        assert_eq!(state.page_scroll.get(), 0);
        state.handle_key(KeyCode::Char('4'));
        state.page_scroll.set(7);
        state.recheck_mission_workflows();
        assert_eq!(state.page_scroll.get(), 7);
    }

    #[test]
    fn only_the_selected_mission_retains_a_reading_or_source_mode() {
        let mut state = open_mission();
        let layout = |state: &TuiState, width| {
            let (page, rows) = state.mission_reading.layout(&state.missions[0], width);
            (
                page,
                rows.brief.as_ptr(),
                rows.brief.len(),
                rows.latest.len(),
            )
        };
        let (first, index, _, _) = layout(&state, 5);
        state.missions[0].balance_microfuel -= 10;
        let (updated, same_index, _, _) = layout(&state, 5);
        assert!(Arc::ptr_eq(&first, &updated));
        assert_eq!(index, same_index);
        let (narrow, _, lines, _) = layout(&state, 3);
        assert!(Arc::ptr_eq(&first, &narrow));
        assert_eq!(lines, 2);
        state.missions[0].last_result = None;
        let (redacted, _, _, result_lines) = layout(&state, 5);
        assert!(redacted.latest.is_none());
        assert_eq!(result_lines, 0);
        state.handle_key(KeyCode::Tab);
        let (source, _, lines, _) = layout(&state, 5);
        assert_eq!(source.brief.text(), "# Steps");
        assert_eq!(lines, 2);
        state.missions[0].host = "other".into();
        let (other, _, lines, _) = layout(&state, 5);
        assert_eq!(other.brief.text(), "Steps");
        assert_eq!(lines, 1);
        state.handle_key(KeyCode::Tab);
        state.handle_key(KeyCode::Char('2'));
        assert!(state.mission_reading.selected.borrow().is_none());
        assert!(state.mission_reading.rows.borrow().brief.is_empty());
        assert!(!state.mission_reading.source.get());
    }

    // spec[verify markdown.text.invisible-shown]
    #[test]
    fn raw_source_marks_hidden_controls_and_expands_tabs() {
        assert_eq!(
            source_text("**X**\t\u{1b}\nY\u{200d}Z"),
            "**X**    ⟦U+001B⟧\nY⟦U+200D⟧Z"
        );
    }
}
