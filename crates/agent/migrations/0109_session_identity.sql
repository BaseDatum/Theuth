-- Design 248 §6.2: session role name and fixed spawn mission for the Attention inbox.
-- Node-local table (not in store::capture::ATTACHED): SESSIONS_WIRE_SCHEMA stays unchanged.
CREATE TABLE IF NOT EXISTS session_identity (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    role TEXT,
    mission TEXT
);
