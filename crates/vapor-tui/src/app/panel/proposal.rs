// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Read a suggestion without touching the library. Only a reviewed action
//! creates a local copy, followed by a separate edit of the original tab.
use super::*;
use crate::{local_apps::AppsPage, wrapped::Wrapped};
use ratatui::text::Text;
use vapor_proto::panel::design::{Design, PREFIX};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Review,
    Checking,
    Saving,
    Verifying(u64, String),
    Failed,
}

#[derive(Clone, Debug)]
pub(super) struct Proposal {
    page: AppsPage,
    phase: Phase,
    read: Cell<(u16, usize)>,
}

impl Shared {
    pub(super) fn draft(&self) -> Option<&Tab> {
        self.active().filter(|tab| {
            tab.app == App::Custom && tab.target.as_deref().is_some_and(|v| v.starts_with(PREFIX))
        })
    }

    fn design(&self) -> Option<Design<'_>> {
        if self.return_to_turn.is_some() {
            return None;
        }
        let tab = self.draft()?;
        Design::parse(&tab.title, tab.target.as_deref()?)
    }

    fn proposal_action(&self) -> Option<Control> {
        let panel = self.panel.as_ref()?;
        let proof = (panel.subject.clone(), panel.revision, self.draft()?.clone());
        Some(Control::Proposal(Box::new(proof), self.proposal.is_some()))
    }
}

