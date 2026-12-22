// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Sessions in Rex's order, with their chapters.

use super::{No, Reply};
use crate::state::DaemonState;
use vapor_proto::home::{Chapter, Group, Session};

pub(crate) fn read(_state: &DaemonState) -> (Vec<Group>, Vec<Session>, Vec<Chapter>) {
    (Vec::new(), Vec::new(), Vec::new())
}

pub(crate) async fn find_closed(_state: &DaemonState, _words: String) -> Reply {
    Err(No::not_built())
}
