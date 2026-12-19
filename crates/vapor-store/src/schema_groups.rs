// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

// A single ordered list for the packer, decoder, and comparison with the SQL files.
// Only the runtime needs the optional scripts. Keep them out of the plugin host.
macro_rules! schema_groups {
    ($visit:ident) => {
        $visit!(shared, Shared,
            views => "session_views/paired.sql",
            notifications => "notifications/paired/schema.sql",
            selections => "selection_effects.sql",
            guards => "selection_effects/guards.sql",
        );
        $visit!(optional, Optional,
            calls => "digest_calls.sql",
            summaries => "automatic_summaries.sql",
            effects => "mission_effects.sql",
            inbox => "mission_effect_inbox.sql",
            shadow => "mission_shadow.sql",
            repair => "mission_shadow_repair.sql",
            memory => "field_memory/schema.sql",
            feedback => "field_memory/feedback.sql",
        );
    };
}
