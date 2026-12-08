-- 245: frozen per-session profile loadouts and on-request group load event log.
-- Local tables (not on the replicated session log): SESSIONS_WIRE_SCHEMA stays unchanged.
CREATE TABLE IF NOT EXISTS session_loadouts (
    session_id TEXT PRIMARY KEY,
    loadout_json TEXT NOT NULL,
    frozen_at_ms INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS session_loadout_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    group_name TEXT NOT NULL,
    event_kind TEXT NOT NULL,
    loaded_at_ms INTEGER NOT NULL,
    detail TEXT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_loadout_events_session
    ON session_loadout_events (session_id, loaded_at_ms);
