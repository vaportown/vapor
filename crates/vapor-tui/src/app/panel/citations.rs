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
pub(crate) struct Citations {
    chips: Vec<Citation>,
    selected: Cell<usize>,
}

impl Citations {
    pub(crate) fn result(original: Option<&str>) -> Self {
        let Some(body) = original.filter(|body| body.contains("://")) else {
            return Self::default();
        };
        Self {
            chips: vapor_library::references::readings(body)
                .into_iter()
                .map(|chip| Citation(Arc::new(chip)))
                .collect(),
            selected: Cell::new(0),
        }
    }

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
        if let Some(chip) = self.activate(links, key, clicked, Control::Citation) {
            self.show_saved_reading(chip.0.target.clone());
        }
    }

    fn result_links(&self) -> Option<std::cell::Ref<'_, Citations>> {
        let mission = self.missions.get(self.mission_selection)?;
        if self.workspace != super::WorkspaceTab::Missions || !self.mission_detail {
            return None;
        }
        self.mission_reading.links(mission)
    }

    pub(super) fn result_link_current(&self) -> bool {
        self.panel.result_link.as_ref().is_none_or(|link| {
            self.result_links()
                .is_some_and(|links| links.chips.contains(link))
        })
    }

    /// The host can withdraw a Mission result without advancing its revision.
    /// Detach the pending request before another input or reply can use it.
    pub(in crate::app) fn recheck_result_link(&mut self) {
        if !self.result_link_current() {
            self.panel.restore_turn();
            if self.workspace == super::WorkspaceTab::Missions && self.mission_detail {
                self.page_scroll.set(0);
            }
            self.frame.borrow_mut().clear();
        }
    }

    pub(in crate::app) fn follow_result_link(&mut self, key: Key, clicked: Option<&Citation>) {
        if self.replying() || !self.can_open_reading_chip() {
            return;
        }
        let selected = self
            .result_links()
            .and_then(|links| self.activate(&links, key, clicked, Control::ResultCitation));
        if let Some(chip) = selected {
            self.show_saved_reading(chip.0.target.clone());
            self.panel.result_link = Some(chip);
        }
    }

    fn activate(
        &self,
        links: &Citations,
        key: Key,
        clicked: Option<&Citation>,
        control: fn(Key, Citation) -> Control,
    ) -> Option<Citation> {
        let index = links.selected.get();
        let chip = links.chips.get(index)?;
        if clicked.is_some_and(|old| old != chip)
            || !self
                .frame
                .borrow()
                .contains(&WidgetId::Panel(control(key, chip.clone())))
        {
            return None;
        }
        if key == Key::F(7) {
            links.selected.set((index + 1) % links.chips.len());
            None
        } else {
            Some(chip.clone())
        }
    }

    pub(super) fn draw_citations(&self, frame: &mut Frame, area: Rect) -> Rect {
        let Some(links) = self.forum_citations() else {
            return area;
        };
        // A pinned Forum page can share the screen with the selected turn
        // or Mission. Only one of these owns the keyboard shortcuts.
        self.draw_links(
            frame,
            area,
            links,
            Control::Citation,
            self.panel.focused && !self.replying(),
        )
    }

    pub(crate) fn draw_result_links(&self, frame: &mut Frame, area: Rect) -> Rect {
        if self.replying() || !self.can_open_reading_chip() {
            return area;
        }
        let Some(links) = self.result_links() else {
            return area;
        };
        self.draw_links(frame, area, &links, Control::ResultCitation, true)
    }

    fn draw_links(
        &self,
        frame: &mut Frame,
        mut area: Rect,
        links: &Citations,
        control: fn(Key, Citation) -> Control,
        shortcuts: bool,
    ) -> Rect {
        if area.height < 2 || area.width < 10 {
            return area;
        }
        let Some(chip) = links.chips.get(links.selected.get()) else {
            return area;
        };
        let next = if links.chips.len() <= 1 {
            ""
        } else if !shortcuts {
            "Next"
        } else if area.width >= 21 {
            "F7 next"
        } else {
            "F7"
        };
        let width = area.width - next.len() as u16;
        let prefix = if shortcuts { "l" } else { "↗" };
        let label = format!("{prefix} {}", clean(&chip.0.label, false));
        self.panel_item(
            frame,
            Rect::new(area.x, area.y, width, 1),
            control(Key::Char('l'), chip.clone()),
            &label,
            false,
        );
        if !next.is_empty() {
            self.panel_item(
                frame,
                Rect::new(area.x + width, area.y, area.width - width, 1),
                control(Key::F(7), chip.clone()),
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
