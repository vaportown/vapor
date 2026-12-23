// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What takes the place of usage until a login is set up.

use crate::view::{Cx, Did, Key, Line, Part, Tap};
use vapor_proto::home::{Home, Rex};

/// What keeps Vapor from opening sessions in Rex, and what the person does about it.
pub const fn rex_trouble(rex: Rex) -> Option<(&'static str, &'static str)> {
    match rex {
        Rex::Connected | Rex::Connecting => None,
        Rex::NotInstalled => Some((
            "Vapor opens each session in Rex, which isn't installed here.",
            "Get Rex from superlogical.com/rex",
        )),
        Rex::NotRunning => Some((
            "Vapor opens each session in Rex, which isn't running.",
            "Open Rex",
        )),
        Rex::TooOld => Some(("This Rex is too old for Vapor.", "Update Rex")),
    }
}

#[derive(Debug, Default)]
pub struct FirstRun {}

impl Part for FirstRun {
    fn lines(&self, _home: &Home, _cx: &Cx) -> Vec<Line> {
        Vec::new()
    }

    fn key(&mut self, _key: Key, _home: &Home, _cx: &Cx) -> Did {
        Did::Pass
    }

    fn tap(&mut self, _tap: &Tap, _home: &Home, _cx: &Cx) -> Did {
        Did::Pass
    }
}
