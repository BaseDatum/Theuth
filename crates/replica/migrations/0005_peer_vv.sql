-- Persist each remote peer's last known version vector and last-seen timestamp
-- so restarts do not wedge outbox pruning and long-offline/retired peers age out.
CREATE TABLE IF NOT EXISTS peer_vv (
    peer         TEXT    NOT NULL,
    origin       TEXT    NOT NULL,
    seq          INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    PRIMARY KEY (peer, origin)
);
