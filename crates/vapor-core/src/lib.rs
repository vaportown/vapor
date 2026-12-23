// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

pub mod activity;
pub mod approval;
pub mod choice;
#[allow(clippy::large_enum_variant)]
pub mod contracts;
pub mod dispatch;
pub mod exclusive_slot;
pub mod find;
pub mod followup;
pub mod forge;
pub mod fuel_governor;
pub mod health;
pub mod landing;
pub mod lease;
pub mod messaging;
pub mod mission_routing;
pub mod missions;
pub mod naming;
pub mod quota_history;
pub mod ranking;
pub mod rotation;
pub mod settings;
pub mod shepherd;
pub mod typed_input;
pub mod usage_outlook;

pub use contracts::*;
pub use dispatch::{RexSessionInfo, RexWindowInfo, RoutePlacement, RoutePlan, extract_at_project};
pub use lease::{PoolLedger, RemoveAccountError};
pub use naming::{
    NameSignals, builtin_session_name, clean_terminal_title, strip_status_glyph, tidy_title,
};
pub use ranking::{
    LimitContext, RankKey, decide_on_limit, is_five_hour_demoted, rank_accounts, rank_key,
};
pub use rotation::InPlaceRotation;
