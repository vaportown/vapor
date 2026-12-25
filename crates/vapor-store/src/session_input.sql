-- What a person sends to a session, until its wrapper has typed it. The text goes away when it
-- is typed or taken back. Its receipt stays.
CREATE TABLE IF NOT EXISTS _vapor_session_input(
    host TEXT NOT NULL, request TEXT NOT NULL, subject TEXT NOT NULL,
    target TEXT NOT NULL, digest TEXT NOT NULL, expires INTEGER NOT NULL,
    phase TEXT NOT NULL, body TEXT, UNIQUE(host,request),
    CHECK ((phase='queued')=(body IS NOT NULL)));
CREATE INDEX IF NOT EXISTS input_waiting ON _vapor_session_input(subject)
    WHERE phase='queued';
