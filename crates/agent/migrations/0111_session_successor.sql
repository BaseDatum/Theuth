-- 245: `RestartWithProfiles` replaced `session_id` with `successor`. Addressing follows it: a
-- child's name, `session:<old>` and any input or peer message still bound for the old session
-- reach the successor, and the old session is never woken again. `successor` has no foreign
-- key: a private chat's restart opens its successor in the durable store.
-- Node-local table (not in store::capture::ATTACHED): SESSIONS_WIRE_SCHEMA stays unchanged.
CREATE TABLE IF NOT EXISTS session_successor (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    successor  TEXT NOT NULL
);
