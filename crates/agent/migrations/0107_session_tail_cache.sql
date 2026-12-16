-- Per-session Anthropic conversation-tail cache tier state (task 01a25c7c-51e0).
-- Node-local table (not in store::capture::ATTACHED): SESSIONS_WIRE_SCHEMA stays unchanged.
CREATE TABLE IF NOT EXISTS session_tail_cache (
    session_id TEXT PRIMARY KEY,
    promoted INTEGER NOT NULL DEFAULT 0,
    last_started_at TEXT,
    last_prompt_tokens INTEGER
);
