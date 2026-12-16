-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

CREATE TABLE IF NOT EXISTS mission_digest_calls (
    identity TEXT PRIMARY KEY, host TEXT NOT NULL, mission TEXT NOT NULL, effect TEXT NOT NULL,
    model TEXT NOT NULL, begun INTEGER NOT NULL, reserved INTEGER NOT NULL CHECK(reserved>0), amount INTEGER, basis TEXT,
    UNIQUE(mission,effect)
);
CREATE INDEX IF NOT EXISTS mission_digest_unpriced ON mission_digest_calls(host) WHERE amount IS NULL;
CREATE TABLE IF NOT EXISTS mission_budget_entries (
    seq INTEGER PRIMARY KEY, owner TEXT NOT NULL, budget_id TEXT NOT NULL, effect TEXT NOT NULL,
    movement TEXT NOT NULL, amount INTEGER NOT NULL, at INTEGER NOT NULL,
    UNIQUE(owner,budget_id,effect,movement)
);
