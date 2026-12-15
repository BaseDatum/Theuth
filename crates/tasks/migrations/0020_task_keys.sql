-- Human-readable task and item keys (01a25b20-f612):
-- - `tasks.key` and `items.key` share one per-project `<KEY>-<n>` sequence (nullable for
--   `replica::attach`).
-- - `project_keys`: per-project key and monotonic high-water counter (single-column PK,
--   defaulted columns, `hlc TEXT` for `replica::attach`; `next_num` uses MAX-wins merge
--   policy so deleted numbers are never reused across the mesh).
-- - `key_aliases`: old keys preserved when a task or item moves between projects
--   (single-column PK, defaulted columns, `hlc TEXT` for `replica::attach`).

ALTER TABLE tasks ADD COLUMN key TEXT;
CREATE INDEX tasks_key ON tasks (key);

ALTER TABLE items ADD COLUMN key TEXT;
CREATE INDEX items_key ON items (key);

CREATE TABLE project_keys (
    project    TEXT    PRIMARY KEY,
    key        TEXT    NOT NULL DEFAULT '',
    next_num   INTEGER NOT NULL DEFAULT 1,
    updated_ms INTEGER NOT NULL DEFAULT 0,
    hlc        TEXT
);

CREATE TABLE key_aliases (
    key        TEXT    PRIMARY KEY,
    kind       TEXT    NOT NULL DEFAULT 'task',
    target_id  TEXT    NOT NULL DEFAULT '',
    created_ms INTEGER NOT NULL DEFAULT 0,
    hlc        TEXT
);
CREATE INDEX key_aliases_target ON key_aliases (kind, target_id);
