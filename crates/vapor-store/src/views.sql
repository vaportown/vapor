-- Retain the revision after removal to reject a delayed write against an old view.
CREATE TABLE IF NOT EXISTS home_views (
    subject TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    preview TEXT
);
