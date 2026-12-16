-- Record Anthropic 5-minute and 1-hour ephemeral cache write token counts
-- separately while keeping `cache_write_tokens` as the total across all writes.
-- Additive, nullable, no backfill: existing rows stay NULL and keep their pricing.
-- `model_calls` is replicated by the session log: SESSIONS_WIRE_SCHEMA becomes 106.
ALTER TABLE model_calls ADD COLUMN cache_write_5m_tokens INTEGER NULL;
ALTER TABLE model_calls ADD COLUMN cache_write_1h_tokens INTEGER NULL;
