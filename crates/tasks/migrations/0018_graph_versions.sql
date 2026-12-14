-- Approved graph versions (243 D3) and pending draft proposals (243 D14).
-- `graph_versions` rides `replica::attach` (single-column primary key,
-- defaulted/nullable data columns, `hlc TEXT`). `id` is `<name>@<version>`.

CREATE TABLE graph_versions (
    id          TEXT    PRIMARY KEY,          -- `<name>@<version>`
    name        TEXT    NOT NULL DEFAULT '',
    version     INTEGER NOT NULL DEFAULT 0,
    sha256      TEXT    NOT NULL DEFAULT '',
    text        TEXT    NOT NULL DEFAULT '',
    approved_by TEXT    NOT NULL DEFAULT '',
    approved_ms INTEGER NOT NULL DEFAULT 0,
    hlc         TEXT
);
CREATE INDEX graph_versions_name_ver ON graph_versions (name, version);

-- Local-only tracking of agent-proposed graph approval tasks (`Approve graph <name>`),
-- so `graphs.approve` closes the task `done` and `graphs.discard` cancels it (243 D14).
CREATE TABLE graph_proposals (
    name        TEXT    PRIMARY KEY,
    proposed_by TEXT    NOT NULL,
    task_id     TEXT    NOT NULL,
    created_ms  INTEGER NOT NULL
);
