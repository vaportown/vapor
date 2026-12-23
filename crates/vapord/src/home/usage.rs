// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! What is left on each login, the forecast, and login maintenance.

use super::{No, Reply};
use crate::state::DaemonState;
use vapor_proto::home::{Client, LoginAct, Outlook, Usage};
use vapor_proto::{AccountId, ProviderKind};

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

/// Where a manager's turn may run now.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // The missions call this once they start managers.
pub(crate) enum ManagerRoom {
    /// This login has room above the reserve.
    Free(AccountId),
    /// Only the reserve is left, and this login has it.
    Reserve(AccountId),
    /// Every login is empty until this time.
    Empty { until: Option<u64> },
}

/// Says that every login is empty, so that no manager starts before this is built.
#[allow(dead_code)]
pub(crate) async fn manager_room(
    _state: &DaemonState,
    _clients: &[ProviderKind],
    _avoid: &[AccountId],
) -> ManagerRoom {
    ManagerRoom::Empty { until: None }
}

/// Keeps a login that stopped a manager's turn at its limit out of use until it resets.
#[allow(dead_code)]
pub(crate) async fn manager_limit(_state: &DaemonState, _login: &AccountId) {}
