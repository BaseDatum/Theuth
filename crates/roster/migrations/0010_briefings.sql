-- 248 P3: "Brief me" — one row per briefing and one per scripted sentence (owned by `crates/briefing`).
-- Engine-local (not replicated). `items` / `heard` are the briefing's JSON state; `refs` a JSON array.
CREATE TABLE briefings (
    id          TEXT PRIMARY KEY,        -- brf_<uuid v7>
    surface     TEXT NOT NULL,           -- desktop | phone | telegram | signal | whatsapp | slack | test
    status      TEXT NOT NULL,           -- running | awaiting_read_back | paused | done
    started_ms  INTEGER NOT NULL,
    ended_ms    INTEGER,
    items       TEXT NOT NULL,           -- JSON [BriefingItem]
    heard       TEXT NOT NULL,           -- JSON [BriefingHeard]: transcripts, mapped answers, outcomes
    recap       TEXT                     -- JSON BriefingRecap, once done
);
CREATE INDEX briefings_started ON briefings (started_ms);

CREATE TABLE briefing_lines (
    briefing    TEXT NOT NULL REFERENCES briefings (id) ON DELETE CASCADE,
    seq         INTEGER NOT NULL,
    item        TEXT,
    text        TEXT NOT NULL,           -- redacted
    refs        TEXT NOT NULL,           -- JSON ["<item>.<field>"]
    model       TEXT,
    validator   TEXT NOT NULL,           -- template | accepted | rejected:<reason>
    at_ms       INTEGER NOT NULL
);
CREATE INDEX briefing_lines_briefing ON briefing_lines (briefing, seq);
