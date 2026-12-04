-- Persist each remote peer's highest negotiated replication protocol version
-- (1 = theuth/records/1, 2 = theuth/records/2) so outbox pruning does not
-- aggressively drop batches needed by an offline records/1 peer.
CREATE TABLE IF NOT EXISTS peer_proto (
    peer     TEXT    NOT NULL PRIMARY KEY,
    protocol INTEGER NOT NULL
);
