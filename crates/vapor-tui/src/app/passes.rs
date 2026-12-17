// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! One page of Mission passes. Keep only the opaque boundaries needed to
//! revisit newer pages. Pass IDs are random, even within the same second.
use super::{TuiAction, TuiState};
use crate::document::{Document, row_starts};
use crate::forum_panel::clean;
use crossterm::event::KeyCode as Key;
use std::cell::{Cell, Ref, RefCell};
use vapor_app_core::WorkspaceTab;
use vapor_proto::missions::Mission;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    First,
    Older,
    Newer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub host: String,
    pub id: String,
    pub after: Option<String>,
    revision: u64,
    generation: u64,
    direction: Direction,
}

impl Request {
    fn matches(&self, mission: &Mission) -> bool {
        self.host == mission.host && self.id == mission.id && self.revision == mission.revision
    }
}

pub struct Page {
    pub rows: Vec<String>,
    pub next: Option<String>,
    /// The first run on the host's newest page. Pass IDs are random and
    /// two launches can share a timestamp.
    pub latest_run_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Interrupted,
    Unavailable,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    latest: Option<(Request, String)>,
    body: Document,
    index: RefCell<(usize, Vec<usize>)>,
    count: usize,
    generation: u64,
    boundaries: Vec<String>,
    next: Option<String>,
    pending: Option<Request>,
    retry: Option<Direction>,
    pub(crate) top: Cell<usize>,
    pub(crate) reveal: Cell<bool>,
}

impl History {
    pub(super) fn latest_run(&self, mission: &Mission) -> Option<&str> {
        let (page, run) = self.latest.as_ref()?;
        page.matches(mission).then_some(run)
    }

    pub fn clear(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn len(&self) -> usize {
        self.count
    }

    /// Model names and status labels are literal terminal text. Index them
    /// only when the page or its width changes, even for a long route log.
    pub fn push(&mut self, row: String) {
        if !self.is_empty() {
            self.body.push("\n", Default::default());
        }
        self.body.push(&clean(&row, false), Default::default());
        self.count += 1;
        self.index.get_mut().0 = 0;
    }

    pub(crate) fn layout(&self, width: usize) -> (&Document, Ref<'_, [usize]>) {
        if self.index.borrow().0 != width {
            self.index
                .replace((width, row_starts(self.body.text(), width)));
        }
        (
            &self.body,
            Ref::map(self.index.borrow(), |(_, rows)| rows.as_slice()),
        )
    }

    pub(crate) fn newer(&self) -> bool {
        !self.boundaries.is_empty()
    }

    // Keep progress and retry on the edge that issued the read. The other
    // edge can be thousands of wrapped model names away.
    fn status(&self, newer: bool) -> Option<(&'static str, Option<Key>)> {
        let here = |direction| (direction == Direction::Newer) == newer;
        if self
            .pending
            .as_ref()
            .is_some_and(|request| here(request.direction))
        {
            return Some(("Loading passes…", None));
        }
        self.retry
            .is_some_and(here)
            .then_some(("Read failed · Enter retry", Some(Key::Enter)))
    }

    pub(crate) fn header(&self) -> Option<(&'static str, Option<Key>)> {
        self.newer().then(|| {
            self.status(true)
                .unwrap_or(("[ Newer passes", Some(Key::Char('['))))
        })
    }

    pub(crate) fn footer(&self) -> Option<(&'static str, Option<Key>)> {
        self.status(false).or_else(|| {
            if self.next.is_some() {
                Some(("] Older passes", Some(Key::Char(']'))))
            } else {
                (!self.is_empty()).then_some(("End of passes", None))
            }
        })
    }

    pub(crate) fn reverse(&mut self, key: Key) {
        if self.pending.as_ref().is_some_and(|request| {
            matches!(
                (request.direction, key),
                (Direction::Older, Key::Home | Key::Up | Key::PageUp)
                    | (Direction::Newer, Key::End | Key::Down | Key::PageDown)
            )
        }) {
            self.pending = None;
        }
    }
}

impl TuiState {
    // spec[impl mission.reference.host-qualified+2]
    pub fn pass_request(&self) -> Option<&Request> {
        let request = self.mission_history.pending.as_ref()?;
        (self.workspace == WorkspaceTab::Missions
            && self.mission_detail
            && request.matches(self.missions.get(self.mission_selection)?))
        .then_some(request)
    }

