// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Retain a line index for the current terminal width so idle paints visit only visible rows.
use ratatui::text::Line;
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use vapor_proto::ThreadPostNode;

use crate::document::{Document, row_starts};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Role {
    Title,
    Author,
    Body,
}

#[derive(Clone, Debug)]
struct Part {
    role: Role,
    source: String,
    panel: Option<String>,
    reading: Option<Document>,
}

impl Part {
    fn text(&self, source: bool, width: usize) -> &str {
        if source {
            &self.source
        } else if let Some(reading) = &self.reading {
            reading.for_width(width).text()
        } else {
            self.panel.as_deref().unwrap_or(&self.source)
        }
    }
}

#[derive(Clone, Debug)]
struct PartRows {
    /// Total through this part. Allows direct lookup of a deep scroll position.
    end: usize,
    starts: Vec<usize>,
}

#[derive(Clone, Debug)]
struct Layout {
    width: u16,
    source: bool,
    parts: Vec<PartRows>,
}

#[derive(Clone, Debug)]
pub(crate) struct ThreadView {
    // A full-screen reader shares the immutable post bodies and row index,
    // but keeps its own scroll position when it reflows.
    parts: Arc<[Part]>,
    pub(crate) has_panels: bool,
    has_markdown: bool,
    pub(crate) workflow_links: Vec<String>,
    pub(crate) images: Arc<[vapor_app_core::markdown::ForumImage]>,
    pub(crate) source: bool,
    pub(crate) offset: Cell<usize>,
    last: Cell<usize>,
    layout: RefCell<Option<Arc<Layout>>>,
}

impl ThreadView {
    pub(crate) fn has_reading(&self) -> bool {
        self.has_panels || self.has_markdown
    }

    pub(crate) fn new(
        title: &str,
        posts: &[ThreadPostNode],
        partial_first: bool,
        partial_last: bool,
    ) -> Self {
        let mut parts = vec![Part {
            role: Role::Title,
            source: crate::forum_panel::clean(title, false),
            panel: None,
            reading: None,
        }];
        let mut remaining_bytes: usize = 256 * 1024;
        let mut prose_bytes: usize = 256 * 1024;
        let mut remaining_panels = 32;
        let mut link_bytes = 256 * 1024;
        let mut workflow_links = Vec::new();
        let mut images = Vec::new();
        for (index, post) in posts.iter().enumerate() {
            // A fragment can look like a complete card or Workflow link by accident.
            let partial =
                (partial_first && index == 0) || (partial_last && index + 1 == posts.len());
            if !partial && workflow_links.len() < 8 && post.body.len() <= link_bytes {
                link_bytes -= post.body.len();
                for link in vapor_app_core::workflow_preview::links(&post.body) {
                    if !workflow_links.contains(&link) {
                        workflow_links.push(link);
                    }
                    if workflow_links.len() == 8 {
                        break;
                    }
                }
            }
            parts.push(Part {
                role: Role::Author,
                source: crate::forum_panel::clean(&post.author, false),
                panel: None,
                reading: None,
            });
            let mut panel = None;
            if !partial
                && remaining_panels > 0
                && post.body.len() <= crate::forum_panel::MAX_POST_BYTES
                && post.body.starts_with("```vapor-view-v1")
            {
                if post.body.len() <= remaining_bytes {
                    remaining_bytes -= post.body.len();
                    panel = crate::forum_panel::read(&post.body);
                    remaining_panels -= usize::from(panel.is_some());
                } else {
                    remaining_bytes = 0;
                }
            }
            // The native card profile can reject a fence. Preserve that post as
            // source, including malformed, over-budget, and partial envelopes.
            // spec[impl forum.view.documents]
            // Marking invisible characters can expand the displayed bytes.
            // Beyond the page budget retain literal text with controls neutralized.
            let within_budget = post.body.len() <= prose_bytes;
            let source = if within_budget {
                prose_bytes -= post.body.len();
                crate::document::source_text(&post.body)
            } else {
                crate::forum_panel::clean(&post.body, true)
            };
            let reading = if !partial && within_budget && !post.body.contains("```vapor-view-v1") {
                let doc = Document::forum(&post.body, &mut images);
                doc.changes(&source).then_some(doc)
            } else {
                None
            };
            parts.push(Part {
                role: Role::Body,
                source,
                panel,
                reading,
            });
        }
        Self {
            has_markdown: parts.iter().any(|p| p.reading.is_some()),
            parts: parts.into(),
            has_panels: remaining_panels < 32,
            workflow_links,
            images: images.into(),
            source: false,
            offset: Cell::new(0),
            last: Cell::new(0),
            layout: RefCell::new(None),
        }
    }

