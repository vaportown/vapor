// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A suggested edit owns a separate, disposable ID. The host compares the
//! saved version and the exact draft revision atomically on acceptance.
use super::{
    Action, App, Control, Document, Key, Page, Query, Reader, Shared, Subject, TuiState, clean,
};
use crate::ui::color;
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use vapor_proto::surface;

#[derive(Deserialize, Clone, PartialEq, Eq)]
pub(super) struct Link {
    pub(super) id: String,
    pub(super) revision: u64,
    pub(super) url: String,
    pub(super) title: String,
    pub(super) summary: String,
    pub(super) markdown: String,
    pub(super) format: String,
    kept: bool,
    proposal_for: Option<String>,
    proposal_revision: Option<u64>,
}

impl Link {
    pub(super) fn read(value: &Value, kept: bool) -> Option<Arc<Self>> {
        let link = Self::deserialize(value).ok()?;
        let valid = |id: &str| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        };
        let revision = |n| (1..i64::MAX as u64).contains(&n);
        let host = link
            .url
            .strip_prefix("https://")
            .or_else(|| link.url.strip_prefix("http://"))?
            .split(['/', '?', '#'])
            .next()?;
        let pages = link.markdown.split('\u{c}').count();
        (link.kept == kept
            && valid(&link.id)
            && revision(link.revision)
            && !host.is_empty()
            && !host.contains('@')
            && link.url.len() <= 8192
            && link.url.bytes().all(|b| b.is_ascii_graphic())
            && !link.title.trim().is_empty()
            && link.title.len() <= 512
            && clean(&link.title, false) == link.title
            && link.summary.len() <= 2048
            && link.markdown.len() <= super::MAX_TEXT
            && ((link.format == "pdf" && pages <= 1024)
                || (link.format == "article" && pages == 1))
            && match (&link.proposal_for, link.proposal_revision) {
                (Some(target), Some(base)) => {
                    !kept && *target != link.id && valid(target) && revision(base)
                }
                (None, None) => true,
                _ => false,
            })
        .then(|| Arc::new(link))
    }

    fn target(&self) -> &str {
        self.proposal_for.as_deref().unwrap_or(&self.id)
    }

    fn matches_saved(&self, saved: &Self) -> bool {
        saved.id == self.target() && saved.url == self.url && saved.format == self.format
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Compare,
    Keep,
    Reject,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Command {
    offer: Arc<Link>,
    choice: Choice,
    page: usize,
}

pub(super) enum Reply {
    Original(Page),
    Kept,
    Removed,
}

impl Command {
    pub(super) fn keeping(&self) -> bool {
        self.choice == Choice::Keep
    }
    pub(super) fn refresh(&self) -> Action {
        Action::Open(App::Links, self.offer.id.clone(), 0)
    }

    pub(super) fn post(&self, subject: &Subject) -> Option<(&'static str, Value)> {
        let offer = &self.offer;
        if self.choice == Choice::Compare {
            return Some((
                "/v1/links/read",
                json!({"subject":subject,"id":offer.proposal_for.as_ref()?}),
            ));
        }
        let path = if self.keeping() {
            "/v1/links/keep"
        } else {
            "/v1/links/forget"
        };
        Some((
            path,
            json!({"subject":subject,"id":offer.id,"revision":offer.revision}),
        ))
    }

    pub(super) fn answer(&self, value: &Value) -> Option<Reply> {
        if self.choice == Choice::Reject {
            return (value["removed"] == true).then_some(Reply::Removed);
        }
        let saved = Link::read(value, true)?;
        let offer = &self.offer;
        if !offer.matches_saved(&saved) {
            return None;
        }
        if self.choice == Choice::Compare {
            let review = Review {
                offer: offer.clone(),
                saved: Some(saved),
                original: true,
                confirm: None,
            };
            return review.page(self.page).map(Reply::Original);
        }
        (saved.revision == offer.proposal_revision.unwrap_or(offer.revision) + 1
            && saved.title == offer.title
            && saved.summary == offer.summary
            && saved.markdown == offer.markdown)
            .then_some(Reply::Kept)
    }
}

#[derive(Clone)]
pub(super) struct Review {
    offer: Arc<Link>,
    saved: Option<Arc<Link>>,
    original: bool,
    confirm: Option<(Choice, Arc<()>)>,
}

// spec[impl library.reader.summary]
impl Review {
    pub(super) fn start(value: &Value, page: usize) -> Option<Page> {
        Self {
            offer: Link::read(value, false)?,
            saved: None,
            original: false,
            confirm: None,
        }
        .page(page)
    }

    fn stale(&self) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|s| Some(s.revision) != self.offer.proposal_revision)
    }

    fn page(&self, index: usize) -> Option<Page> {
        let link = if self.original {
            self.saved.as_ref()?
        } else {
            &self.offer
        };
        let pages = link.markdown.split('\u{c}').count();
        let page = index.min(pages - 1);
        let body = link.markdown.split('\u{c}').nth(page)?;
        let mut doc = Document::default();
        // Review literal Markdown, including link destinations, before keeping it.
        doc.push(&format!("{}\n{}\n", link.title, link.url), Style::default());
        if !link.summary.is_empty() {
            doc.push(
                &format!(
                    "{}\n",
                    super::labeled_summary(&crate::document::source_text(&link.summary))
                ),
                Style::default(),
            );
        }
        doc.push(&crate::document::source_text(body), Style::default());
        let label = if self.original {
            "Saved version"
        } else if link.proposal_for.is_some() {
            "Suggested edit"
        } else {
            "Unsaved"
        };
        let title = if pages > 1 {
            format!("{label} · p{}/{} · < >", page + 1, pages)
        } else {
            label.into()
        };
        Some(Page {
            id: self.offer.id.clone(),
            title,
            doc: Arc::new(doc),
            page,
            pages,
            note: None,
            review: Some(Box::new(self.clone())),
            source: None,
        })
    }

    fn command(&self, choice: Choice, page: usize) -> Action {
        Action::Review(Command {
            offer: self.offer.clone(),
            choice,
            page,
        })
    }

    pub(super) fn draw(
        &self,
        reader: &Reader,
        page: &Page,
        state: &TuiState,
        frame: &mut Frame,
        mut area: Rect,
    ) {
        let edit = self.offer.proposal_for.is_some();
        if area.height < 3 || area.width < 28 {
            let hint = if self.confirm.is_some() {
                "Resize · Esc Cancel"
            } else {
                state.panel_hint("Resize · Esc List", "Resize")
            };
            frame.render_widget(
                Line::styled(hint, Style::new().fg(color(surface::ACCENT))),
                area,
            );
            return;
        }
        let title = match self.confirm.as_ref().map(|(choice, _)| *choice) {
            Some(Choice::Keep) if edit => "Replace saved version?",
            Some(Choice::Keep) => "Save this link?",
            Some(Choice::Reject) if edit => "Reject edit? Keep saved version",
            Some(Choice::Reject) => "Remove this suggestion?",
            _ if self.stale() && self.original => "Saved version changed · Read only",
            _ if self.stale() => "Stale edit · Ask for a new edit",
            _ => &page.title,
        };
        frame.render_widget(
            Line::styled(title, Style::new().fg(color(surface::ACCENT))),
            Rect { height: 1, ..area },
        );
        let mut footer = Rect {
            y: area.bottom() - 1,
            height: 1,
            ..area
        };
        let mut button = |key, label: &str| {
            let width = footer.width.min(label.len() as u16);
            if width == 0 {
                return;
            }
            state.panel_item(
                frame,
                Rect { width, ..footer },
                Control::ReadKey(key),
                label,
                false,
            );
            footer.x += width;
            footer.width -= width;
        };
        if let Some((action, token)) = &self.confirm {
            // Only the currently painted confirmation may consume Enter.
            state.frame.borrow_mut().reader_confirmation = Arc::downgrade(token);
            button(
                Key::Enter,
                match action {
                    Choice::Reject => "Enter Reject ",
                    _ if edit => "Enter Apply edit ",
                    _ => "Enter Save link ",
                },
            );
            button(Key::Esc, "Esc Cancel");
        } else {
            if self.original {
                button(Key::Char('o'), state.panel_hint("o Proposal ", "Proposal "));
            } else {
                if !self.stale() {
                    button(
                        Key::Char('k'),
                        if edit && self.saved.is_none() {
                            state.panel_hint("k Compare ", "Compare ")
                        } else if edit {
                            state.panel_hint("k Apply ", "Apply ")
                        } else {
                            state.panel_hint("k Keep ", "Keep ")
                        },
                    );
                }
                if self.saved.is_some() {
                    button(Key::Char('o'), state.panel_hint("o Saved ", "Saved "));
                }
                button(Key::Char('d'), state.panel_hint("d Reject ", "Reject "));
            }
            button(Key::Esc, state.panel_hint("Esc List", "List"));
        }
        area.y += 1;
        area.height -= 2;
        reader.scroll.borrow_mut().draw(frame, area, &page.doc);
    }
}

