-- 251: chat shares. Local, never replicated. The token and key are stored as hashes only.
CREATE TABLE chat_shares (
  id          TEXT PRIMARY KEY,                -- UUIDv7
  session     TEXT NOT NULL,                   -- SessionId (uuid) of the shared chat
  token_hash  BLOB NOT NULL UNIQUE,            -- sha256(token bytes), 32 bytes
  mode        TEXT NOT NULL CHECK (mode IN ('observe','interact')),
  ceiling     TEXT CHECK (ceiling IN ('read_only','mutating','destructive')), -- NULL iff observe
  key_phc     TEXT,                            -- argon2id PHC of the key; NULL = key off
  label       TEXT,                            -- owner's note ("for Ana"), ≤ 60 chars
  created_ms  INTEGER NOT NULL,
  expires_ms  INTEGER NOT NULL,
  ended_ms    INTEGER,                         -- set once; never cleared
  ended_by    TEXT CHECK (ended_by IN ('user','expiry','switch_off','stop_all','session_deleted','edge')),
  created_by  TEXT NOT NULL CHECK (created_by IN ('ui','agent')),
  call_id     TEXT,                            -- tool call id when created_by = 'agent'
  approval_id TEXT NOT NULL,                   -- share::ApprovedBy.approval_id of the consent
  bad_tries   INTEGER NOT NULL DEFAULT 0,      -- global per-share wrong-key count
  locked_ms   INTEGER                          -- set when bad_tries hit the global cap
);
CREATE INDEX chat_shares_live_session ON chat_shares(session) WHERE ended_ms IS NULL;
CREATE INDEX chat_shares_live_expiry  ON chat_shares(expires_ms) WHERE ended_ms IS NULL;

-- Audit of who joined (owner-visible; presence itself is in memory).
CREATE TABLE chat_share_guests (
  share     TEXT NOT NULL,
  guest     TEXT NOT NULL,                     -- "g_" + 8 hex, random per join
  name      TEXT NOT NULL,
  ip_bucket TEXT NOT NULL,                     -- share::gate limiter_key form, for the owner's audit
  first_ms  INTEGER NOT NULL,
  last_ms   INTEGER NOT NULL,
  sent      INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (share, guest)
);
