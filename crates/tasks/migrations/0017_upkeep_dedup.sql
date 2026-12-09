-- Local redirect table recording retired duplicate Upkeep item ids -> surviving
-- winner id (01a25832), so late replicated tasks or item_events pointing at a
-- retired Upkeep id still re-point during `Store::dedup_upkeep_items`.
--
-- Deduplication itself runs in Rust (`Store::open` -> `Store::dedup_upkeep_items`)
-- so startup migration and replica convergence share one canonical-first winner
-- rule and merge `task_order_json`.
--
-- Intentionally omits a secondary UNIQUE index on `items(project) WHERE is_upkeep = 1`:
-- `replica::apply_row` replicates by primary key (`id`), so a secondary UNIQUE constraint
-- would cause incoming legacy random-id Upkeep rows from pre-fix peers to fail `INSERT`
-- (`skipped_insert = true`) instead of landing and converging via `Store::dedup_upkeep_items`.

CREATE TABLE IF NOT EXISTS upkeep_redirects (
    old_id TEXT PRIMARY KEY,
    new_id TEXT NOT NULL,
    CHECK (old_id <> new_id)
);
