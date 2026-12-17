-- T-25 (contact drops): a message, files or both a contact posted to this machine's
-- built-in `~inbox` with no shared chat. Node-local (not in store::capture::ATTACHED):
-- SESSIONS_WIRE_SCHEMA stays unchanged. Its files are `contact_files` `in` rows whose
-- exchange is `mail:<id>`.
CREATE TABLE IF NOT EXISTS contact_mail (
    id          TEXT PRIMARY KEY NOT NULL,  -- 32 lowercase hex (random); the A2A task id
    contact_id  TEXT NOT NULL,              -- ContactFacts.id, never the alias
    alias       TEXT NOT NULL,              -- the contact's display name when it arrived
    machine     TEXT NOT NULL DEFAULT '',   -- the contact's machine, from its card
    message_id  TEXT NOT NULL,              -- the sender's A2A messageId (dedup)
    text        TEXT NOT NULL,
    parts       TEXT NOT NULL,              -- JSON: the file reference parts as received
    state       TEXT NOT NULL,              -- held | open | done | refused
    created_ms  INTEGER NOT NULL,
    UNIQUE (contact_id, message_id)
);
CREATE INDEX IF NOT EXISTS contact_mail_state ON contact_mail (state, created_ms);
