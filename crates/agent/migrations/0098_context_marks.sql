-- Model-directed context trim/pin marks and per-call trim instrumentation.
-- Node-local tables (not in store::capture::ATTACHED): SESSIONS_WIRE_SCHEMA stays 96.

CREATE TABLE IF NOT EXISTS session_context_marks (
    session_id TEXT NOT NULL,
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    target_kind TEXT NOT NULL,
    target_key TEXT NOT NULL,
    seq_from INTEGER,
    seq_to INTEGER,
    why TEXT NOT NULL,
    applied INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_session_context_marks_session
    ON session_context_marks (session_id, applied, id);

CREATE TABLE IF NOT EXISTS session_trimmed_ranges (
    session_id TEXT NOT NULL,
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    seq_from INTEGER NOT NULL,
    seq_to INTEGER NOT NULL,
    why TEXT NOT NULL,
    mode TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_session_trimmed_ranges_session
    ON session_trimmed_ranges (session_id, seq_from, seq_to);

CREATE TABLE IF NOT EXISTS call_trim_metrics (
    call_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    tokens_with_marks INTEGER NOT NULL,
    tokens_without_marks INTEGER NOT NULL,
    cost_with_marks_nanos INTEGER,
    cost_without_marks_nanos INTEGER,
    trim_mode TEXT NOT NULL,
    regret_reads INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_call_trim_metrics_session
    ON call_trim_metrics (session_id, created_at);
