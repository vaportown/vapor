// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! Keep targets private to Home. The window sends only a frame and a
//! reader action index. Neither the label nor copied text is a command.
use super::Screen;
use crate::markdown::{self, WebLink};
use std::sync::Arc;
use vapor_core::browser::Browser;
use vapor_proto::home::{Moment, MomentKind, Session};

pub(super) fn source(m: &Moment) -> bool {
    matches!(m.kind, MomentKind::Said | MomentKind::Update)
        && m.lines.is_empty()
        && !m.open
        && m.text.contains("://")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Address {
    session: String,
    started: u64,
    at: u64,
    text: Arc<str>,
    pub url: WebLink,
    pub label: &'static str,
}

impl Address {
    pub fn current(&self, screen: &Screen) -> bool {
        let home = &screen.home;
        screen.connected()
            && !screen.missed
            && screen.can_switch()
            && home
                .session(&self.session)
                .is_some_and(|s| s.started == self.started)
            && home.recent(&self.session).is_some_and(|recent| {
                recent
                    .moments
                    .iter()
                    .any(|m| m.at == self.at && m.text == self.text.as_ref() && source(m))
            })
    }

    pub fn open(&self, screen: &mut Screen, key: &str) -> Result<(), &'static str> {
        if !self.current(screen) {
            return Err("stale");
        }
        let number = screen.asked_so_far.checked_add(1).ok_or("busy")?;
        let mut browser = screen.browser_for(key);
        if !browser.begin(number) {
            return Err("busy");
        }
        screen.asked_so_far = number;
        screen.desktop_browser = Some((key.into(), browser));
        screen
            .effects
            .push(crate::screen::Effect::OpenLink(number, self.url.clone()));
        Ok(())
    }
}

impl Screen {
    pub(super) fn browser_for(&self, key: &str) -> Browser {
        self.desktop_browser
            .as_ref()
            .filter(|(owner, _)| owner == key)
            .map_or(Browser::Ready, |(_, browser)| *browser)
    }
}

// Extra controls have a per-page budget, independent of the source
// paragraphs. Even an enormous list of destinations remains selectable.
#[derive(Default)]
pub(super) struct Addresses {
    bytes: usize,
    shown: Vec<WebLink>,
}

impl Addresses {
    pub fn add(&mut self, session: &Session, at: u64, text: &str) -> Vec<Address> {
        // Give successive controls distinct names in the screen reader's
        // links list even when their short addresses look the same.
        const LABELS: [&str; 8] = [
            "Inspect link…",
            "Inspect link 2…",
            "Inspect link 3…",
            "Inspect link 4…",
            "Inspect link 5…",
            "Inspect link 6…",
            "Inspect link 7…",
            "Inspect link 8…",
        ];
        let room = LABELS.len().saturating_sub(self.shown.len());
        if room == 0 || text.len() > 64 * 1024 - self.bytes {
            return Vec::new();
        }
        self.bytes += text.len();
        let text: Arc<str> = text.into();
        let mut addresses = Vec::new();
        for url in markdown::addresses(&text, LABELS.len()) {
            if self.shown.contains(&url) {
                continue;
            }
            let label = LABELS[self.shown.len()];
            self.shown.push(url.clone());
            addresses.push(Address {
                session: session.id.clone(),
                started: session.started,
                at,
                text: text.clone(),
                url,
                label,
            });
            if addresses.len() == room {
                break;
            }
        }
        addresses
    }
}
