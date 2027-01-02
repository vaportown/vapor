// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

/// In the order they run. Each one can run again on a database that has its tables.
pub const SCRIPTS: &[&str] = &[
    include_str!("schema.sql"),
    include_str!("session_input.sql"),
    include_str!("missions.sql"),
    include_str!("events.sql"),
    include_str!("landings.sql"),
    include_str!("notifications.sql"),
    include_str!("replies.sql"),
    include_str!("disk_watch.sql"),
    include_str!("reclaim.sql"),
    include_str!("definitions.sql"),
    include_str!("harness_health.sql"),
    include_str!("harness_quota_history.sql"),
    include_str!("session_limit_history.sql"),
    include_str!("usage_readings.sql"),
    include_str!("shepherd.sql"),
    include_str!("retired.sql"),
    include_str!("used.sql"),
    include_str!("mission_limits.sql"),
    include_str!("mission_auto_stop.sql"),
    include!("field/schema.rs"),
    include_str!("guidance.sql"),
    include_str!("verification.sql"),
    include_str!("work.sql"),
    include_str!("work/delivery.sql"),
    include_str!("peers.sql"),
    include_str!("monitors.sql"),
];
