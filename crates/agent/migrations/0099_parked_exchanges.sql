-- Durable parking for child results addressed to an archived parallel stream
-- until either `ReparentChild` re-addresses them to a resume holder or
-- `DeliverParkedChildResult` flushes them once to the owner desk.
-- `peer_exchanges` is local (not on the session log): SESSIONS_WIRE_SCHEMA stays.
ALTER TABLE peer_exchanges ADD COLUMN parked INTEGER NOT NULL DEFAULT 0;
CREATE INDEX peer_exchanges_parked
    ON peer_exchanges (sender_session, accepted_seq)
    WHERE state = 'accepted' AND parked = 1;
