// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Opt-in, account-backed Spaces. Keep the reader independent of every installed
//! app. A view is a presentation choice, never a source of permissions.
pub(super) mod actions;
mod reader;
mod wire;

use super::{
    AppsPage, Command, Form, Key, ListOffset, LocalApp, Mods, Operation, Purpose, form::Input,
    navigate,
};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
use vapor_app_core::local_apps::AppValues;
pub(super) use wire::Job;
use wire::{Detail, Index, Post, Review};
pub use wire::{SpaceRequest, SpaceTransport};

#[derive(Clone, Default, PartialEq, Eq)]
enum Panel {
    #[default]
    Home,
    Feed,
    Members,
    Designs,
    Offer,
    Sources,
    Items(usize),
    Post(String),
}

#[derive(Clone, PartialEq, Eq)]
enum Action {
    Open(String),
    Read(String),
    Go(Panel),
    New,
    CopySetup,
    Address,
    Join(usize),
    Decline(usize),
    Invite,
    Add,
    Edit,
    Delete,
    Copy(usize, usize),
    Offer(usize),
    Install(usize),
    View(Option<usize>),
    Revoke(usize),
    Remove(usize),
    Transfer(usize),
    CancelTransfer,
    AcceptTransfer,
    Leave,
    Archive,
}

struct Row {
    action: Action,
    label: String,
}

#[derive(Clone)]
struct Editor {
    action: Action,
    form: Form,
    hint: &'static str,
}

#[derive(Clone, Default)]
pub(super) struct Spaces {
    index: Option<Index>,
    detail: Option<Detail>,
    panel: Panel,
    cursor: usize,
    scroll: usize,
    last: Cell<usize>,
    info_area: Cell<ratatui::layout::Rect>,
    offset: ListOffset,
    list_size: Cell<(usize, usize)>,
    editor: Option<Editor>,
    review: Option<Review>,
    fetched: Option<Instant>,
    refresh: Option<super::Pending>,
    // spec[impl shared-space.private.choices]
    // A user's choice lives in this Apps window, scoped to one membership.
    favorites: BTreeMap<(String, String), BTreeSet<String>>,
    views: BTreeMap<(String, String), String>,
}

impl Spaces {
    fn go(&mut self, panel: Panel) {
        self.refresh = None;
        self.panel = panel;
        self.editor = None;
        self.review = None;
        self.cursor = 0;
        self.offset.set(0);
        self.scroll = 0;
        self.last.set(0);
    }

    fn post(&self) -> Option<&Post> {
        let Panel::Post(id) = &self.panel else {
            return None;
        };
        self.detail.as_ref()?.items.iter().find(|p| &p.id == id)
    }

    pub(super) fn editing(&self) -> bool {
        self.editor.is_some() && self.review.is_none()
    }

    pub(super) fn select(&mut self, index: usize) -> Option<Key> {
        if self.review.is_some() {
            return None;
        }
        if let Some(editor) = &mut self.editor {
            editor.form.select(index);
            return None;
        }
        self.cursor = index;
        Some(Key::Enter)
    }

    pub(super) fn paste(&mut self, text: &str) -> Result<(), String> {
        if self.editing()
            && let Some(e) = &mut self.editor
        {
            return e.form.insert(text);
        }
        Ok(())
    }

    pub(super) fn back(&mut self) -> bool {
        if self.review.as_ref().is_some_and(|r| r.uncertain) {
            // After a lost acknowledgement, leaving the review must not
            // turn its draft into a second request with a fresh ID.
            self.editor = None;
            self.fetched = None;
            self.go(if self.detail.is_some() {
                Panel::Feed
            } else {
                Panel::Home
            });
            return true;
        }
        if self.review.take().is_some() || self.editor.take().is_some() {
            self.scroll = 0;
            return true;
        }
        match self.panel {
            Panel::Home => {
                *self = Self::default();
                return false;
            }
            Panel::Feed => {
                self.detail = None;
                self.go(Panel::Home);
                self.fetched = None;
            }
            Panel::Offer => self.go(Panel::Designs),
            Panel::Items(_) => self.go(Panel::Sources),
            _ => self.go(Panel::Feed),
        }
        true
    }

    fn reload(&self) -> Operation {
        Operation::Space(match &self.detail {
            None => Job::Index,
            Some(d) => Job::Load(d.id.clone(), None),
        })
    }

