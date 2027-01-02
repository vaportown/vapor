// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Reading history lives only for this Home connection. It contains no
//! text, drafts, reviews, account names or saved commands. Each trip uses
//! the visible results and the same checks as a fresh navigation.
use super::{Intent, Opening, Overview, Screen, State, Which, pages, presentation, queue};
use serde::Serialize;
use std::cell::OnceCell;

/// Resolve at most one inbox and mission list per projection, including
/// when the user has alternated between all sixteen stops on both sides.
#[derive(Default)]
struct Lists<'a> {
    inbox: OnceCell<crate::view::DesktopInbox<'a>>,
    missions: OnceCell<Vec<&'a vapor_proto::home::Mission>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    Section(u8),
    Session { page: u8, id: String, started: u64 },
    Request((String, String)),
    Mission(String),
    Worker(pages::Worker, u64),
}

fn started(screen: &Screen, id: &str) -> Option<u64> {
    screen
        .home
        .session(id)
        .or_else(|| screen.parts[Which::Sessions as usize].closed_session(id))
        .map(|s| s.started)
}

impl Place {
    fn here(state: &State, screen: &Screen) -> Option<Self> {
        Some(match state.page {
            page @ (1 | 2) => {
                let id = state.selected.as_ref()?;
                Self::Session {
                    page,
                    started: started(screen, id)?,
                    id: id.clone(),
                }
            }
            3 => {
                let inbox = screen.parts[Which::Queue as usize]
                    .desktop_inbox(&screen.home, &screen.cx(Which::Queue));
                match inbox.items.get(inbox.selected) {
                    Some(request) if inbox.can_select => Self::Request(queue::version(request)),
                    Some(_) => return None,
                    None => Self::Section(3),
                }
            }
            4 if let Some(worker) = &state.worker => {
                Self::Worker(worker.clone(), started(screen, &worker.session)?)
            }
            4 if let Some(mission) = &state.mission => Self::Mission(mission.clone()),
            page @ (0 | 4..=7) => Self::Section(page),
            _ => return None,
        })
    }

    // Reconcile against the new projection. Removing a session or
    // finishing a worker can change the page during that same frame.
    fn shown(&self, view: &Overview) -> bool {
        let page = view.controls.page;
        match self {
            Self::Section(p) => page == *p && view.worker.is_none() && view.mission.is_none(),
            Self::Session { page: p, id, .. } => page == *p && view.selected.as_ref() == Some(id),
            Self::Request(v) => {
                page == 3 && view.requests.iter().any(|r| r.selected && r.version == *v)
            }
            Self::Mission(id) => view.mission.as_ref() == Some(id),
            Self::Worker(worker, _) => view.worker.as_ref() == Some(worker),
        }
    }

    fn live<'a>(&self, view: &Overview, screen: &'a Screen, lists: &Lists<'a>) -> bool {
        let offered = |page| view.controls.choices.iter().any(|c| c.page == page);
        match self {
            Self::Section(page) => offered(*page),
            Self::Session {
                id, started: at, ..
            } => view.rows.iter().any(|row| row.id == *id) && started(screen, id) == Some(*at),
            Self::Request(version) => {
                let inbox = lists.inbox.get_or_init(|| {
                    screen.parts[Which::Queue as usize]
                        .desktop_inbox(&screen.home, &screen.cx(Which::Queue))
                });
                offered(3)
                    && Opening::present(screen, version)
                    && Opening::position(inbox, version, screen.cx(Which::Queue).now).is_ok()
            }
            Self::Mission(id) => {
                offered(4)
                    && lists
                        .missions
                        .get_or_init(|| screen.listed_missions())
                        .iter()
                        .any(|m| {
                            m.id == *id && m.state != vapor_proto::home::MissionState::Archived
                        })
            }
            Self::Worker(worker, at) => {
                offered(4)
                    && lists
                        .missions
                        .get_or_init(|| screen.listed_missions())
                        .iter()
                        .find(|m| {
                            m.id == worker.mission
                                && m.workers.contains(&worker.session)
                                && m.state != vapor_proto::home::MissionState::Archived
                        })
                        .and_then(|m| pages::member(&screen.home, m, &worker.session))
                        .is_some_and(|s| s.started == *at)
            }
        }
    }

    fn open(self, state: &mut State, screen: &mut Screen) -> Result<(), &'static str> {
        let mut mission = None;
        let mut worker = None;
        let page = match self {
            Self::Section(page) => page,
            Self::Session { page, id, .. } => {
                let cx = screen.cx(Which::Sessions);
                screen.parts[Which::Sessions as usize].go_to(&id, &screen.home, &cx);
                state.selected = Some(id);
                page
            }
            Self::Mission(id) => {
                mission = Some(id);
                4
            }
            Self::Worker(target, _) => {
                worker = Some(target);
                4
            }
            Self::Request(version) => return state.show_request(screen, &version),
        };
        state.worker = worker;
        state.mission = mission;
        state.show_log = false;
        state.page = page;
        Ok(())
    }
}

