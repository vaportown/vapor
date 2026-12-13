// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

pub mod activity;
pub mod approval;
#[allow(clippy::large_enum_variant)]
pub mod contracts;
pub mod dispatch;
pub mod exclusive_slot;
pub mod forge;
pub mod fuel_governor;
pub mod health;
pub mod landing;
pub mod lease;
pub mod loop_detect;
pub mod messaging;
pub mod mission_routing;
pub mod mission_row;
pub mod naming;
pub mod ranking;
pub mod rotation;
pub mod routing_config;
pub mod settings;
pub mod shepherd;
pub mod stream_timeout;
pub mod typed_input;

pub use contracts::*;
pub use dispatch::{
    DEFAULT_MAX_PANES_PER_WINDOW, ResolvedDispatch, RexBlockInfo, RexBlockSlot, RexSessionInfo,
    RexWindowInfo, RouteIntent, RoutePlacement, RoutePlan, SplitDirection, apply_route_override,
    classify_window_bucket, classify_window_bucket_with_config, extract_at_project, make_pane_slug,
    resolve_dispatch_with_config, route_dispatch, route_dispatch_with_config,
};
pub use lease::{PoolLedger, RemoveAccountError};
pub use loop_detect::{
    DEFAULT_LOOP_MAX_REPEATS, DEFAULT_LOOP_WINDOW_SIZE, LoopDetectPolicy, LoopDetectPolicyError,
    LoopDetection, LoopDetector, StepSignature, ToolCallStep, ToolResultStatus,
};
pub use naming::{
    NameSignals, builtin_session_name, clean_terminal_title, strip_status_glyph, tidy_title,
};
pub use ranking::{
    LimitContext, QuotaBucket, RankKey, decide_on_limit, is_five_hour_demoted, rank_accounts,
    rank_key,
};
pub use rotation::InPlaceRotation;
pub use routing_config::{RouteOverride, RoutingConfig, RoutingRule};
pub use stream_timeout::{StreamTimeoutError, StreamTimeoutKind};
