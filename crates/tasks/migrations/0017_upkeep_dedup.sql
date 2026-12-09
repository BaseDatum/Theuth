-- De-duplicate any pre-existing per-project built-in Upkeep items (01a25832):
-- keep the oldest `(created_ms ASC, id ASC)` per project (including unfiled
-- `project IS NULL`), re-point `tasks.item` and `item_events` references from
-- losers to the winner, record redirects in local `upkeep_redirects` so late
-- replicated tasks pointing at a retired Upkeep id still re-point, and delete
-- the duplicate loser rows.
--
-- Intentionally omits a secondary UNIQUE index on `items(project) WHERE is_upkeep = 1`:
-- `replica::apply_row` replicates by primary key (`id`), so a secondary UNIQUE constraint
-- would cause incoming legacy random-id Upkeep rows from pre-fix peers to fail `INSERT`
-- (`skipped_insert = true`) instead of landing and converging via `Store::dedup_upkeep_items`.

CREATE TABLE IF NOT EXISTS upkeep_redirects (
    old_id TEXT PRIMARY KEY,
    new_id TEXT NOT NULL
);

INSERT OR REPLACE INTO upkeep_redirects (old_id, new_id)
SELECT ranked.id, ranked.winner_id
FROM (
    SELECT
        id,
        FIRST_VALUE(id) OVER (
            PARTITION BY (project IS NULL), project
            ORDER BY created_ms ASC, id ASC
        ) AS winner_id
    FROM items
    WHERE is_upkeep = 1
) AS ranked
WHERE ranked.id <> ranked.winner_id;

UPDATE tasks
SET item = (SELECT new_id FROM upkeep_redirects WHERE old_id = tasks.item)
WHERE item IN (SELECT old_id FROM upkeep_redirects);

UPDATE item_events
SET item = (SELECT new_id FROM upkeep_redirects WHERE old_id = item_events.item)
WHERE item IN (SELECT old_id FROM upkeep_redirects);

UPDATE item_events
SET from_item = (SELECT new_id FROM upkeep_redirects WHERE old_id = item_events.from_item)
WHERE from_item IN (SELECT old_id FROM upkeep_redirects);

UPDATE item_events
SET to_item = (SELECT new_id FROM upkeep_redirects WHERE old_id = item_events.to_item)
WHERE to_item IN (SELECT old_id FROM upkeep_redirects);

DELETE FROM items
WHERE id IN (SELECT old_id FROM upkeep_redirects);
