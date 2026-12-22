// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The count of missions, and the list it opens.

use crate::view::{Cx, Did, Key, Line, Part, Tap};
use vapor_proto::home::Home;

#[derive(Debug, Default)]
pub struct Missions {}

impl Part for Missions {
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
