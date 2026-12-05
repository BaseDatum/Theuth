-- Persist a remote subagent root's calling parent (session id and engine id)
-- so it survives restart, appears in SessionSummary, and replicates across the
-- mesh. `sessions` is replicated by the session log: SESSIONS_WIRE_SCHEMA
-- becomes 95.
ALTER TABLE sessions ADD COLUMN remote_parent_session TEXT;
ALTER TABLE sessions ADD COLUMN remote_parent_engine TEXT;
