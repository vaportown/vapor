// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Run a fresh Antigravity agent with no tools for one turn. Version 1.6.3 lists
//! every tool in the program at startup. Check the agent, model, folder, and
//! permission mode before sending input. Stop the group and discard the turn
//! as soon as the stream reports an unexpected step. A single worker removes
//! summary, manager, and review conversations after the client exits, even on failure.

mod exchange;
pub(crate) mod forget;
mod reply;
pub(crate) use reply::initialize;
#[cfg(test)]
mod tests;

use super::{Attempt, Input};
use crate::mission_routing::ModelRoute;
use std::{ffi::OsStr, fs, io, path::Path, process::Command};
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

/// Without an agent of its own it would search the web and start other agents, which no rule
/// here can stop. The rules are for what a later version may add. Paid credits stay unused.
const SETTINGS: &str = r#"{"agentMode":"","toolPermission":"strict","useG1Credits":false,"allowNonWorkspaceAccess":false,"permissions":{"deny":["read_file(*)","write_file(*)","command(*)","read_url(*)","execute_url(*)","download_url(*)","mcp(*)"]}}"#;

pub(crate) fn agent(
    command: &mut Command,
    work: &Path,
    name: &str,
    model: impl IntoIterator<Item = impl AsRef<OsStr>>,
    description: &str,
    instruction: &str,
) -> io::Result<()> {
    let agents = work.join(".agents/agents");
    fs::create_dir_all(&agents)?;
    let definition = format!(
        r#"---
name: {name}
description: "{description}"
mainAgent: true
subagent: false
excludeDefaultComponents: true
tools: []
mcpServers: []
model: inherit
commandExecutionPolicy: "off"
---

{instruction}
"#
    );
    fs::write(agents.join(format!("{name}.md")), definition)?;
    command
        .current_dir(work)
        .args(["--no-server", "--sandbox", "--disable-slash-commands"])
        .args(["--agent", name])
        .args(model)
        .args(["--settings", SETTINGS])
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ]);
    Ok(())
}
