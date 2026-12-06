-- Owner-wide UI settings (e.g. `ui.timezones`): one row per fixed setting key, replicated
-- last-writer-wins per column by the stage-1 record replica (`Store::replicate_records`),
-- mirroring `0074_prompt_suffixes.sql` and `0094_workspaces.sql`: single-column primary key
-- plus `hlc TEXT`, no NOT NULL, UNIQUE, CHECK, or FK constraints. Not in the session capture
-- log, so `SESSIONS_WIRE_SCHEMA` stays unchanged.
CREATE TABLE ui_settings (
    key TEXT PRIMARY KEY,
    value TEXT,
    hlc TEXT
);
