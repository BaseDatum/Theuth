-- Design doc 234: terminal history as a first-class, searchable record.
-- `terminal_records` and `terminal_commands` ride `replica::attach` in
-- `Store::replicate_records()` (single-column TEXT PK + `hlc TEXT`), NOT
-- `capture::ATTACHED` (owner terminals have session_id = NULL).
-- `terminal_history_fts` is strictly engine-local and rebuilt locally on
-- local writes and peer replica batches.

CREATE TABLE terminal_records (
    id                    TEXT    PRIMARY KEY,       -- 26-char Crockford Base32 ULID
    kind                  TEXT    NOT NULL,          -- agent_pty | owner_pty | shell_job
    engine                TEXT    NOT NULL DEFAULT '',
    session_id            TEXT,                      -- NULL for owner_pty
    job_id                TEXT,                      -- e.g. j3, main
    call_id               TEXT,
    name                  TEXT,
    command               TEXT    NOT NULL,
    cwd                   TEXT    NOT NULL DEFAULT '',
    last_cwd              TEXT,
    state                 TEXT    NOT NULL,          -- running | settled | lost
    exit                  TEXT,                      -- exited <n> | timeout | killed | lost
    exit_code             INTEGER,
    started_ms            INTEGER NOT NULL,
    ended_ms              INTEGER,
    rows                  INTEGER,
    cols                  INTEGER,
    agent_visible         INTEGER NOT NULL DEFAULT 0,
    visible_sessions_json TEXT    NOT NULL DEFAULT '[]',
    pinned                INTEGER NOT NULL DEFAULT 0,
    has_shell_integration INTEGER NOT NULL DEFAULT 0,
    total_raw_bytes       INTEGER NOT NULL DEFAULT 0,
    total_plain_bytes     INTEGER NOT NULL DEFAULT 0,
    raw_truncated_bytes   INTEGER NOT NULL DEFAULT 0,
    raw_head_bytes        INTEGER NOT NULL DEFAULT 0,
    raw_compressed        INTEGER NOT NULL DEFAULT 0,
    disk_bytes            INTEGER NOT NULL DEFAULT 0,
    plain_summary         TEXT    NOT NULL DEFAULT '',
    updated_ms            INTEGER NOT NULL,
    hlc                   TEXT
);

CREATE INDEX idx_terminal_records_started
    ON terminal_records (started_ms DESC, id DESC);
CREATE INDEX idx_terminal_records_session_job
    ON terminal_records (session_id, job_id)
    WHERE session_id IS NOT NULL;
CREATE INDEX idx_terminal_records_gc
    ON terminal_records (engine, pinned, state, COALESCE(ended_ms, started_ms) ASC, id ASC);
CREATE INDEX idx_terminal_records_agent_visible
    ON terminal_records (agent_visible, started_ms DESC);

CREATE TABLE terminal_commands (
    id             TEXT    PRIMARY KEY,              -- 26-char Crockford Base32 ULID
    terminal_id    TEXT    NOT NULL,                 -- logical FK to terminal_records(id); no REFERENCES so replica::apply alphabetical order succeeds
    seq            INTEGER NOT NULL,
    command_text   TEXT,
    cwd            TEXT,
    exit_code      INTEGER,
    started_ms     INTEGER NOT NULL,
    ended_ms       INTEGER,
    raw_start      INTEGER NOT NULL DEFAULT 0,
    raw_end        INTEGER,
    plain_start    INTEGER NOT NULL DEFAULT 0,
    plain_end      INTEGER,
    output_preview TEXT    NOT NULL DEFAULT '',
    hlc            TEXT
);

CREATE UNIQUE INDEX idx_terminal_commands_term_seq
    ON terminal_commands (terminal_id, seq);

-- Engine-local FTS5 index (never in capture::ATTACHED or replica::attach).
-- Tokeniser matches crates/document/src/index/db.rs:25.
CREATE VIRTUAL TABLE terminal_history_fts USING fts5(
    terminal_id UNINDEXED,
    title_and_command,
    cwd,
    commands_text,
    body_text,
    tokenize = 'porter unicode61 remove_diacritics 2'
);
