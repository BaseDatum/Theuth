-- 238: Desk streams — stream lineage columns on `sessions` and node-local
-- item-level desk ledger tables (`desk_ledger_items`, `desk_ledger_meta`).

ALTER TABLE sessions ADD COLUMN stream_of TEXT REFERENCES sessions(id);
ALTER TABLE sessions ADD COLUMN stream_fork_seq INTEGER;
CREATE INDEX IF NOT EXISTS sessions_stream_of
    ON sessions (stream_of) WHERE stream_of IS NOT NULL;

CREATE TABLE desk_ledger_items (
    desk_id TEXT NOT NULL,
    item_id TEXT NOT NULL,
    section TEXT NOT NULL,
    text TEXT NOT NULL,
    state TEXT NOT NULL,
    unit INTEGER,
    created INTEGER NOT NULL,
    closed INTEGER,
    todo INTEGER NOT NULL DEFAULT 0,
    stream TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (desk_id, item_id)
);
CREATE INDEX IF NOT EXISTS desk_ledger_items_desk
    ON desk_ledger_items (desk_id, state);

CREATE TABLE desk_ledger_meta (
    desk_id TEXT PRIMARY KEY NOT NULL,
    next_id INTEGER NOT NULL DEFAULT 0,
    artefacts_json TEXT NOT NULL DEFAULT '[]',
    suggested_json TEXT NOT NULL DEFAULT '[]',
    scanned INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);
