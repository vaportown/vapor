// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What is left on each login, the forecast, and login maintenance.

use super::{No, Reply};
use crate::state::DaemonState;
use vapor_proto::home::{Client, LoginAct, Outlook, Usage};

pub(crate) fn read(_state: &DaemonState) -> Usage {
    Usage {
        outlook: Outlook::NotSetUp,
        logins: Vec::new(),
    }
}

pub(crate) async fn act(_state: &DaemonState, _id: String, _act: LoginAct) -> Reply {
    Err(No::not_built())
}

/// Opens the sign-in that adds a login for `client`.
pub(crate) async fn add(_state: &DaemonState, _client: Client) -> Reply {
    Err(No::not_built())
}
