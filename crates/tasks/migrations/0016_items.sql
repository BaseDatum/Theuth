-- Items (the level above tasks): `items` and `item_events` ride `replica::attach`
-- (single-column primary key, nullable/defaulted data columns, `hlc TEXT`).
-- Tasks belong to at most one item via nullable `tasks.item`.

ALTER TABLE tasks ADD COLUMN item TEXT;
CREATE INDEX tasks_item ON tasks (item);

CREATE TABLE items (
    id              TEXT    PRIMARY KEY,       -- uuidv7
    project         TEXT,                      -- project label (NULL = unfiled)
    name            TEXT    NOT NULL DEFAULT '',
    outcome         TEXT    NOT NULL DEFAULT '',
    owner           TEXT    NOT NULL DEFAULT 'user', -- agent:<name> | user | system
    is_upkeep       INTEGER NOT NULL DEFAULT 0,
    task_order_json TEXT    NOT NULL DEFAULT '[]',
    created_ms      INTEGER NOT NULL DEFAULT 0,
    closed_ms       INTEGER,
    updated_ms      INTEGER NOT NULL DEFAULT 0,
    hlc             TEXT
);
CREATE INDEX items_project ON items (project);
CREATE INDEX items_upkeep_project ON items (project, is_upkeep);

CREATE TABLE item_events (
    id        TEXT    PRIMARY KEY,       -- uuidv7
    item      TEXT    NOT NULL DEFAULT '',
    kind      TEXT    NOT NULL DEFAULT '', -- created | updated | task_moved | closed | reopened
    task      TEXT,
    from_item TEXT,
    to_item   TEXT,
    actor     TEXT    NOT NULL DEFAULT '',
    at_ms     INTEGER NOT NULL DEFAULT 0,
    origin    TEXT,
    hlc       TEXT
);
CREATE INDEX item_events_item_hlc ON item_events (item, hlc, id);
