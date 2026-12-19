-- The owner's per-session switch letting this session's subagents get broader tools (profile
-- and risk ceiling) than the session itself. Absent row = off. Written only by an owner press.
-- Node-local table (not in store::capture::ATTACHED): SESSIONS_WIRE_SCHEMA stays unchanged.
CREATE TABLE IF NOT EXISTS session_subagent_exceed (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE
);