    /// List updates arrive even while an error is visible. Only a newly
    /// opened or revised Mission needs an initial read. Enter owns retry.
    pub fn refresh_passes(&mut self) -> Option<TuiAction> {
        let history = &self.mission_history;
        if self.workspace != WorkspaceTab::Missions
            || !self.mission_detail
            || !history.is_empty()
            || history.pending.is_some()
            || history.retry.is_some()
        {
            return None;
        }
        self.begin_passes(Direction::First)
    }

    pub(crate) fn pass_key(&mut self, key: Key) -> Option<TuiAction> {
        let direction = match key {
            Key::Char(']') => Direction::Older,
            Key::Char('[') => Direction::Newer,
            Key::Enter => self.mission_history.retry?,
            Key::PageDown | Key::Down if self.mission_history.retry != Some(Direction::Older) => {
                Direction::Older
            }
            Key::PageUp | Key::Up if self.mission_history.retry != Some(Direction::Newer) => {
                Direction::Newer
            }
            _ => return None,
        };
        self.begin_passes(direction)
    }

    fn begin_passes(&mut self, direction: Direction) -> Option<TuiAction> {
        let mission = self.missions.get(self.mission_selection)?;
        let history = &mut self.mission_history;
        if history.pending.is_some() {
            return None;
        }
        let after = match direction {
            Direction::First => None,
            Direction::Older => Some(history.next.clone()?),
            Direction::Newer if history.newer() => history.boundaries.iter().rev().nth(1).cloned(),
            Direction::Newer => return None,
        };
        history.retry = None;
        history.generation = history.generation.wrapping_add(1);
        history.pending = Some(Request {
            host: mission.host.clone(),
            id: mission.id.clone(),
            revision: mission.revision,
            generation: history.generation,
            after,
            direction,
        });
        Some(TuiAction::MissionHistory {
            host: mission.host.clone(),
            id: mission.id.clone(),
        })
    }

    pub fn cancel_passes(&mut self, request: &Request) {
        if self.mission_history.pending.as_ref() == Some(request) {
            self.mission_history.pending = None;
        }
    }

    pub fn receive_passes(&mut self, request: &Request, result: Result<Page, Failure>) {
        if self.pass_request() != Some(request) {
            return;
        }
        let history = &mut self.mission_history;
        history.pending = None;
        let depth = history
            .boundaries
            .len()
            .saturating_sub(usize::from(request.direction == Direction::Newer));
        let page = match result {
            Ok(page)
                if page.next.as_ref().is_none_or(|next| {
                    !page.rows.is_empty()
                        && Some(next) != request.after.as_ref()
                        && !history.boundaries[..depth].contains(next)
                }) =>
            {
                page
            }
            Err(Failure::Interrupted) => {
                history.retry = Some(request.direction);
                return;
            }
            _ => {
                history.clear();
                history.retry = Some(Direction::First);
                self.frame.borrow_mut().clear();
                return;
            }
        };
        match request.direction {
            Direction::Older => {
                if let Some(after) = &request.after {
                    history.boundaries.push(after.clone());
                }
                history.reveal.set(true);
            }
            Direction::Newer => {
                history.boundaries.pop();
                self.page_scroll.set(usize::MAX);
            }
            Direction::First => {}
        }
        if request.after.is_none() {
            history.latest = page
                .latest_run_id
                .filter(|_| !page.rows.is_empty())
                .map(|id| (request.clone(), id));
        }
        history.body = Document::default();
        history.count = 0;
        history.next = page.next;
        for row in page.rows {
            history.push(row);
        }
        if history.is_empty() {
            history.push("No passes yet.".into());
        }
        self.frame.borrow_mut().clear();
    }
}
