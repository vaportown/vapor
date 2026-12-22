// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

//! CLI and in-place PTY swap wrapper for `vapor`.

mod command;
mod compat;
mod mission_panel;
mod rex_panel;
mod summary_panel;
mod terminal_reads;
pub use command::run_from_env;

pub mod approvals;
pub mod approve_hook;
pub mod attention_cli;
pub mod autopilot;
mod backup_cli;
mod checkpoint_reminder;
pub mod client;
pub mod cloud;
pub mod completions;
pub mod connection_cli;
pub mod daemon;
pub mod doctor;
mod embedded_text;
pub mod event_cli;
mod field_cli;
mod field_fuel_cli;
mod file_cli;
mod followup;
mod fuel_view;
mod health;
mod history_cli;
mod home_link;
mod host_facts;
mod host_health;
pub mod host_tty;
mod http1;
pub mod land_cli;
mod launch_choice;
mod media;
pub mod mission;
pub mod mission_checkpoint;
pub mod msg_cli;
pub mod notification_cli;
mod onboarding;
mod panel;
pub mod plugin_scaffold;
pub mod presence_cli;
pub mod prs_cli;
pub mod rex;
pub mod session_approval;
mod sessions_view;
mod shared;
mod steering;
pub mod surface_session;
pub mod swap;
mod sync_cli;
pub mod systemd;
mod telemetry;
pub mod title;
pub mod trail;
pub mod trigger_cli;
pub mod update_cli;
mod workflow_cli;

pub use client::{DaemonEndpoint, LocalPoolStore, VaporClient};
pub use doctor::{DoctorReport, collect_doctor_report, format_doctor_report};
pub use rex::{RexEnv, find_rex_binary, is_inside_rex, open_url_via_rex, rex_status_summary};
pub use swap::{PtySessionRunner, RunnerConfig, SessionOutcome};
