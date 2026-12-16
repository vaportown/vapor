-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

-- Installed only on a host that chooses automatic generation. A change of
-- authority fences every pending and in-flight read, even off then on in one second.
CREATE TABLE IF NOT EXISTS automatic_summaries (
    host TEXT PRIMARY KEY, epoch INTEGER NOT NULL, since INTEGER NOT NULL,
    source TEXT NOT NULL, daily INTEGER NOT NULL, per_turn INTEGER NOT NULL, cursor INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS automatic_summary_queue (
    host TEXT NOT NULL, task TEXT NOT NULL, seq INTEGER NOT NULL, due INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(host,task)
);
CREATE INDEX IF NOT EXISTS automatic_summary_due ON automatic_summary_queue(host,due,seq);