    /// An anchored search opens with the matching post first. Resolve the
    /// match in rendered text, so Markdown markers don't shift row numbers.
    pub(crate) fn seek_first_post(&self, width: u16, query: &str) {
        if width == 0 || self.parts.len() < 3 {
            return;
        }
        let _ = self.visible(width, 1);
        let layout = self.layout.borrow();
        let rows = &layout.as_ref().unwrap().parts;
        let text = self.parts[2].text(self.source, usize::from(width));
        let lower = text.to_lowercase();
        let needle = query.to_lowercase();
        let Some(at) = lower
            .find(&needle)
            .or_else(|| needle.split_whitespace().find_map(|s| lower.find(s)))
        else {
            return;
        };
        let mut folded = 0;
        for (i, c) in text.char_indices() {
            folded += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            if folded > at {
                let line = rows[2]
                    .starts
                    .partition_point(|&start| start <= i)
                    .saturating_sub(1);
                if line > 0 {
                    self.offset.set(rows[1].end + line);
                }
                break;
            }
        }
    }

    pub(crate) fn rows(&self) -> usize {
        self.layout
            .borrow()
            .as_ref()
            .and_then(|layout| layout.parts.last())
            .map_or(0, |p| p.end)
    }

    // spec[impl ui.terminal.reflow]
    pub(crate) fn visible(&self, width: u16, height: u16) -> Vec<(Role, Line<'_>)> {
        if width == 0 || height == 0 {
            return Vec::new();
        }
        let mut cached = self.layout.borrow_mut();
        let mut offset = self.offset.get();
        let at_end = offset > 0 && offset == self.last.get();
        if !cached
            .as_ref()
            .is_some_and(|l| l.width == width && l.source == self.source)
        {
            let mut end = 0;
            let parts: Vec<_> = self
                .parts
                .iter()
                .map(|part| {
                    let starts = row_starts(
                        part.text(self.source, usize::from(width)),
                        usize::from(width),
                    );
                    end += starts.len();
                    PartRows { end, starts }
                })
                .collect();
            // Preserve the byte at the top of this post through a width change.
            if let Some(old) = cached.as_ref().filter(|old| old.source == self.source) {
                let index = old.parts.partition_point(|part| part.end <= offset);
                if let Some(part) = old.parts.get(index) {
                    let byte = part.starts[offset - (part.end - part.starts.len())];
                    let next = &parts[index];
                    offset = next.end - next.starts.len()
                        + next
                            .starts
                            .partition_point(|n| *n <= byte)
                            .saturating_sub(1);
                }
            }
            *cached = Some(Arc::new(Layout {
                width,
                source: self.source,
                parts,
            }));
        }
        let rows = &cached.as_ref().expect("layout initialized").parts;
        let height = usize::from(height);
        let total = rows.last().map_or(0, |p| p.end);
        self.last.set(total.saturating_sub(height));
        let first = if at_end {
            self.last.get()
        } else {
            offset.min(self.last.get())
        };
        self.offset.set(first);
        let part_index = rows.partition_point(|p| p.end <= first);
        let mut output = Vec::with_capacity(height.min(total));
        for (part, index) in self.parts[part_index..].iter().zip(&rows[part_index..]) {
            let text = part.text(self.source, usize::from(width));
            let start_row = first.saturating_sub(index.end - index.starts.len());
            for row in start_row..index.starts.len() {
                let line = match &part.reading {
                    Some(doc) if !self.source => {
                        doc.for_width(usize::from(width)).row(&index.starts, row)
                    }
                    _ => {
                        let end = index.starts.get(row + 1).copied().unwrap_or(text.len());
                        let slice = &text[index.starts[row]..end];
                        Line::raw(slice.strip_suffix('\n').unwrap_or(slice))
                    }
                };
                output.push((part.role, line));
                if output.len() == height {
                    return output;
                }
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_segmentation::UnicodeSegmentation;

    fn post(body: &str) -> ThreadPostNode {
        ThreadPostNode {
            id: "note".into(),
            body: body.into(),
            author: "Agent".into(),
            created_at_secs: 1,
            badge: None,
        }
    }

    // spec[verify markdown.source.utf8]
    #[test]
    fn wrapping_and_styling_share_combining_and_emoji_boundaries() {
        let thread = ThreadView::new(
            "Title",
            &[post("**e**\u{301} and `👩`\u{200d}🚀")],
            false,
            false,
        );
        let body = thread.parts.last().unwrap().text(false, 14);
        assert_eq!(body, "e\u{301} and 👩‍🚀");
        for width in 1..=14 {
            let mut offset = 0;
            for (role, line) in thread.visible(width, 32) {
                if !matches!(role, Role::Body) {
                    continue;
                }
                for span in line.spans {
                    assert!(body.grapheme_indices(true).any(|(i, _)| i == offset));
                    assert!(body[offset..].starts_with(span.content.as_ref()));
                    offset += span.content.len();
                }
            }
            assert_eq!(offset, body.len());
        }
    }

    // spec[verify markdown.budget.degrade]
    #[test]
    fn literal_chunks_rejoin_without_inventing_line_breaks() {
        let body = format!("# {}終", "é".repeat(66_000));
        let view = ThreadView::new("Title", &[post(&body)], false, false);
        assert_eq!(view.parts.last().unwrap().text(false, 28), body);
        view.offset.set(usize::MAX);
        assert!(view.visible(28, 1)[0].1.to_string().ends_with('終'));
    }

    // spec[verify markdown.table.narrow]
    #[test]
    fn tables_align_terminal_cells_then_keep_labels_with_values_on_resize() {
        let table = "| Project | Result |\n| --- | --- |\n| Café | Passed |\n| 東 | Tested |\n";
        let view = ThreadView::new("Title", &[post(table)], false, false);
        let body = |width| {
            view.visible(width, 20)
                .into_iter()
                .filter(|(role, _)| matches!(role, Role::Body))
                .map(|(_, line)| line.to_string())
                .collect::<Vec<_>>()
        };
        let wide = body(50);
        assert_eq!(
            wide,
            ["Project │ Result", "Café    │ Passed", "東      │ Tested"]
        );
        let narrow = body(14);
        for line in [
            "Project  Café",
            "Result  Passed",
            "Project  東",
            "Result  Tested",
        ] {
            assert!(narrow.iter().any(|s| s == line), "{line} in {narrow:?}");
        }
        assert_eq!(body(50), wide);
    }

    // spec[verify forum.view.documents]
    #[test]
    fn neither_edge_of_a_partial_post_enters_the_reader() {
        let body = "**Partial**";
        let view = ThreadView::new(
            "Title",
            &[post(body), post("## Middle"), post(body)],
            true,
            true,
        );
        let rows: Vec<_> = view
            .visible(40, 10)
            .into_iter()
            .filter(|(role, _)| matches!(role, Role::Body))
            .map(|(_, line)| line.to_string())
            .collect();
        assert_eq!(rows, [body, "Middle", body]);
        assert!(!view.has_panels && view.has_reading());
    }

    // spec[verify forum.page.rich]
    #[test]
    fn image_choices_exclude_partial_posts_and_stop_after_eight_descriptions() {
        const IMAGE: &str = r#"```vapor-image
{"file":"f_g2qcmbzc248wrna0vt0x58xjnn","sha256":"cc4a48b076ba0975fefccf6f824c712201767eb6051fa38a7bf4f0b794ac0b93","mime":"image/png","bytes":69,"alt":"Marker"}
```"#;
        for (start, end) in [(true, false), (false, true), (true, true)] {
            let view = ThreadView::new("Title", &[post(IMAGE)], start, end);
            assert!(view.images.is_empty());
        }
        let posts: Vec<_> = (1..=9)
            .map(|i| post(&IMAGE.replace("Marker", &format!("Marker {i}"))))
            .collect();
        let view = ThreadView::new("Title", &posts, false, false);
        assert_eq!(view.images.len(), 8);
        assert_eq!(view.images[7].alt, "Marker 8");
        let ninth = view.parts.last().unwrap();
        assert!(
            ninth
                .text(false, 100)
                .contains("Description only · Marker 9")
        );
        assert!(ninth.text(true, 100).contains("vapor-image"));
    }

    #[test]
    fn wraps_without_splitting_graphemes_and_retains_all_spaces_and_empty_lines() {
        let text = "a 👩‍🚀 e\u{301}\n\n";
        let starts = row_starts(text, 3);
        let rows: Vec<_> = starts
            .iter()
            .enumerate()
            .map(|(i, s)| &text[*s..starts.get(i + 1).copied().unwrap_or(text.len())])
            .collect();
        assert_eq!(rows, ["a ", "👩‍🚀 ", "e\u{301}\n", "\n", ""]);
        assert_eq!(row_starts("界x", 1), [0, 3]);
    }

    #[test]
    fn scrolling_and_height_changes_reuse_the_same_wrap_index() {
        let thread = ThreadView::new("A long title for a narrow window", &[], false, false);
        let top = thread.visible(6, 2);
        let address = || {
            thread.layout.borrow().as_ref().unwrap().parts[0]
                .starts
                .as_ptr()
        };
        let first = address();
        thread.offset.set(usize::MAX);
        let bottom = thread.visible(6, 1);
        assert_ne!(top[0].1, bottom[0].1);
        assert_eq!(bottom[0].1.to_string(), "window");
        assert_eq!(first, address());
        assert_eq!(
            thread.visible(72, 1)[0].1.to_string(),
            "A long title for a narrow window"
        );
    }
}
