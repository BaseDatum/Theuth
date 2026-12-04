-- Batches parked because at least one change carries an HLC wall clock
-- further ahead than `now + MAX_SKEW`. They are NOT recorded in `outbox`
-- while parked, so `has_batch` stays false and peers' version-vector catch-up
-- will not skip them. Retried once local time catches up (7-day TTL).
CREATE TABLE IF NOT EXISTS skewed (
    origin      TEXT    NOT NULL,
    seq         INTEGER NOT NULL,
    max_wall_ms INTEGER NOT NULL,
    batch       BLOB    NOT NULL,
    parked_at   INTEGER NOT NULL,
    PRIMARY KEY (origin, seq)
);
CREATE INDEX IF NOT EXISTS idx_skewed_max_wall ON skewed (max_wall_ms);

-- Unknown-column values from peers running a newer schema, kept instead of
-- dropped so they land when this engine upgrades and re-attaches the table
-- (replayed through the normal per-column LWW path). Keeps only the highest
-- HLC per `(table_name, pk, column_name)`; bounded to 100k rows / 30 days.
CREATE TABLE IF NOT EXISTS stash (
    table_name  TEXT    NOT NULL,
    pk          TEXT    NOT NULL,
    column_name TEXT    NOT NULL,
    hlc         TEXT    NOT NULL,
    value       BLOB,
    stashed_at  INTEGER NOT NULL,
    PRIMARY KEY (table_name, pk, column_name)
);
CREATE INDEX IF NOT EXISTS idx_stash_table_col ON stash (table_name, column_name);
CREATE INDEX IF NOT EXISTS idx_stash_stashed_at ON stash (stashed_at);
