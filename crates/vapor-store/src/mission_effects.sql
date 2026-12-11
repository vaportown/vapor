-- Copyright 2026 XTE Industries LLC
-- SPDX-License-Identifier: FSL-1.1-MIT

CREATE TABLE IF NOT EXISTS mission_effects (
    mission TEXT NOT NULL, key TEXT NOT NULL, claim INTEGER NOT NULL, step INTEGER NOT NULL,
    idx INTEGER NOT NULL, command TEXT NOT NULL, class TEXT NOT NULL, args TEXT NOT NULL,
    args_digest TEXT NOT NULL, grant_id TEXT NOT NULL, once_key TEXT, source TEXT NOT NULL,
    issuer TEXT NOT NULL, subject TEXT NOT NULL, state TEXT NOT NULL, result TEXT, reason TEXT,
    resolved_by TEXT, notify INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL,
    started_at INTEGER, settled_at INTEGER, target TEXT, generation INTEGER, prompt_ref TEXT, continues TEXT, next_attempt INTEGER NOT NULL DEFAULT 0, stop_closed INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(mission,key), UNIQUE(mission,claim,step,idx)
);
CREATE INDEX IF NOT EXISTS mission_effects_pending ON mission_effects(state,created)
    WHERE state IN ('planned','started','unknown');
CREATE INDEX IF NOT EXISTS mission_effects_subject ON mission_effects(mission,subject)
    WHERE state='unknown';
CREATE TABLE IF NOT EXISTS mission_once (
    mission TEXT NOT NULL, key TEXT NOT NULL, first_effect TEXT NOT NULL, at INTEGER NOT NULL,
    PRIMARY KEY(mission,key)
);
CREATE TABLE IF NOT EXISTS mission_requests (
    mission TEXT NOT NULL, issuer TEXT NOT NULL, request_id TEXT NOT NULL, command TEXT NOT NULL,
    args_digest TEXT NOT NULL, first_status INTEGER NOT NULL, first_answer TEXT NOT NULL,
    entry INTEGER, at INTEGER NOT NULL, PRIMARY KEY(mission,issuer,request_id)
);
CREATE INDEX IF NOT EXISTS mission_requests_entry ON mission_requests(mission,entry);
CREATE TABLE IF NOT EXISTS mission_timers (
    owner TEXT NOT NULL, kind TEXT NOT NULL, key TEXT NOT NULL, due INTEGER NOT NULL,
    every_secs INTEGER, body TEXT NOT NULL, subject TEXT, PRIMARY KEY(owner,kind,key)
);
CREATE INDEX IF NOT EXISTS mission_timers_due ON mission_timers(due);
CREATE TABLE IF NOT EXISTS mission_budgets (
    owner TEXT NOT NULL, budget_id TEXT NOT NULL, window_start INTEGER NOT NULL,
    limit_microfuel INTEGER, start_floor INTEGER NOT NULL DEFAULT 5000000 CHECK(start_floor>=0),
    spent INTEGER NOT NULL DEFAULT 0, reserved INTEGER NOT NULL DEFAULT 0,
    debt INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(owner,budget_id)
);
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

-- Until the actor observes the wrapper's answer, an older ordinary inbox sweep
-- must leave this request and its late-settle address intact.
CREATE TRIGGER IF NOT EXISTS mission_inbox_keep_unresolved BEFORE DELETE ON session_inbox
    WHEN OLD.requeue=0 AND EXISTS (
      SELECT 1 FROM mission_effects e WHERE e.state IN ('started','unknown')
        AND e.command='session.prompt@1' AND OLD.id='mission/'||e.mission||'#fx='||e.key)
    BEGIN SELECT RAISE(IGNORE); END;


-- A new step writes its own revision and its receipt in one transaction.
-- Once that step exists, later executor transitions invalidate any prepared
-- view of its effect, including a late observation after an unknown result.
CREATE TRIGGER IF NOT EXISTS mission_effect_changed AFTER UPDATE OF state,reason ON mission_effects
    WHEN (NEW.state IS NOT OLD.state OR NEW.reason IS NOT OLD.reason)
     AND EXISTS(SELECT 1 FROM mission_steps s WHERE s.mission=NEW.mission AND s.claim=NEW.claim AND s.step=NEW.step)
    BEGIN
        UPDATE mission_actors SET revision=revision+1,
            updated=max(updated,coalesce(NEW.settled_at,NEW.started_at,NEW.created))
        WHERE id=NEW.mission;
    END;

-- Shadow versions consult this view before removing an actor with its last
-- session record. An action may still be in flight, or a child or pending
-- command may still belong to the actor after that session disappears.
CREATE VIEW IF NOT EXISTS mission_history_holds AS
    SELECT mission FROM mission_effects WHERE state IN ('planned','started','unknown')
    UNION ALL SELECT mission FROM mission_children WHERE kind='mission' AND status NOT IN ('exited','handed')
    UNION ALL SELECT mission FROM mission_mailbox WHERE source='command' AND state IN ('pending','held')
    UNION ALL SELECT owner FROM mission_timers
    UNION ALL SELECT id FROM mission_actors WHERE json_extract(origin,'$.via')='mission';

-- First answers have their own 30-day minimum. Other private history ends
-- with an actor once no remaining work holds it.
CREATE TRIGGER IF NOT EXISTS mission_actor_retire_effects AFTER DELETE ON mission_actors BEGIN
    DELETE FROM mission_effects WHERE mission=OLD.id;
    DELETE FROM mission_once WHERE mission=OLD.id;
    DELETE FROM mission_timers WHERE owner=OLD.id;
    DELETE FROM mission_budget_entries WHERE owner=OLD.id;
    DELETE FROM mission_budgets WHERE owner=OLD.id;
END;

-- Host-owned consent for observing future turns. Intents have no dispatch state.
CREATE TABLE IF NOT EXISTS summary_policies (
    id TEXT PRIMARY KEY, host TEXT NOT NULL, record TEXT NOT NULL, settings TEXT NOT NULL,
    sid TEXT NOT NULL, after_turn INTEGER NOT NULL, expires INTEGER NOT NULL,
    created_seq INTEGER NOT NULL, granted_at INTEGER NOT NULL, due INTEGER NOT NULL DEFAULT 0, handled INTEGER NOT NULL DEFAULT 0,
    revoked INTEGER NOT NULL DEFAULT 0, tries INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL DEFAULT 0,
    queued INTEGER NOT NULL DEFAULT 0, checkpoint TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS one_active_summary_policy ON summary_policies(host,record) WHERE revoked=0;
CREATE TABLE IF NOT EXISTS summary_turn_intents (
    policy TEXT NOT NULL, turn INTEGER NOT NULL, exchange_id TEXT NOT NULL, source_revision TEXT NOT NULL,
    event_seq INTEGER NOT NULL, PRIMARY KEY(policy,turn), UNIQUE(policy,exchange_id)
);
CREATE TABLE IF NOT EXISTS summary_scope_exclusions (
    host TEXT NOT NULL, sid TEXT NOT NULL, PRIMARY KEY(host,sid)
);