impl Shared {
    // A panel poll rechecks both halves of a comparison. Reuse the current
    // scroll position and side only while their source data is unchanged.
    pub(super) fn refresh_review(&mut self, query: &Query, new: &Page) -> bool {
        let Some(old) = self.reader.page.as_ref() else {
            return false;
        };
        let (Some(prior), Some(fresh)) = (&old.review, &new.review) else {
            return false;
        };
        if prior.offer != fresh.offer {
            return false;
        }
        if matches!(query.action, Action::Open(..)) {
            if prior.saved.is_some() && prior.confirm.is_none() {
                self.next = Some(super::super::Request::Reader(Query {
                    subject: query.subject.clone(),
                    action: prior.command(Choice::Compare, old.page),
                }));
            }
            return true;
        }
        prior.saved == fresh.saved
    }
}

impl Reader {
    pub(in crate::app::panel) fn reviewing(&self) -> bool {
        self.page.as_ref().is_some_and(|p| p.review.is_some())
    }

    pub(super) fn confirming(&self) -> bool {
        self.confirmation().is_some()
    }

    pub(super) fn confirmation(&self) -> Option<&Arc<()>> {
        self.page
            .as_ref()
            .and_then(|p| p.review.as_ref())
            .and_then(|r| r.confirm.as_ref().map(|(_, token)| token))
    }
}