impl TuiState {
    pub(super) fn proposal_shortcuts(&self) -> Option<&'static [&'static str]> {
        let tab = self.panel.draft()?;
        if self.panel.proposal.is_some() {
            return Some(
                if matches!(
                    self.frame.borrow().app_choice,
                    Some(Control::Proposal(_, true))
                ) {
                    if tab.pinned {
                        &["a Save and pin", "Esc cancel", "↑↓ scroll"]
                    } else {
                        &["a Save and link", "Esc cancel", "↑↓ scroll"]
                    }
                } else {
                    &["Esc cancel", "↑↓ scroll"]
                },
            );
        }
        if self.apps_directory.is_none() || self.panel.design().is_none() {
            Some(&["Esc back", "←→ tab", "Del close"])
        } else {
            Some(if tab.pinned {
                &["Enter review", "Esc back", "←→ tab", "p unpin", "Del close"]
            } else {
                &["Enter review", "Esc back", "←→ tab", "p pin", "Del close"]
            })
        }
    }

    pub(super) fn proposal_input(&mut self, key: Key) -> bool {
        let active = self.panel.proposal.is_some();
        if !self.panel_focused() || self.panel.draft().is_none() {
            return false;
        }
        if active {
            match key {
                Key::Esc | Key::Char('v') | Key::Left | Key::Right => {
                    self.panel.proposal = None;
                    self.panel.content_offset.set(0);
                    self.frame.borrow_mut().clear();
                    return key == Key::Esc;
                }
                Key::Home
                | Key::End
                | Key::Up
                | Key::Down
                | Key::PageUp
                | Key::PageDown
                | Key::Char('=' | '-') => return false,
                Key::Char('a') => {}
                _ => return true,
            }
        } else if key != Key::Enter {
            return false;
        }
        let Some(dir) = self.apps_directory.as_ref() else {
            return true;
        };
        if self.panel.design().is_none()
            || self.panel.changing_tabs()
            || self.panel.proposal_action() != self.frame.borrow().app_choice
        {
            return true;
        }
        if let Some(review) = &mut self.panel.proposal {
            if review.phase != Phase::Review || review.page.installations(dir).is_none() {
                return true;
            }
            // Ignore an older refresh. Read the exact panel again after the
            // person accepts and before committing anything to the library.
            review.phase = Phase::Checking;
            self.panel.pending = None;
            self.panel.next = self
                .panel
                .panel
                .as_ref()
                .map(|p| Request::Read(p.subject.clone()));
        } else {
            self.panel.proposal = Some(Box::new(Proposal {
                page: AppsPage::open(dir.clone(), &mut self.apps_worker),
                phase: Phase::Review,
                read: Cell::default(),
            }));
            self.panel.content_offset.set(0);
        }
        self.frame.borrow_mut().clear();
        true
    }

    pub(super) fn check_proposal(&mut self, page: &Panel) {
        if self.panel.proposal.is_none() {
            return;
        }
        if !self.panel_focused() || Some(page) != self.panel.panel.as_ref() {
            self.panel.proposal = None;
            self.frame.borrow_mut().clear();
            return;
        }
        let Some(tab) = page.tabs.get(self.panel.selected) else {
            self.panel.proposal = None;
            return;
        };
        let Some(review) = &mut self.panel.proposal else {
            return;
        };
        if review.phase == Phase::Checking {
            if !self
                .apps_directory
                .as_ref()
                .is_some_and(|dir| review.page.installations(dir).is_some())
            {
                review.phase = Phase::Failed;
                return;
            }
            review.phase = Phase::Saving;
            review
                .page
                .create_from_tab(page.subject.clone(), tab, &mut self.apps_worker);
        }
    }

    pub(crate) fn poll_proposal(&mut self, wait: bool) {
        if self.panel.proposal.is_none() {
            return;
        }
        if !self.panel_focused() {
            self.panel.proposal = None;
            return;
        }
        let Some(review) = &mut self.panel.proposal else {
            return;
        };
        if self.apps_worker.collect_page(&mut review.page, wait) {
            self.frame.borrow_mut().clear();
        }
        if review.page.waiting() {
            return;
        }
        let Some(dir) = &self.apps_directory else {
            self.panel.proposal = None;
            return;
        };
        if review.phase == Phase::Saving {
            let Some((revision, id)) = review.page.saved_tab(dir) else {
                review.phase = Phase::Failed;
                return;
            };
            // The save reply can be buffered while another window removes
            // the copy. Recheck this exact ID and revision before linking.
            review.phase = Phase::Verifying(revision, id);
            review.page = AppsPage::open(dir.clone(), &mut self.apps_worker);
            if wait {
                self.apps_worker.collect_page(&mut review.page, true);
            }
        }
        let Phase::Verifying(expected, id) = &review.phase else {
            return;
        };
        if review.page.waiting() {
            return;
        }
        if !review
            .page
            .installations(dir)
            .is_some_and(|(revision, apps)| {
                revision == *expected && apps.iter().any(|app| app.mine && app.id == *id)
            })
        {
            review.phase = Phase::Failed;
            return;
        }
        let id = id.clone();
        self.panel.proposal = None;
        self.panel.edit(|panel, index| {
            let tab = &mut panel.tabs[index];
            tab.title = "Custom app".into();
            tab.target = Some(id);
        });
    }

    pub(super) fn draw_proposal(&self, frame: &mut Frame, body: Rect) {
        let panel = &self.panel;
        let (Some(design), Some(tab), Some(dir)) =
            (panel.design(), panel.draft(), self.apps_directory.as_ref())
        else {
            frame.render_widget(Paragraph::new("App proposal unavailable"), body);
            return;
        };
        let mut label = if self.panel_focused() {
            "Enter Review app"
        } else {
            "v focus tabs · Review app"
        };
        if let Some(review) = &panel.proposal {
            let message = match review.phase {
                Phase::Checking => Some("Checking tab…"),
                Phase::Saving => Some("Saving app…"),
                Phase::Verifying(..) => Some("Checking saved app…"),
                Phase::Failed => Some("App unavailable. Press Esc to review again."),
                Phase::Review if review.page.waiting() => Some("Loading apps…"),
                Phase::Review if review.page.installations(dir).is_none() => {
                    Some("Apps unavailable. Press Esc to retry.")
                }
                Phase::Review => None,
            };
            if let Some(message) = message {
                frame.render_widget(
                    Paragraph::new(message).wrap(ratatui::widgets::Wrap { trim: true }),
                    body,
                );
                return;
            }
            let lines = format!(
                "New app · {}\n{}\nItem label · Item\nItems stay on this device. {} Retry uses the same copy.",
                tab.title,
                AppsPage::design_lines(&design),
                if tab.pinned {
                    "Pin the ID as Custom app."
                } else {
                    "Keep Custom app unpinned."
                }
            );
            let content = Rect {
                height: body.height.saturating_sub(1),
                ..body
            };
            if content.is_empty() {
                frame.render_widget(Paragraph::new("Enlarge to review"), body);
                return;
            }
            let text = Wrapped::new(Text::raw(lines), content.width);
            let last = text.rows.saturating_sub(usize::from(content.height));
            // End, a resize, or a burst of scroll input must not skip the
            // name, layout, or fields on a short terminal.
            let (width, through) = review.read.get();
            let through = if width == content.width { through } else { 0 };
            let offset = panel.content_offset.get().min(through).min(last);
            review.read.set((
                content.width,
                through.max(offset + usize::from(content.height)),
            ));
            panel.content_offset.set(offset);
            text.draw(frame, content, offset);
            if offset != last {
                frame.render_widget(
                    Paragraph::new("↓ Read to the end"),
                    Rect::new(body.x, body.bottom() - 1, body.width, 1),
                );
                return;
            }
            label = if tab.pinned {
                "a Save and pin"
            } else {
                "a Save and link"
            };
        } else if body.height > 1 {
            frame.render_widget(
                Paragraph::new(format!(
                    "Suggested app · {}\n{}",
                    tab.title,
                    AppsPage::design_lines(&design)
                ))
                .wrap(ratatui::widgets::Wrap { trim: false }),
                Rect {
                    height: body.height - 1,
                    ..body
                },
            );
        }
        if let Some(control) = panel.proposal_action() {
            self.frame.borrow_mut().app_choice = Some(control.clone());
            self.panel_item(
                frame,
                Rect::new(body.x, body.bottom() - 1, body.width, 1),
                control,
                label,
                true,
            );
        }
    }
}
