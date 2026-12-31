// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

//! CLI and in-place PTY swap wrapper for `vapor`.

mod command;
mod compat;
pub use command::run_from_env;
pub use command::{SummaryRoute, opencode_data};

// A test never asks the person's password store. See the dev-dependencies.
#[cfg(test)]
const _: () = assert!(vapor_os::secrets::TEST_BUILD);

pub mod approvals;
pub mod approve_hook;
pub mod autopilot;
mod below;
mod bug;
pub mod client;
mod client_questions;
pub mod completions;
pub mod daemon;
pub mod doctor;
mod embedded_text;
pub mod event_cli;
mod field;
mod followup;
mod guidance;
mod history_cli;
mod home_link;
mod host_facts;
pub mod host_tty;
mod http1;
pub mod land_cli;
mod launch_choice;
pub mod mission;
pub mod monitor_cli;
pub mod msg_cli;
pub mod notification_cli;
mod onboarding;
pub mod presence_cli;
pub mod prs_cli;
pub mod rex;
pub mod session_approval;
mod shared;
mod steering;
pub mod swap;
pub mod systemd;
mod telemetry;
pub mod title;
pub mod trail;
pub mod update_cli;
mod work;

pub use client::{DaemonEndpoint, LocalPoolStore, VaporClient};
pub use doctor::{DoctorReport, collect_doctor_report, format_doctor_report};
pub use rex::{RexEnv, find_rex_binary, is_inside_rex, rex_status_summary};
pub use swap::{PtySessionRunner, RunnerConfig, SessionOutcome};
