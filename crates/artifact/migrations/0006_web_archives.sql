-- Design doc 252 §6.4 & §12.2: replicated web archive index tables and engine-local FTS5.
-- Every replicated table satisfies `replica::attach`: single-column primary key, `hlc TEXT`,
-- and nullable/defaulted non-PK columns so per-column LWW applies cleanly across engines.

CREATE TABLE web_archives (
  id TEXT PRIMARY KEY,
  url_key TEXT,
  url TEXT,
  title TEXT,
  site TEXT,
  excerpt TEXT,
  lang TEXT,
  thumb_blob TEXT,
  latest_snapshot TEXT,
  snapshots INTEGER DEFAULT 0,
  bytes INTEGER DEFAULT 0,
  later INTEGER DEFAULT 0,
  read_at INTEGER,
  note TEXT,
  project TEXT,
  offline_pin INTEGER DEFAULT 0,
  created_at INTEGER,
  updated_at INTEGER,
  deleted INTEGER DEFAULT 0,
  hlc TEXT
);
CREATE INDEX web_archives_url_key ON web_archives(url_key);
CREATE INDEX web_archives_updated ON web_archives(deleted, updated_at DESC);

-- One row per (archive_id, tag) with single-column PK `id = archive_id || char(31) || tag`
-- so add/remove merge cleanly across devices via `replica::attach`.
CREATE TABLE web_archive_tags (
  id TEXT PRIMARY KEY,
  archive_id TEXT,
  tag TEXT,
  deleted INTEGER DEFAULT 0,
  hlc TEXT
);
CREATE INDEX web_archive_tags_archive ON web_archive_tags(archive_id, deleted);
CREATE INDEX web_archive_tags_tag ON web_archive_tags(tag, deleted);

CREATE TABLE web_archive_snapshots (
  id TEXT PRIMARY KEY,
  archive_id TEXT,
  call_id TEXT,
  session TEXT,
  engine TEXT,
  captured_at INTEGER,
  checked_at INTEGER,
  source TEXT,
  credentialed INTEGER DEFAULT 0,
  status TEXT,
  formats TEXT,
  text_sha256 TEXT,
  words INTEGER,
  bytes INTEGER DEFAULT 0,
  deleted INTEGER DEFAULT 0,
  hlc TEXT
);
CREATE INDEX web_archive_snapshots_archive ON web_archive_snapshots(archive_id, deleted, captured_at DESC);
CREATE INDEX web_archive_snapshots_call ON web_archive_snapshots(call_id);

-- Engine-local derived FTS5 index (never replicated; rebuilt/maintained per engine from reader.md + metadata).
CREATE VIRTUAL TABLE web_archive_fts USING fts5(
  snapshot UNINDEXED,
  archive UNINDEXED,
  title,
  site,
  byline,
  tags,
  note,
  body,
  tokenize = 'porter unicode61 remove_diacritics 2'
);
