-- 231: webhook receivers — event log, MAC-authenticated endpoint grants, per-endpoint counters,
-- and secret-rotation metadata (for previous-version grace window tracking).

CREATE TABLE IF NOT EXISTS events (
    id TEXT PRIMARY KEY NOT NULL,
    endpoint TEXT NOT NULL,
    delivery_id TEXT NOT NULL,
    type TEXT NOT NULL,
    received_ms INTEGER NOT NULL,
    visitor_ip TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    body BLOB NOT NULL,
    matched TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL,
    UNIQUE(endpoint, delivery_id)
);

CREATE INDEX IF NOT EXISTS idx_events_endpoint_received
    ON events (endpoint, received_ms DESC, id DESC);

CREATE TABLE IF NOT EXISTS grants (
    name TEXT PRIMARY KEY NOT NULL,
    sha256 TEXT NOT NULL,
    approved_at TEXT NOT NULL,
    approved_via TEXT NOT NULL,
    mac TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS counters (
    endpoint TEXT PRIMARY KEY NOT NULL,
    accepted INTEGER NOT NULL DEFAULT 0,
    rejected TEXT NOT NULL DEFAULT '{}',
    bytes INTEGER NOT NULL DEFAULT 0,
    last_ms INTEGER
);

CREATE TABLE IF NOT EXISTS endpoint_meta (
    endpoint TEXT PRIMARY KEY NOT NULL,
    secret_version INTEGER NOT NULL DEFAULT 0,
    rotated_ms INTEGER
);
