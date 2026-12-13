// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Retain a line index for the current terminal width so idle paints visit only visible rows.
use std::cell::{Cell, RefCell};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use vapor_proto::ThreadPostNode;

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
}

impl Part {
    fn text(&self, source: bool) -> &str {
        if source {
            &self.source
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
    parts: Vec<Part>,
    pub(crate) has_panels: bool,
    pub(crate) workflow_links: Vec<String>,
    pub(crate) source: bool,
    pub(crate) offset: Cell<usize>,
    layout: RefCell<Option<Layout>>,
}

impl ThreadView {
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
        }];
        let mut remaining_bytes: usize = 256 * 1024;
        let mut remaining_panels = 32;
        let mut link_bytes = 256 * 1024;
        let mut workflow_links = Vec::new();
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
            parts.push(Part {
                role: Role::Body,
                source: crate::forum_panel::clean(&post.body, true),
                panel,
            });
        }
        Self {
            parts,
            has_panels: remaining_panels < 32,
            workflow_links,
            source: false,
            offset: Cell::new(0),
            layout: RefCell::new(None),
        }
    }

    pub(crate) fn visible(&self, width: u16, height: u16) -> Vec<(Role, &str)> {
        if width == 0 || height == 0 {
            return Vec::new();
        }
        let mut cached = self.layout.borrow_mut();
        if !cached
            .as_ref()
            .is_some_and(|l| l.width == width && l.source == self.source)
        {
            let mut end = 0;
            let parts = self
                .parts
                .iter()
                .map(|part| {
                    let starts = row_starts(part.text(self.source), usize::from(width));
                    end += starts.len();
                    PartRows { end, starts }
                })
                .collect();
            *cached = Some(Layout {
                width,
                source: self.source,
                parts,
            });
        }
        let rows = &cached.as_ref().expect("layout initialized").parts;
        let height = usize::from(height);
        let total = rows.last().map_or(0, |p| p.end);
        let first = self.offset.get().min(total.saturating_sub(height));
        self.offset.set(first);
        let part_index = rows.partition_point(|p| p.end <= first);
        let mut output = Vec::with_capacity(height.min(total));
        for (part, index) in self.parts[part_index..].iter().zip(&rows[part_index..]) {
            let text = part.text(self.source);
            let start_row = first.saturating_sub(index.end - index.starts.len());
            for row in start_row..index.starts.len() {
                let end = index.starts.get(row + 1).copied().unwrap_or(text.len());
                let slice = &text[index.starts[row]..end];
                output.push((part.role, slice.strip_suffix('\n').unwrap_or(slice)));
                if output.len() == height {
                    return output;
                }
            }
        }
        output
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
mod tests {
    use super::*;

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
        assert_eq!(bottom[0].1, "window");
        assert_eq!(first, address());
        assert_eq!(
            thread.visible(72, 1)[0].1,
            "A long title for a narrow window"
        );
    }
}
