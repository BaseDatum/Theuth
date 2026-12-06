-- Persist the target mesh engine id on a remote subagent proxy row so
-- SessionSummary can expose (remote_session, remote_engine) for UI pairing
-- with the remote root, while local ACP harnesses keep both None.
-- `sessions` is replicated by the session log: SESSIONS_WIRE_SCHEMA becomes 96.
ALTER TABLE sessions ADD COLUMN remote_engine TEXT;
