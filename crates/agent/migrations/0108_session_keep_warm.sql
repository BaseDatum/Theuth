-- Per-session Anthropic 1-hour keep-warm ping state (task 01a25c7c-8688).
-- Node-local table (not in store::capture::ATTACHED): SESSIONS_WIRE_SCHEMA stays unchanged.
ALTER TABLE session_tail_cache ADD COLUMN idle_pings INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session_tail_cache ADD COLUMN last_ping_at TEXT;
ALTER TABLE session_tail_cache ADD COLUMN consecutive_ping_misses INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session_tail_cache ADD COLUMN keep_warm_disabled INTEGER NOT NULL DEFAULT 0;
