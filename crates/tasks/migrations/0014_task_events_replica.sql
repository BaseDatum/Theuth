-- Replicate `task_events` across mesh nodes in HLC order.
--
-- Rebuilds `task_events` with a globally unique uuidv7 `id TEXT PRIMARY KEY`,
-- `origin TEXT` (engine id of the writer; NULL for pre-migration local rows),
-- and `hlc TEXT` (sortable `<wall_ms hex16>-<counter hex8>-<origin>`).
--
-- A local-only `task_events_seq` table (populated by an `AFTER INSERT` trigger)
-- preserves a strictly monotonic integer sequence immune to `VACUUM` so local
-- tails (`activity_cursor.last_event`) continue seamlessly across the migration
-- and observe both local writes and peer-replicated inserts exactly once.

CREATE TABLE task_events_new (
    id      TEXT    PRIMARY KEY,
    task    TEXT    NOT NULL,
    at_ms   INTEGER NOT NULL,
    actor   TEXT    NOT NULL,
    session TEXT,
    field   TEXT    NOT NULL,
    before  TEXT,
    after   TEXT,
    origin  TEXT,
    hlc     TEXT
);

CREATE TABLE task_events_seq (
    seq      INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT    NOT NULL UNIQUE
);

-- Assign each pre-existing event a valid RFC 9562 UUIDv7 (48-bit at_ms,
-- version 7, low 12 bits of old id for intra-ms ordering, variant 2 + 60 random
-- bits) while keeping `seq = old.id` so `activity_cursor.last_event` stays exact.
INSERT INTO task_events_seq (seq, event_id)
SELECT
    id,
    substr(printf('%012x', CASE WHEN at_ms > 0 THEN at_ms ELSE 0 END), 1, 8)
        || '-' || substr(printf('%012x', CASE WHEN at_ms > 0 THEN at_ms ELSE 0 END), 9, 4)
        || '-7' || printf('%03x', id & 4095)
        || '-8' || lower(substr(hex(randomblob(2)), 1, 3))
        || '-' || lower(hex(randomblob(6)))
FROM task_events
ORDER BY id;

-- Preserve existing rows with sortable HLCs derived from (at_ms, old_id, 'local')
-- and `origin = NULL` (pre-replication local rows; engine id is unknown at SQL time).
INSERT INTO task_events_new (id, task, at_ms, actor, session, field, before, after, origin, hlc)
SELECT
    s.event_id,
    e.task,
    e.at_ms,
    e.actor,
    e.session,
    e.field,
    e.before,
    e.after,
    NULL,
    printf(
        '%016x-%08x-local',
        CASE WHEN e.at_ms > 0 THEN e.at_ms ELSE 0 END,
        e.id & 4294967295
    )
FROM task_events e
JOIN task_events_seq s ON s.seq = e.id
ORDER BY e.id;

DROP TABLE task_events;
ALTER TABLE task_events_new RENAME TO task_events;

CREATE INDEX task_events_task ON task_events (task, at_ms);
CREATE INDEX task_events_task_hlc ON task_events (task, hlc, id);

CREATE TRIGGER task_events_seq_ai AFTER INSERT ON task_events BEGIN
    INSERT OR IGNORE INTO task_events_seq (event_id) VALUES (NEW.id);
END;
