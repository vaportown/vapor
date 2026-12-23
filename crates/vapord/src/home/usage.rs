// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What is left on each login, the forecast, and login maintenance.

use super::{No, Reply};
use crate::state::DaemonState;
use vapor_core::ranking::reserve_holders;
use vapor_proto::home::{Client, LoginAct, Outlook, Usage};
use vapor_proto::{AccountId, AccountRecord};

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

/// The logins that hold the managers' reserve on this host, or `None` while no mission is
/// active and nothing is held back.
pub(crate) fn reserve<'a>(
    state: &DaemonState,
    accounts: impl Iterator<Item = &'a AccountRecord>,
    now: u64,
) -> Option<Vec<AccountId>> {
    if !mission_is_active(state) {
        return None;
    }
    let here = accounts.filter(|row| crate::trail::local_enrollment(row, state.host_id()));
    Some(reserve_holders(here, now))
}

// The lane that rebuilds missions answers this.
fn mission_is_active(_state: &DaemonState) -> bool {
    false
}
