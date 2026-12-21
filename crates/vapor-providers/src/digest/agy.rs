// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! A fresh, named Antigravity agent for one turn. Workspace isolation and
//! permission rules alone do not remove tools. Verify the actual tool list
//! before writing anything, both at admission and again on the live process.

mod exchange;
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
