-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

CREATE TABLE IF NOT EXISTS mission_actors (
    id TEXT PRIMARY KEY, name TEXT, parent TEXT NOT NULL, kept INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL, ending_since INTEGER, ending_outcome TEXT, outcome TEXT,
    outcome_reason TEXT, pause_reason TEXT, evolve_hold_until INTEGER, throttled_until INTEGER,
    revision INTEGER NOT NULL DEFAULT 0, step INTEGER NOT NULL DEFAULT 0,
    definition_hash TEXT NOT NULL, definition_owner_rev INTEGER NOT NULL DEFAULT 1,
    vocabulary INTEGER NOT NULL DEFAULT 1, state TEXT NOT NULL DEFAULT '{}', prompt_ref TEXT,
    project TEXT, summary TEXT, self_changes INTEGER NOT NULL DEFAULT 0, next_due INTEGER,
    claim INTEGER NOT NULL DEFAULT 1, claim_state TEXT NOT NULL DEFAULT 'held',
    origin_host TEXT NOT NULL, created INTEGER NOT NULL, updated INTEGER NOT NULL, ended_at INTEGER,
    title TEXT NOT NULL, title_source TEXT NOT NULL, origin TEXT NOT NULL, kept_at INTEGER, v1_ledger TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS mission_actor_live_name ON mission_actors(name) WHERE status <> 'ended';

CREATE TABLE IF NOT EXISTS mission_children (
    mission TEXT NOT NULL, name TEXT NOT NULL, child TEXT NOT NULL UNIQUE, kind TEXT NOT NULL,
    rule TEXT NOT NULL, restart TEXT NOT NULL DEFAULT 'temporary', max_restarts INTEGER NOT NULL DEFAULT 3,
    window_secs INTEGER NOT NULL DEFAULT 3600, restarts INTEGER NOT NULL DEFAULT 0, window_start INTEGER,
    deadline_at INTEGER, stall_secs INTEGER, generation INTEGER NOT NULL, status TEXT NOT NULL,
    exit_reason TEXT, pid INTEGER, start_fx TEXT, progress_at INTEGER, role TEXT NOT NULL, question INTEGER,
    PRIMARY KEY (mission, name)
);
CREATE TABLE IF NOT EXISTS mission_child_stays (
    seq INTEGER PRIMARY KEY, child TEXT NOT NULL, mission TEXT NOT NULL, name TEXT NOT NULL,
    from_log_seq INTEGER NOT NULL, generation INTEGER NOT NULL, joined_at INTEGER NOT NULL, joined_by TEXT NOT NULL, request_id TEXT,
    fuel_base INTEGER, to_log_seq INTEGER, left_at INTEGER, left_reason TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS mission_child_stay_open ON mission_child_stays(child) WHERE to_log_seq IS NULL;
CREATE INDEX IF NOT EXISTS mission_child_stay_by_mission ON mission_child_stays(mission,name,seq);
CREATE INDEX IF NOT EXISTS mission_child_stay_by_record ON mission_child_stays(child,from_log_seq);

CREATE TABLE IF NOT EXISTS mission_mailbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT, ready INTEGER NOT NULL DEFAULT 0, mission TEXT NOT NULL,
    lane TEXT NOT NULL, key TEXT NOT NULL, kind TEXT NOT NULL, source TEXT NOT NULL, issuer TEXT NOT NULL,
    log_seq INTEGER, subject TEXT NOT NULL, body TEXT NOT NULL, coalesce TEXT, count INTEGER NOT NULL DEFAULT 1,
    first_at INTEGER NOT NULL, last_at INTEGER NOT NULL, state TEXT NOT NULL DEFAULT 'pending',
    held_by TEXT, attempts INTEGER NOT NULL DEFAULT 0, step INTEGER, reason TEXT, UNIQUE(mission,key)
);
CREATE INDEX IF NOT EXISTS mission_mailbox_ready ON mission_mailbox(mission,lane,ready) WHERE state='pending';
CREATE INDEX IF NOT EXISTS mission_shadow_pending ON mission_mailbox(seq) WHERE state='pending';
CREATE TABLE IF NOT EXISTS mission_steps (
    mission TEXT NOT NULL, claim INTEGER NOT NULL, step INTEGER NOT NULL, entry INTEGER NOT NULL,
    entry_kind TEXT NOT NULL, entry_key TEXT NOT NULL, definition TEXT NOT NULL, scopes INTEGER,
    revision_before INTEGER NOT NULL, revision_after INTEGER NOT NULL, handler TEXT NOT NULL,
    rules TEXT NOT NULL DEFAULT '[]', state_patch TEXT NOT NULL DEFAULT '[]', note TEXT, outcome TEXT NOT NULL,
    took_us INTEGER NOT NULL, tx_us INTEGER NOT NULL, program_io TEXT, at INTEGER NOT NULL,
    PRIMARY KEY(mission,claim,step)
);
CREATE INDEX IF NOT EXISTS mission_steps_at ON mission_steps(mission,at);
CREATE TABLE IF NOT EXISTS mission_step_aborts (
    id INTEGER PRIMARY KEY, mission TEXT NOT NULL, claim INTEGER NOT NULL, step INTEGER, entry INTEGER NOT NULL,
    entry_kind TEXT NOT NULL, entry_key TEXT NOT NULL, definition TEXT NOT NULL, scopes INTEGER,
    revision_before INTEGER NOT NULL, revision_after INTEGER NOT NULL, handler TEXT NOT NULL,
    rules TEXT NOT NULL DEFAULT '[]', state_patch TEXT NOT NULL DEFAULT '[]', note TEXT, outcome TEXT NOT NULL,
    reason TEXT NOT NULL, took_us INTEGER NOT NULL, tx_us INTEGER NOT NULL, program_io TEXT, at INTEGER NOT NULL
);
