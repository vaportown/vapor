// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [sessions.reopen] The host sees a review and a link index, never an
//! operation with a caller-supplied session ID. Recheck the result after
//! the reader opens and again before using the ordinary Home request.
use super::{DesktopList, Screen, Which};
use crate::sessions;
use vapor_proto::home::{Place, Session};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reopen {
    pub session: Session,
    search: String,
}

impl Reopen {
    pub fn offer(screen: &Screen, session: &Session, list: &DesktopList<'_>) -> Option<Box<Self>> {
        if !matches!(
            sessions::path(session).enter(),
            Some(
                vapor_core::session_path::Destination::Continue
                    | vapor_core::session_path::Destination::Reopen
            )
        ) {
            return None;
        }
        let request = Self {
            session: session.clone(),
            search: list.words.to_owned(),
        };
        request.valid(screen, list).then(|| Box::new(request))
    }

    pub fn current(&self, screen: &Screen) -> bool {
        screen.parts[Which::Sessions as usize]
            .desktop_sessions(&screen.home)
            .is_some_and(|list| self.valid(screen, &list))
    }

    // Rendering reuses the ranked results. Only review and confirmation
    // need to ask for the current list again.
    fn valid(&self, screen: &Screen, list: &DesktopList<'_>) -> bool {
        let home = &screen.home;
        let s = &self.session;
        let mut matching = list.rows.iter().copied().filter(|r| r.id == s.id);
        let current = !list.waiting
            && self.search == list.words
            && matching.next() == Some(s)
            && matching.next().is_none()
            && home.session(&s.id).is_none_or(|live| live == s);
        let draft = screen.desktop_draft();
        let ready = screen.check_review(&draft).is_some()
            && draft.reply.is_none()
            && draft.answer.is_none()
            && screen
                .desktop_delivery
                .as_ref()
                .is_none_or(|t| !t.blocks_reopen());
        let personal = !s.id.is_empty() && s.mission.is_none() && s.place == Place::Nowhere;
        sessions::path(s).review(personal, ready, current).is_some()
    }
}
