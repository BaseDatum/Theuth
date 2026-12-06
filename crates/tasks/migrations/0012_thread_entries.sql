-- Local thread entry index (for millisecond-accurate `task_get(since_ms)` and
-- comment-wake delivery) and per-(agent, task) wake delivery cursors.
-- Local only, not replicated.
CREATE TABLE task_thread_entries (
    id       INTEGER PRIMARY KEY,
    task     TEXT    NOT NULL,
    at_ms    INTEGER NOT NULL,
    actor    TEXT    NOT NULL,
    kind     TEXT    NOT NULL,
    text     TEXT    NOT NULL,
    rendered TEXT    NOT NULL
);
CREATE INDEX task_thread_entries_task ON task_thread_entries (task, at_ms, id);

CREATE TABLE task_wake_cursors (
    agent         TEXT    NOT NULL,
    task          TEXT    NOT NULL,
    last_entry_id INTEGER NOT NULL,
    last_wake_ms  INTEGER NOT NULL,
    PRIMARY KEY (agent, task)
);
