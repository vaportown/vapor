// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

pub mod activity;
pub mod approval;
#[cfg(feature = "blood")]
mod blood;
#[cfg(feature = "blood")]
pub use blood::{event_cursor, notification_step, reservation_batch, retained_prefix};
pub mod browser;
pub mod capacity;
pub mod choice;
pub mod codes;
pub mod completion;
#[allow(clippy::large_enum_variant)]
pub mod contracts;
pub mod dispatch;
pub mod exclusive_slot;
pub mod find;
pub mod followup;
pub mod forge;
pub mod health;
pub mod landing;
pub mod lease;
pub mod limits;
pub mod local_models;
pub mod messaging;
pub mod mission_routing;
pub mod missions;
pub mod monitors;
pub mod naming;
pub mod obligations;
pub mod order;
pub mod presentation;
pub mod project;
pub mod question;
pub mod quota_history;
pub mod ranking;
pub mod recording;
pub mod replacement;
pub mod reply_watch;
pub mod rotation;
pub mod script;
pub mod secrets;
pub mod session_path;
pub mod setup;
pub mod shepherd;
pub mod shepherd_sweep;
pub mod strength;
pub mod turn;
pub mod typed_input;
pub mod usage_outlook;
pub mod verification;
pub mod work;

pub use contracts::*;
pub use dispatch::extract_at_project;
pub use lease::{PoolLedger, RemoveAccountError};
pub use naming::{
    NameSignals, builtin_session_name, clean_terminal_title, strip_status_glyph, tidy_title,
};
pub use ranking::{RankKey, is_five_hour_demoted, rank_accounts, rank_key};
pub use rotation::InPlaceRotation;
