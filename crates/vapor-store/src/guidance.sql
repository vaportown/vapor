-- The empty project represents all projects. Keep the revision after
-- revocation so that a late edit cannot recreate an old instruction.
CREATE TABLE IF NOT EXISTS guidance (
    project TEXT NOT NULL,
    topic TEXT NOT NULL,
    revision INTEGER NOT NULL,
    instruction TEXT NOT NULL,
    PRIMARY KEY(project,topic)
) WITHOUT ROWID;