#[derive(Debug)]
struct Visit {
    key: u64,
    place: Place,
}

#[derive(Debug, Default)]
pub(crate) struct Book {
    pages: [Vec<Visit>; 2],
    key: u64,
}

/// Only opaque positions cross the wire. Replacing one with a different
/// target advances the frame even when both have the same title.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(super) struct Buttons {
    pub(super) current: u64,
    pub(super) back: Option<u64>,
    pub(super) forward: Option<u64>,
}

impl Book {
    pub(super) fn begin(&mut self, key: u64) {
        if self.key == 0 {
            self.key = key;
        }
    }

    fn leave(&mut self, previous: Place, key: u64, side: usize) {
        let pages = &mut self.pages[side];
        if pages.len() == u16::BITS as usize {
            pages.remove(0);
        }
        pages.push(Visit {
            key: self.key,
            place: previous,
        });
        self.key = key;
    }

    pub(super) fn offer(&self, screen: &Screen, view: &Overview) -> Buttons {
        if !view.connected || view.review.is_some() || view.draft.reply.is_some() {
            return Buttons::default();
        }
        let lists = Lists::default();
        let masks = self.pages.each_ref().map(|pages| {
            let mut mask = 0u16;
            for visit in pages {
                mask <<= 1;
                if !visit.place.shown(view) && visit.place.live(view, screen, &lists) {
                    mask |= 1;
                }
            }
            mask
        });
        let [back, forward] = presentation::visits(
            masks[0],
            masks[1],
            [
                view.connected,
                view.draft.editable,
                view.review.is_some(),
                view.draft.reply.is_some(),
                view.waiting,
            ],
        );
        let pick = |side: usize, distance: u8| {
            let pages = &self.pages[side];
            if distance == 0 {
                return None;
            }
            let at = pages.len().checked_sub(usize::from(distance))?;
            let target = pages.get(at)?;
            // A bad result must not re-enable a hidden or withdrawn item.
            (masks[side] & (1 << (distance - 1)) != 0).then_some(target.key)
        };
        Buttons {
            current: self.key,
            back: pick(0, back),
            forward: pick(1, forward),
        }
    }
}

impl State {
    /// User navigation alone creates visits. Repaints, changing the search
    /// and opening or canceling a review never consume a history entry.
    pub(super) fn handle(
        &mut self,
        screen: &mut Screen,
        intent: Intent,
    ) -> Result<(), &'static str> {
        let moving = matches!(
            intent,
            Intent::Browse { .. }
                | Intent::Follow { .. }
                | Intent::Notice { .. }
                | Intent::Request { .. }
                | Intent::Read { .. }
                | Intent::Worker { .. }
        );
        let old = if moving {
            Place::here(self, screen)
        } else {
            None
        };
        self.perform(screen, intent)?;
        if moving && self.review.is_none() && old != Place::here(self, screen) {
            let book = &mut screen.desktop_visits;
            book.pages[1].clear();
            if let Some(old) = old {
                book.leave(old, self.frame + 1, 0);
            } else {
                book.key = self.frame + 1;
            }
        }
        Ok(())
    }

    pub(super) fn travel(
        &mut self,
        screen: &mut Screen,
        frame: u64,
        forward: bool,
    ) -> Result<(), &'static str> {
        let view = self.check_frame(screen, frame)?;
        let target = if forward {
            view.visits.forward
        } else {
            view.visits.back
        }
        .ok_or("missing")?;
        let side = usize::from(forward);
        let pages = &screen.desktop_visits.pages[side];
        let at = pages
            .iter()
            .position(|p| p.key == target)
            .ok_or("missing")?;
        let here = Place::here(self, screen);
        pages[at].place.clone().open(self, screen)?;
        let book = &mut screen.desktop_visits;
        book.pages[side].truncate(at);
        if let Some(previous) = here {
            book.leave(previous, target, 1 - side);
        } else {
            book.key = target;
        }
        Ok(())
    }
}
