// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// Shared by the build script and the byte-for-byte migration test.
pub const STAGES: [&[&str]; 9] = [
    &[include_str!("schema.sql")],
    &[include_str!("forum_clocks.sql")],
    &[
        include_str!("forum_quotes.sql"),
        include_str!("forum_claims/receipts.sql"),
    ],
    // Both the initial migration and an upload schema upgrade use these.
    &[include_str!("replication/queue.sql")],
    &[include_str!("forum_answers.sql")],
    &[
        include_str!("session_views.sql"),
        include_str!("missions.sql"),
    ],
    &[
        include_str!("fuel_views.sql"),
        include_str!("fuel_field.sql"),
        include_str!("events.sql"),
        include_str!("triggers.sql"),
        include_str!("landings.sql"),
    ],
    &[
        include_str!("notifications.sql"),
        include_str!("missions/request_wait.sql"),
        include_str!("definitions.sql"),
        include_str!("harness_health.sql"),
        include_str!("harness_quota_history.sql"),
        include_str!("usage_readings.sql"),
        include_str!("shepherd.sql"),
    ],
    // Only a store that adopts upload review installs these rules.
    &[include_str!("replication/uploads.sql")],
];
