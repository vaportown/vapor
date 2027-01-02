// Copyright 2027 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! [usage.actions] An account action originates in the same Usage menu
//! as a terminal press. Home keeps the snapshot, request and routing.
//! Only the review copy and a numbered link reach the native host.
use super::{Act, Home, HomeRequest, Login, LoginAct, Secs, projected_menu};
use std::collections::HashMap;
use vapor_proto::home::{Client, Rex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryKey {
    Login(usize),
    Add(Client),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recovery {
    pub(crate) key: RecoveryKey,
    pub(crate) subject: String,
    pub(crate) description: &'static str,
    pub(crate) action: &'static str,
    pub(super) request: HomeRequest,
    // Bind the slot, last reading and the login backing this name.
    // A different read calls for a fresh review.
    login: Option<Box<Login>>,
}

/// A menu borrows just one Home snapshot. An ambiguous name or ID
/// suppresses *both* links, even when its duplicate is on a later row.
/// Rebuild these indexes on confirmation as well as on display.
pub struct RecoveryMenu<'a> {
    home: &'a Home,
    now: Secs,
    ids: HashMap<&'a str, bool>,
    names: HashMap<(Client, &'a str), bool>,
}

impl<'a> RecoveryMenu<'a> {
    pub(super) fn new(home: &'a Home, now: Secs) -> Self {
        let mut ids = HashMap::new();
        let mut names = HashMap::new();
        for login in &home.usage.logins {
            ids.entry(login.id.as_str())
                .and_modify(|unique| *unique = false)
                .or_insert(true);
            names
                .entry((login.client, login.name.trim()))
                .and_modify(|unique| *unique = false)
                .or_insert(true);
        }
        Self {
            home,
            now,
            ids,
            names,
        }
    }

    pub(crate) fn offer(&self, key: RecoveryKey) -> Option<Recovery> {
        let home = self.home;
        let logins = &home.usage.logins;
        let index = match key {
            RecoveryKey::Login(index) => index,
            RecoveryKey::Add(client) => {
                if home.rex != Rex::Connected
                    || client.provider().is_none()
                    || logins.iter().any(|l| l.client == client)
                {
                    return None;
                }
                return Some(Recovery {
                    key,
                    subject: format!("Add a {} login", client.name()),
                    action: "Open sign-in",
                    description: "Vapor opens a Rex pane. Finish signing in there, then return to Usage to check the login.",
                    request: HomeRequest::AddLogin { client },
                    login: None,
                });
            }
        };
        let login = logins.get(index)?;
        if login.id.trim().is_empty()
            || login.name.trim().is_empty()
            || login.name.chars().any(|c| c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            || self.ids.get(login.id.as_str()) != Some(&true)
            || self.names.get(&(login.client, login.name.trim())) != Some(&true)
        {
            return None;
        }
        // Read again is always an explicit menu item. Other changes
        // (reset, default, sharing, removal) keep their terminal reviews.
        let actions = projected_menu(login, self.now)?;
        let (act, action, description) = match actions.first()? {
            Act::Do(LoginAct::SignInPrivately) if home.rex == Rex::Connected => (
                LoginAct::SignInPrivately,
                "Open private sign-in",
                "Finish signing in through Rex in a separate Antigravity folder. This keeps the shared sign-in available.",
            ),
            Act::Do(LoginAct::SignIn) if home.rex == Rex::Connected => (
                LoginAct::SignIn,
                "Open sign-in",
                "Vapor opens a Rex pane for this login. Finish signing in there, then check the current reading here.",
            ),
            _ if actions.contains(&Act::Do(LoginAct::ReadAgain)) => (
                LoginAct::ReadAgain,
                "Read again",
                "Vapor asks the local clients for fresh usage readings. This can contact their services.",
            ),
            _ => return None,
        };
        Some(Recovery {
            key,
            subject: format!("{}  ·  {}", login.client.name(), login.name),
            action,
            description,
            request: HomeRequest::Login {
                id: login.id.clone(),
                act,
            },
            login: Some(Box::new(login.clone())),
        })
    }
}

impl Recovery {
    pub(crate) fn link(&self) -> &'static str {
        match self.request {
            HomeRequest::Login {
                act: LoginAct::ReadAgain,
                ..
            } => "Review refresh…",
            HomeRequest::Login {
                act: LoginAct::SignInPrivately,
                ..
            } => "Review private sign-in…",
            _ => "Review sign-in…",
        }
    }
}