impl Shared {
    pub(in crate::app::panel) fn review_key(&mut self, key: Key) -> bool {
        let reader = &mut self.reader;
        let Some(page) = &mut reader.page else {
            return false;
        };
        let Some(review) = &mut page.review else {
            return false;
        };
        if let Some((choice, _)) = &review.confirm {
            match key {
                Key::Esc => review.confirm = None,
                Key::Enter => {
                    let action = review.command(*choice, page.page);
                    self.fetch(action);
                }
                _ => {
                    reader.scroll.borrow_mut().key(key);
                }
            }
            return true;
        }
        // A suggestion and the saved file are already bound to this review.
        // Crossing a page must stay on that side without issuing a new read.
        let edge = reader.scroll.borrow().at_edge(key);
        let index = match key {
            Key::Char('k') if !review.original && !review.stale() => {
                if review.offer.proposal_for.is_some() && review.saved.is_none() {
                    let action = review.command(Choice::Compare, page.page);
                    self.fetch(action);
                } else {
                    review.confirm = Some((Choice::Keep, Arc::new(())));
                }
                return true;
            }
            Key::Char('d') if !review.original => {
                review.confirm = Some((Choice::Reject, Arc::new(())));
                return true;
            }
            Key::Char('o') if review.saved.is_some() => {
                review.original = !review.original;
                page.page
            }
            Key::Char('>') if page.page + 1 < page.pages => page.page + 1,
            Key::Char('<') if page.page > 0 => page.page - 1,
            Key::Down | Key::PageDown if edge && page.page + 1 < page.pages => page.page + 1,
            Key::Up | Key::PageUp if edge && page.page > 0 => page.page - 1,
            Key::Char('k' | 'o' | 'd' | '<' | '>') => return true,
            _ => return false,
        };
        reader.page = review.page(index);
        reader.scroll = Default::default();
        if matches!(key, Key::Up | Key::PageUp) {
            reader.scroll.get_mut().start_at_end();
        }
        true
    }

    pub(super) fn complete_review(&mut self, query: &Query, saved: Option<String>) {
        let Action::Review(cmd) = &query.action else {
            return;
        };
        let target = Some(&cmd.offer.id);
        if self.active().and_then(|tab| tab.target.as_ref()) == target && saved.as_ref() != target {
            // Follow the kept original or return to the list when the pinned draft is gone.
            self.edit(|panel, index| {
                if let Some(tab) = panel.tabs.get_mut(index) {
                    tab.target = saved;
                }
            });
        } else if saved.is_none() {
            self.list(App::Links);
        }
    }
}
