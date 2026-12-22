// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! Nothing here does anything. `command.rs`, `swap.rs`, and `vapor ask --forum` still call it
//! for passes of Missions from before 0.8, and it goes with those calls.
use crate::VaporClient;
use vapor_proto::missions::MissionLaunchContext;

const GONE: &str = "Missions from before 0.8 don't run in this version.";

pub async fn launch_context(
    _client: &VaporClient,
    _run: &str,
) -> Result<MissionLaunchContext, String> {
    Err(GONE.into())
}

pub fn wrapper_finished(_run: &str, _success: bool) -> Result<(), String> {
    Ok(())
}

pub async fn ask(
    _client: &VaporClient,
    _question: &str,
) -> Result<vapor_proto::ForumQuestion, String> {
    Err("Vapor Forum is gone. Run vapor ask --no-wait \"QUESTION\".".into())
}

pub(crate) fn reminder_submitted(_run: &str) -> std::io::Result<()> {
    Ok(())
}
