-- Runtime query performance indexes and local-only active_turns materialized table.
-- Local indexes/tables/triggers ONLY: does NOT alter replicated table columns or SESSIONS_WIRE_SCHEMA.

-- Avoids temp B-tree sort for list_sessions / list_sessions_incl / list_sessions_for_mesh.
CREATE INDEX IF NOT EXISTS sessions_list_order
    ON sessions(pinned DESC, updated_at DESC, id DESC);

-- Covering partial index for recent_providers queries over model_calls.
CREATE INDEX IF NOT EXISTS model_calls_recent_providers
    ON model_calls(created_at, provider)
    WHERE provider IS NOT NULL AND status <> 'not_dispatched';

-- Local-only materialized view of open turns (turns whose newest non-partial
-- step in `turn_steps` is not `turn_finished`), kept in sync by triggers on
-- `turn_steps`. Turns `open_turns` / `open_turn` / `tree_has_open_turn` from a
-- full-table window scan over `turn_steps` into an O(open turns) lookup.
CREATE TABLE IF NOT EXISTS active_turns (
    session_id TEXT    NOT NULL,
    turn_id    TEXT    NOT NULL,
    last_n     INTEGER NOT NULL,
    last_kind  TEXT    NOT NULL,
    last_at    TEXT    NOT NULL,
    PRIMARY KEY (session_id, turn_id)
);

CREATE INDEX IF NOT EXISTS active_turns_last_at
    ON active_turns(last_at DESC);

-- One-time backfill from existing `turn_steps` rows.
INSERT OR REPLACE INTO active_turns (session_id, turn_id, last_n, last_kind, last_at)
SELECT session_id, turn_id, n, kind, last_at
FROM (
    SELECT session_id, turn_id, n, kind,
           ROW_NUMBER() OVER (
               PARTITION BY session_id, turn_id
               ORDER BY (kind = 'assistant_partial'), n DESC
           ) AS rn,
           MAX(at) OVER (PARTITION BY session_id, turn_id) AS last_at
    FROM turn_steps
)
WHERE rn = 1 AND kind != 'turn_finished';

CREATE TRIGGER IF NOT EXISTS turn_steps_active_ai
AFTER INSERT ON turn_steps
BEGIN
    DELETE FROM active_turns
    WHERE session_id = NEW.session_id AND turn_id = NEW.turn_id;
    INSERT OR REPLACE INTO active_turns (session_id, turn_id, last_n, last_kind, last_at)
    SELECT session_id, turn_id, n, kind, last_at
    FROM (
        SELECT t.session_id, t.turn_id, t.n, t.kind,
               (SELECT MAX(at) FROM turn_steps WHERE session_id = NEW.session_id AND turn_id = NEW.turn_id) AS last_at
        FROM turn_steps t
        WHERE t.session_id = NEW.session_id AND t.turn_id = NEW.turn_id
        ORDER BY (t.kind = 'assistant_partial'), t.n DESC
        LIMIT 1
    )
    WHERE kind != 'turn_finished';
END;

CREATE TRIGGER IF NOT EXISTS turn_steps_active_au
AFTER UPDATE ON turn_steps
BEGIN
    DELETE FROM active_turns
    WHERE (session_id = OLD.session_id AND turn_id = OLD.turn_id)
       OR (session_id = NEW.session_id AND turn_id = NEW.turn_id);
    INSERT OR REPLACE INTO active_turns (session_id, turn_id, last_n, last_kind, last_at)
    SELECT session_id, turn_id, n, kind, last_at
    FROM (
        SELECT t.session_id, t.turn_id, t.n, t.kind,
               (SELECT MAX(at) FROM turn_steps WHERE session_id = NEW.session_id AND turn_id = NEW.turn_id) AS last_at
        FROM turn_steps t
        WHERE t.session_id = NEW.session_id AND t.turn_id = NEW.turn_id
        ORDER BY (t.kind = 'assistant_partial'), t.n DESC
        LIMIT 1
    )
    WHERE kind != 'turn_finished';
END;

CREATE TRIGGER IF NOT EXISTS turn_steps_active_ad
AFTER DELETE ON turn_steps
BEGIN
    DELETE FROM active_turns
    WHERE session_id = OLD.session_id AND turn_id = OLD.turn_id;
    INSERT OR REPLACE INTO active_turns (session_id, turn_id, last_n, last_kind, last_at)
    SELECT session_id, turn_id, n, kind, last_at
    FROM (
        SELECT t.session_id, t.turn_id, t.n, t.kind,
               (SELECT MAX(at) FROM turn_steps WHERE session_id = OLD.session_id AND turn_id = OLD.turn_id) AS last_at
        FROM turn_steps t
        WHERE t.session_id = OLD.session_id AND t.turn_id = OLD.turn_id
        ORDER BY (t.kind = 'assistant_partial'), t.n DESC
        LIMIT 1
    )
    WHERE kind != 'turn_finished';
END;
