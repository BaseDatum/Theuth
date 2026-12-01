-- 42 (2026-12-01): per-device opt-out for Finished-class pushes
-- (EVENT_RESPONSE_READY / EVENT_TURN_FAILED); default 1 (deliver).
ALTER TABLE devices ADD COLUMN push_turns INTEGER NOT NULL DEFAULT 1;
