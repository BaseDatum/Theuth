-- 243 D7: task execution graph columns on `tasks` (nullable; NULL = freeform).
-- Replicated under per-column LWW; no migration of existing rows.
ALTER TABLE tasks ADD COLUMN graph TEXT;
ALTER TABLE tasks ADD COLUMN stage TEXT;
ALTER TABLE tasks ADD COLUMN params_json TEXT;
ALTER TABLE tasks ADD COLUMN assign_json TEXT;
ALTER TABLE tasks ADD COLUMN rounds_json TEXT;
ALTER TABLE tasks ADD COLUMN tree_json TEXT;
