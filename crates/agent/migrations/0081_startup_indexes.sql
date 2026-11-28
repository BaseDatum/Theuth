-- Startup & replication query indexes + local-only metadata table.
-- Indexes and local_meta only: does NOT alter replicated table columns or SESSIONS_WIRE_SCHEMA.

CREATE INDEX IF NOT EXISTS model_calls_open
    ON model_calls(status, owner_id)
    WHERE status IN ('pending', 'dispatched');

-- Redundant prefix of model_calls_created(owner_id, created_at).
DROP INDEX IF EXISTS model_calls_owner;

CREATE INDEX IF NOT EXISTS session_log_hlc
    ON session_log(hlc);

CREATE INDEX IF NOT EXISTS session_log_orphans
    ON session_log(hlc)
    WHERE orphaned = 1;

CREATE INDEX IF NOT EXISTS endless_nodes_l0
    ON endless_nodes(session_id)
    WHERE l = 0;

CREATE INDEX IF NOT EXISTS sessions_unowned
    ON sessions(id)
    WHERE owner = '';

CREATE INDEX IF NOT EXISTS peer_exchanges_history
    ON peer_exchanges(recipient_session, history_seq)
    WHERE history_seq IS NOT NULL;

CREATE TABLE IF NOT EXISTS local_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
