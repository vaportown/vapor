// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

pub mod activity;
pub mod approval;
pub mod choice;
#[allow(clippy::large_enum_variant)]
pub mod contracts;
pub mod dispatch;
pub mod exclusive_slot;
pub mod followup;
pub mod forge;
pub mod fuel_governor;
pub mod health;
pub mod landing;
pub mod lease;
pub mod messaging;
pub mod mission_routing;
pub mod mission_row;
pub mod missions;
pub mod naming;
pub mod quota_history;
pub mod ranking;
pub mod rotation;
pub mod routing_config;
pub mod settings;
pub mod shepherd;
pub mod typed_input;
pub mod usage_outlook;

pub use contracts::*;
pub use dispatch::{
    DEFAULT_MAX_PANES_PER_WINDOW, ResolvedDispatch, RexBlockInfo, RexBlockSlot, RexSessionInfo,
    RexWindowInfo, RouteIntent, RoutePlacement, RoutePlan, SplitDirection, apply_route_override,
    classify_window_bucket, classify_window_bucket_with_config, extract_at_project, make_pane_slug,
    resolve_dispatch_with_config, route_dispatch, route_dispatch_with_config,
};
pub use lease::{PoolLedger, RemoveAccountError};
pub use naming::{
    NameSignals, builtin_session_name, clean_terminal_title, strip_status_glyph, tidy_title,
};
pub use ranking::{
    LimitContext, QuotaBucket, RankKey, decide_on_limit, is_five_hour_demoted, rank_accounts,
    rank_key,
};
pub use rotation::InPlaceRotation;
pub use routing_config::{RouteOverride, RoutingConfig, RoutingRule};
