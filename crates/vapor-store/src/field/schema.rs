// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

// The daemon compresses these at build time. The standalone binary runs
// the same migration without loading unrelated session tables.
concat!(
    include_str!("../field.sql"),
    "\n",
    include_str!("reservations.sql"),
    "\n",
    include_str!("status.sql"),
    "\n",
    include_str!("stats.sql"),
)
