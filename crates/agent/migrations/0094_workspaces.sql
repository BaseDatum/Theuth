-- Design 233: workspaces (saved lenses over project labels), workspace↔project memberships,
-- and workspace↔environment defaults. All three tables ride the stage-1 record replica
-- (per-column LWW, `Store::replicate_records`), mirroring `0074_prompt_suffixes.sql`:
-- single-column primary key plus `hlc TEXT`, no NOT NULL, UNIQUE, CHECK, or FK constraints.
-- Soft deletion only (`deleted_ms`, `present = 0`), never DELETE rows. None of these tables
-- is in the session capture log, so `SESSIONS_WIRE_SCHEMA` stays unchanged.

CREATE TABLE workspaces (
    id TEXT PRIMARY KEY,
    name TEXT,
    status TEXT,
    sort_key TEXT,
    color TEXT,
    icon TEXT,
    created_ms INTEGER,
    deleted_ms INTEGER,
    hlc TEXT
);

CREATE TABLE workspace_projects (
    id TEXT PRIMARY KEY,
    workspace_id TEXT,
    project TEXT,
    present INTEGER,
    hlc TEXT
);

CREATE TABLE workspace_environments (
    id TEXT PRIMARY KEY,
    workspace_id TEXT,
    env TEXT,
    mode TEXT,
    present INTEGER,
    hlc TEXT
);

CREATE INDEX idx_workspace_projects_ws ON workspace_projects (workspace_id);
CREATE INDEX idx_workspace_projects_proj ON workspace_projects (project);
CREATE INDEX idx_workspace_environments_ws ON workspace_environments (workspace_id);
