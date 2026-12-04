-- 232 §21.2 / §22: per-project default environments (replicated via Store::replicate_records).
-- id PK is "<project>\u{1f}<env>". No NOT NULL/UNIQUE/CHECK/FK constraints (replica apply rules).
-- present: 1 = active membership, 0 = removed tombstone.
-- mode: NULL or 'on' = switched on in every new session; 'available' = pinned in + sheet, off until pressed.
CREATE TABLE project_environments (
    id TEXT PRIMARY KEY,
    project TEXT,
    env TEXT,
    present INTEGER,
    mode TEXT,
    hlc TEXT
);
