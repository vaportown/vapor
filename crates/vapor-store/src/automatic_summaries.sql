-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: MIT

-- Installed only on a host that chooses automatic generation. A change of
-- authority fences every pending and in-flight read, even off then on in one second.
CREATE TABLE IF NOT EXISTS automatic_summaries (
    host TEXT PRIMARY KEY, epoch INTEGER NOT NULL, since INTEGER NOT NULL,
    source TEXT NOT NULL, daily INTEGER NOT NULL, per_turn INTEGER NOT NULL, cursor INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS automatic_summary_queue (
    host TEXT NOT NULL, task TEXT NOT NULL, seq INTEGER NOT NULL, due INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0, queued INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(host,task)
);
CREATE INDEX IF NOT EXISTS automatic_summary_due ON automatic_summary_queue(host,due,seq);

-- A custom selection uses a source sentinel in the original table. A host
-- without selector support must decline to send work after a downgrade.
CREATE TABLE IF NOT EXISTS automatic_summary_options (
    host TEXT PRIMARY KEY, epoch INTEGER NOT NULL, scope TEXT NOT NULL,
    model TEXT NOT NULL, effort TEXT NOT NULL,
    last_generated INTEGER NOT NULL DEFAULT 0, last_issue TEXT NOT NULL DEFAULT ''
);

-- Destinations require the same revision as the source. The session screen
-- keeps source 'all' so 0.7.85 can use Claude without reading the new list.
CREATE TABLE IF NOT EXISTS automatic_summary_fallbacks (
    host TEXT PRIMARY KEY, epoch INTEGER NOT NULL, destinations TEXT NOT NULL
);

-- Extra sources need their own consent. A reader that knows only the
-- three original sources ignores this table. A write from such a reader
-- advances the policy epoch, invalidating the grant.
CREATE TABLE IF NOT EXISTS automatic_summary_inputs (
    host TEXT PRIMARY KEY, epoch INTEGER NOT NULL, provider TEXT NOT NULL
);

-- Check only this host's current UTC day when an event wakes the worker.
CREATE INDEX IF NOT EXISTS automatic_summary_allowance
    ON mission_digest_calls(host,begun,amount,reserved)
    WHERE mission='automatic-summaries';
