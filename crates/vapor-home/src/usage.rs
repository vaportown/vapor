// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! The forecast line and the logins under it.

use crate::view::{Cx, Did, Key, Line, Part, Tap};
use vapor_proto::home::Home;

#[derive(Debug, Default)]
pub struct Usage {}

impl Part for Usage {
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