    // An idle refresh owns only a snapshot of this space. Never move or clone
    // the private library. A gesture drops the reply before changing screens.
    pub(super) fn refresh(page: &mut AppsPage, worker: &mut super::Worker) -> bool {
        if let Some(pending) = &page.spaces.refresh {
            let result = pending.try_read();
            match result {
                Ok(mut next) => {
                    let selected = page
                        .spaces
                        .rows(&page.library)
                        .into_iter()
                        .nth(page.spaces.cursor)
                        .map(|r| r.action);
                    next.spaces.cursor = next
                        .spaces
                        .rows(&page.library)
                        .iter()
                        .position(|row| Some(&row.action) == selected.as_ref())
                        .unwrap_or(0);
                    page.spaces = next.spaces;
                    page.notice = next.notice;
                    return true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    *page.spaces = Self::default();
                    page.notice = Some(Err("Could not load Spaces. Press r to try again.".into()));
                    return true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            }
        }
        if let Some(op) = page.spaces.when_idle() {
            page.spaces.fetched = Some(Instant::now());
            let mut snapshot = AppsPage::empty(page.directory.clone());
            snapshot.screen = super::Screen::Spaces;
            snapshot.transport = page.transport;
            snapshot.spaces = page.spaces.clone();
            worker.submit(&mut snapshot, op);
            if let super::Screen::Pending(pending) = snapshot.screen {
                page.spaces.refresh = Some(pending);
            } else {
                page.notice = snapshot.notice;
                return true;
            }
        }
        false
    }

    #[cfg(test)]
    pub(super) fn expire(&mut self) {
        self.fetched = None;
    }

    fn when_idle(&self) -> Option<Operation> {
        // Never replace a form, the bytes under review, or a decision about
        // membership with the results of a background read.
        if self.editor.is_some()
            || self.review.is_some()
            || !matches!(self.panel, Panel::Feed | Panel::Home | Panel::Post(_))
        {
            return None;
        }
        if self
            .fetched
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
            && self.index.is_some()
        {
            return Some(self.reload());
        }
        None
    }

    pub(super) fn wheel_info(&mut self, event: crossterm::event::MouseEvent, key: Key) -> bool {
        if self.editing() {
            return false;
        }
        if self.last.get() > 0
            && self
                .info_area
                .get()
                .contains((event.column, event.row).into())
        {
            self.scroll_info(key);
            return true;
        }
        if self.review.is_none() {
            let (count, visible) = self.list_size.get();
            self.offset.step(key, count, visible);
        }
        false
    }

    fn scroll_info(&mut self, key: Key) {
        let last = self.last.get();
        if let Some(to) = crate::scroll::position(
            key,
            self.scroll.min(last),
            last,
            usize::from(self.info_area.get().height),
        ) {
            self.scroll = to;
        }
    }

    pub(super) fn key(
        &mut self,
        key: Key,
        mods: Mods,
        library: &[LocalApp],
    ) -> Result<Option<Operation>, String> {
        self.refresh = None;
        if self.editing() {
            if key == Key::Enter && mods.is_empty() {
                return self.finish();
            }
            self.editor
                .as_mut()
                .expect("active form")
                .form
                .key(key, mods)?;
            return Ok(None);
        }
        let reviewing = self.review.is_some();
        if !reviewing
            && key == Key::Char('f')
            && let (Some(d), Panel::Post(id)) = (&self.detail, &self.panel)
        {
            let favorites = self.favorites.entry(d.key()).or_default();
            if !favorites.remove(id) {
                favorites.insert(id.clone());
            }
            return Ok(None);
        }
        if key == Key::Char('y') && reviewing {
            return Ok(Some(Operation::Space(Job::Send)));
        }
        if (self.last.get() > 0 && crate::scroll::page_key(key)) || reviewing {
            self.scroll_info(key);
        } else if key == Key::Char('r') {
            return Ok(Some(self.reload()));
        } else {
            let rows = self.rows(library);
            if key == Key::Enter {
                if let Some(row) = rows.into_iter().nth(self.cursor) {
                    return self.activate(row.action, library);
                }
            } else {
                if rows.is_empty() {
                    self.scroll_info(key);
                } else {
                    navigate(
                        &mut self.cursor,
                        &self.offset,
                        rows.len(),
                        key,
                        self.list_size.get().1,
                    );
                }
            }
        }
        Ok(None)
    }
}
