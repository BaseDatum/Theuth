-- Agent-made declarative iOS/Home Screen widgets (T-820).
--
-- `widgets` and `widget_push_tokens` satisfy `replica::attach`: single-column
-- primary key, nullable data columns, `hlc TEXT` (stamped by the replica engine
-- at capture when NULL). Synced across the user's mesh via `theuth/records/2`.
CREATE TABLE widgets (
    id          TEXT PRIMARY KEY,   -- "w_<26-char Crockford Base32 ULID>"
    name        TEXT,
    rev         INTEGER,
    spec_json   TEXT,               -- canonical WidgetSpec JSON
    deck_id     TEXT,               -- bound deck id, or NULL for static/none
    created_by  TEXT,               -- originating session id
    updated_ms  INTEGER,
    hlc         TEXT
);

-- Per-(device, widget) WidgetKit push token registrations (iOS WidgetPushHandler).
-- Replicated across the mesh so whichever engine hosts a bound Deck can push.
CREATE TABLE widget_push_tokens (
    id          TEXT PRIMARY KEY,   -- "<device_id>:<widget_id>" (or "<device_id>:*" for wildcard)
    device_id   TEXT,
    widget_id   TEXT,
    push_token  TEXT,               -- 64 lowercase hex APNs widget push token
    app_id      TEXT,               -- bundle id (e.g. "io.theuth.ios")
    sandbox     INTEGER,            -- 0 prod, 1 sandbox
    updated_ms  INTEGER,
    hlc         TEXT
);

-- Local operational state per widget (NOT replicated across the mesh):
-- tracks push rate limiting, daily push budget (60/day), last snapshot cache,
-- and last delivery error.
CREATE TABLE widget_push_state (
    widget_id          TEXT PRIMARY KEY,
    last_push_ms       INTEGER,
    push_day_key       INTEGER NOT NULL DEFAULT 0,
    pushes_today       INTEGER NOT NULL DEFAULT 0,
    last_content_hash  TEXT,
    last_snapshot_ms   INTEGER,
    last_snapshot_json TEXT,
    last_error         TEXT
);
