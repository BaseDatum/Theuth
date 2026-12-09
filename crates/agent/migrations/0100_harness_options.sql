-- Cached last-known ACP configOptions and pending option changes recorded while
-- an external harness session is parked, cold, or not yet connected.
-- Node-local table (not in store::capture::ATTACHED): SESSIONS_WIRE_SCHEMA stays 96.
CREATE TABLE IF NOT EXISTS harness_options (
    session_id TEXT PRIMARY KEY,
    options_json TEXT NOT NULL DEFAULT '[]',
    pending_json TEXT NOT NULL DEFAULT '[]'
);
