-- What the missions used, in the tokens that their clients wrote down. See used.rs.

-- The files that are read for a mission, and in the reader's own words, how far.
CREATE TABLE IF NOT EXISTS used_files (
    mission_id TEXT NOT NULL REFERENCES missions(id),
    path TEXT NOT NULL,
    since INTEGER NOT NULL,
    reader TEXT NOT NULL,
    PRIMARY KEY(mission_id, path)
) WITHOUT ROWID;
-- Every answer that counts already, so that its copies don't.
CREATE TABLE IF NOT EXISTS used_answers (
    id INTEGER PRIMARY KEY,
    day INTEGER NOT NULL,
    input INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    cache_write_hour INTEGER NOT NULL,
    output INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS used_answers_day ON used_answers(day);
-- The sums. `largest` is the most that one answer read, because a long context can cost more.
-- `unknown` counts the answers without numbers.
CREATE TABLE IF NOT EXISTS used_days (
    mission_id TEXT NOT NULL REFERENCES missions(id),
    day INTEGER NOT NULL,
    client TEXT NOT NULL,
    model TEXT NOT NULL,
    input INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    cache_write_hour INTEGER NOT NULL,
    output INTEGER NOT NULL,
    largest INTEGER NOT NULL,
    unknown INTEGER NOT NULL,
    PRIMARY KEY(mission_id, day, client, model)
) WITHOUT ROWID;
-- An archived mission with nothing left to read rests until its revision changes.
CREATE TABLE IF NOT EXISTS used_settled (
    mission_id TEXT PRIMARY KEY REFERENCES missions(id),
    revision INTEGER NOT NULL
) WITHOUT ROWID;
-- The letters of a mission's repository. They stay when its folder is gone.
CREATE TABLE IF NOT EXISTS mission_codes (
    mission_id TEXT PRIMARY KEY REFERENCES missions(id),
    folder TEXT NOT NULL,
    repository TEXT NOT NULL,
    code TEXT NOT NULL
) WITHOUT ROWID;
