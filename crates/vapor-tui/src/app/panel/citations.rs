// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A citation belongs to one complete post on the displayed page. Another
//! page may use the same title or address without inheriting its click.
use super::{App, Control, Key, Rect, TuiState, WidgetId, clean};
use ratatui::Frame;
use std::{cell::Cell, fmt, sync::Arc};
use vapor_library::references::Chip;
use vapor_proto::ThreadPostNode;

#[derive(Clone)]
pub(crate) struct Citation(Arc<Chip>);

impl fmt::Debug for Citation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Citation")
    }
}

impl PartialEq for Citation {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Citation {}

#[derive(Clone, Debug, Default)]
pub(super) struct Citations {
    chips: Vec<Citation>,
    selected: Cell<usize>,
}

impl Citations {
    pub(super) fn new(posts: &[ThreadPostNode], partial_first: bool, partial_last: bool) -> Self {
        let mut result = Self::default();
        let mut remaining = 256 * 1024;
        for (i, post) in posts.iter().enumerate() {
            if (i == 0 && partial_first) || (i + 1 == posts.len() && partial_last) {
                continue;
            }
            if post.body.len() > remaining {
                break;
            }
            remaining -= post.body.len();
            if !post.body.contains("vapor://library/") {
                continue;
            }
            for chip in vapor_library::references::citations(&post.body) {
                if !result.chips.iter().any(|c| c.0.target == chip.target) {
                    result.chips.push(Citation(Arc::new(chip)));
                    if result.chips.len() == 16 {
                        return result;
                    }
                }
            }
        }
        result
    }
}

impl TuiState {
    fn forum_citations(&self) -> Option<&Citations> {
        if !self.can_suspend_panel()
            || self.panel.collapsed
            || self.panel.active()?.app != App::Forum
        {
            return None;
        }
        let forum = &self.panel.forum;
        let thread = forum.find.visible_thread(forum.thread.as_ref())?;
        Some(&thread.citations)
    }

    // spec[impl library.reader.open]
    pub(super) fn follow_citation(&mut self, key: Key, clicked: Option<&Citation>) {
        let Some(links) = self.forum_citations() else {
            return;
        };
        let index = links.selected.get();
        let Some(chip) = links.chips.get(index) else {
            return;
        };
        if clicked.is_some_and(|old| old != chip)
            || !self
                .frame
                .borrow()
                .contains(&WidgetId::Panel(Control::Citation(key, chip.clone())))
        {
            return;
        }
        if key == Key::F(7) {
            links.selected.set((index + 1) % links.chips.len());
        } else {
            let target = chip.0.target.clone();
            self.show_saved_reading(target);
        }
    }

    pub(super) fn draw_citations(&self, frame: &mut Frame, mut area: Rect) -> Rect {
        if area.height < 2 || area.width < 10 {
            return area;
        }
        let Some(links) = self.forum_citations() else {
            return area;
        };
        let Some(chip) = links.chips.get(links.selected.get()) else {
            return area;
        };
        let next = if links.chips.len() > 1 {
            if area.width >= 21 { "F7 next" } else { "F7" }
        } else {
            ""
        };
        let width = area.width - next.len() as u16;
        let label = format!("l {}", clean(&chip.0.label, false));
        self.panel_item(
            frame,
            Rect::new(area.x, area.y, width, 1),
            Control::Citation(Key::Char('l'), chip.clone()),
            &label,
            false,
        );
        if !next.is_empty() {
            self.panel_item(
                frame,
                Rect::new(area.x + width, area.y, area.width - width, 1),
                Control::Citation(Key::F(7), chip.clone()),
                next,
                false,
            );
        }
        area.y += 1;
        area.height -= 1;
        area
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_posts_can_offer_a_citation_for_this_page() {
        let post = |id: &str| ThreadPostNode {
            id: id.to_owned(),
            author: "Author".into(),
            body: format!("[{id}](vapor://library/0123456789abcdef0123456789abcdef)"),
            created_at_secs: 1,
            badge: None,
        };
        let posts = [post("cut"), post("first"), post("second"), post("tail")];
        assert!(Citations::new(&posts[..1], true, false).chips.is_empty());
        assert!(Citations::new(&posts[..1], false, true).chips.is_empty());
        let page = Citations::new(&posts, true, true);
        assert_eq!(page.chips.len(), 1);
        assert_eq!(page.chips[0].0.label, "Links · first");
        let replacement = Citations::new(&posts, true, true);
        assert_ne!(page.chips[0], replacement.chips[0]);
    }
}
