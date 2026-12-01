-- 231: permanent receiver shares have no expiry (expires_ms NULL) while pending a certificate.
CREATE TABLE share_requests_new (
    share TEXT PRIMARY KEY,
    expiry_ms INTEGER
);
INSERT INTO share_requests_new (share, expiry_ms)
SELECT share, expiry_ms FROM share_requests;
DROP TABLE share_requests;
ALTER TABLE share_requests_new RENAME TO share_requests;
