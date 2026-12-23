// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run a fresh Antigravity agent with no tools for one turn. Version 1.6.3 lists
//! every tool in the program at startup. Check the agent, model, folder, and
//! permission mode before sending input. Stop the group and discard the turn
//! as soon as the stream reports an unexpected step. A single worker removes
//! saved summary conversations after the client exits, even on failure.

mod exchange;
mod forget;
mod reply;
#[cfg(test)]
mod tests;

use super::{Attempt, Input};
use crate::mission_routing::ModelRoute;
use vapor_proto::AccountRecord;

const UNAVAILABLE: &str = "No qualified digest harness";

pub(crate) fn eligible(
    account: &AccountRecord,
    route: &ModelRoute,
    reserved_microfuel: u64,
) -> bool {
    check(account, route, reserved_microfuel, None, || false).is_ok()
}

pub(crate) fn run(
    account: &AccountRecord,
    route: &ModelRoute,
    reserved_microfuel: u64,
    input: &Input<'_>,
    authorize: impl crate::digest::Authorization,
) -> Result<Attempt, &'static str> {
    check(account, route, reserved_microfuel, Some(input), authorize)?.ok_or(UNAVAILABLE)
}

fn check(
    account: &AccountRecord,
    route: &ModelRoute,
    reserved_microfuel: u64,
    input: Option<&Input<'_>>,
    authorize: impl crate::digest::Authorization,
) -> Result<Option<Attempt>, &'static str> {
    let home = std::env::var_os("HOME").ok_or(UNAVAILABLE)?;
    let helper = exchange::Helper::prepare(account, route, reserved_microfuel, home.as_ref())
        .ok_or(UNAVAILABLE)?;
    helper
        .execute(input, authorize)
        .ok_or("The digest harness did not return a verified result")
}
