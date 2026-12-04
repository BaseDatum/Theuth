# 235 — Log mode: the raw event log as the memory

Status: design v1 · 2026-12-03 · built · written against `cb5b051cf` (v2.36.0). A third memory mode beside `epochs` (07/11) and `endless` (201). Reuses 201's frame, verbatim tail, trim, ledger and cache rules; replaces the summary tree with a searchable index over the raw log.

> **Default amendment (`context-defaults`, 2026-12-04):** Hired-agent desks (`agents/<name>.md` without `memory:`) and desk streams (`SessionKind::Stream`) now default to `MemoryMode::Log` with a long tail (`DESK_LOG_LONG_TAIL`: `TailMode::Fixed`, `256_000` low / `512_000` high bytes; scaled proportionally to 25 % / 50 % of turn allowance on smaller windows), degrading to `epochs` when `agent.log.index` is `false`. Top-level user chats remain `epochs` by default (`24_000` / `64_000` tail if switched to `log`), and explicit overrides (`memory:`, `tail_*:` in agent files, per-session `set_session_memory` / `set_session_tail`, and `config.yaml` keys) always win.

## The ask

Sky, 2026-12-03, verbatim:

- On [The bitter lesson for agent memory](https://hatchery.build/blog/the-bitter-lesson-for-agent-memory) (Arjun Kumar, 2026-12-02): "I'm wondering how we could apply this to theuth to create a new context window mode. Our harness already runs on events so this shouldn't be that much of a stretch."
- "I don't want to change anything about how the harness operates by default or route a session window based on model, just want to build this mode for now."
- "Let's talk about how we could restructure the DB so queries are extremely fast. Seems like parsing the JSON is a bit of a bottleneck right now?"
- "Trigram index on and index every session, yes."
- On the trim markers: "Yeah, keep the markers."

## 0. Decisions in one screen

- **L1. A new mode, opt-in only.** `MemoryMode::Log` (`"log"`), selectable per session, per agent (`memory: log`) and with `/log on`. No default changes; `epochs` stays the default, `endless` is untouched; no routing by model.
- **L2. The log is the memory and is never compressed.** No summary model, no pump, no compactor, no tree. Older turns leave the window verbatim-in-the-log and come back by search.
- **L3. 201's frame and ratchet, minus the tree.** `tools · system · view(markers) · ledger · tail · input`. The tail is append-only between trims; a trim is the one planned cache break (201 D3/D4, same keys and defaults).
- **L4. Markers, append-only.** Each trim appends one deterministic line per cut range to the view (seq range, turns, tools, files, errors). The view is never re-rendered, so a trim keeps the cache up to the end of the previous view. Past a cap, old markers are coarsened once — a rare full break.
- **L5. The ledger moves below the view** (201 puts it above): it is rewritten at each trim and must not invalidate the markers.
- **L6. Four tools.** `log_describe`, `log_search`, `log_read`, `log_query` (§6). Defined from session creation; refuse while the index is building rather than appear later.
- **L7. A derived, local, rebuildable index file.** `~/.theuth/log.sqlite`: plain-text `events` rows parsed once on write, FTS5 word index and FTS5 trigram index. Not replicated, no `SESSIONS_WIRE_SCHEMA` change; `messages` stays the source of truth.
- **L8. Every session is indexed** (Sky), so `scope: all` searches all history — not only log-mode sessions.
- **L9. Trigram index on** (Sky): any-substring search over code, paths and identifiers.
- **L10. Prefetch kept**: top hits for the new input go in the input block after the tail.

## 1. Why

The essay's result: an agent given FTS5 and read-only SQL over its own append-only event log, with no encoding and no consolidation, matches or beats engineered memory stores on DolphinBench, LongMemEval V1/V2 and BEAM up to 10M tokens, at lower cost, and the gain from a stronger model grows with history size. Sleep-time consolidation (a wiki) helped weaker models and added nothing on the strongest. Its proposed shape — L0 hot cache, L1 index with high information scent, L2 immutable log — maps onto theuth as: ledger (L0), markers + FTS (L1), `messages` (L2).

201 already says "the log is the memory; the window is a cache over it" (201 D1). Log mode is that sentence without the summary tree: compression is deferred to query time and done by the session model itself.

## 2. Facts relied on (measured 2026-12-03 on this machine)

`~/.theuth/sessions.sqlite`, read-only:

| Fact | Value |
|---|---|
| File | 4.7 GB; 586,865 of 1,161,670 pages free |
| `messages` | 463,557 rows, 1,221 MB of ChatMessage JSON (`body`), 1,415 MB on disk; largest row 9.5 MB; 1,122 rows over 64 KB hold 477 MB |
| Content parts | ToolResponse 207,674 / 724 MB · ToolCall 207,707 / 203 MB · Text 78,546 / 107 MB · ReasoningContent 55,623 / 88 MB · ThoughtSignature 14,440 / 32 MB · Binary 119 / 49 MB |
| Searchable text after extraction | ≈ 540 MB |
| Indexes on `messages` | primary key `(session_id, seq)`, `messages_at`; no text index |
| `LIKE '%x%'` over all bodies | 1.53 s |
| `json_each` text extraction over all bodies | 2.24 s |
| `json_extract` filter on tool name | 0.83 s |
| Range read, seq 1000–1100 of the largest session | 2 ms, 3.1 MB of JSON for 88 KB of text |

Prototype `/tmp/theuth-logproto.sqlite`, built from it by the schema of §5 with the sqlite3 CLI (3.51.0):

| Step / query (all sessions, warm) | Time |
|---|---|
| Full build: parse + `events` insert | 5.1 s |
| FTS5 word index, `detail=full` | 8.5 s · 181 MB |
| FTS5 trigram index, `detail=none` | 40 s · 241 MB |
| `events` table | 550k rows · 679 MB |
| Word / phrase match, count | < 1 ms |
| Ranked top 10 with snippets | 1–16 ms; a very common word ("error") 64 ms |
| Substring via trigram (`LIKE '%prc_v2%'`, `'%endless_lines_fts%'`) | 1–38 ms |
| Same substring, plain scan of `events.text` | 0.77 s |
| Session-scoped word search | 8 ms |
| Calls per tool (`GROUP BY tool`) | 0.15 s |
| Range read seq 1000–1100 | < 1 ms |

`detail=column` on the word index refuses phrase queries ("phrase queries are not supported"); it must be `detail=full`. The prototype dropped `ReasoningContent`; the build keeps it (§5.2).

## 3. Shape

```
[tools]            direct tools, full schemas, sorted                    changes: at a trim, or never
[system]           instructions + one-line index of the rest + log note   changes: at a trim, or never
[view]             <log> markers, one per trimmed range, oldest first     append-only; coarsened past a cap
[ledger snapshot]  what is true now (201 §9)                              rewritten at a trim
[tail]             the real messages, as sent                             append-only between trims
[input]            message · prefetch · ledger changes · date             new every turn
```

The only difference from 201 §3 besides the view's content is the ledger's position. In 201 the view is re-rendered at every trim, so the order of view and ledger does not matter; here the view is append-only, and putting the ledger first would throw its cached bytes away at every trim.

**Cache marks (Anthropic, four):** system (1 h) · end of the view (stable across trims up to the newest marker) · end of the ledger · newest tail message (moving, 5 min). OpenAI-like transports keep 201's `prompt_cache_key` = session id.

**What a trim costs.** Everything through the previous marker stays cached. Re-processed: the new marker(s), the ledger snapshot, and the tail down to the low mark (24 KB ≈ 6k tokens on the default `fixed` mode). With ~2 KB per turn and the default marks, a trim falls every ~20 turns: about one cache miss and ≈ 16k uncached tokens per 20 turns, against ≈ 320k for a window that slides every turn.

## 4. Tail, trim, markers

### 4.1 Tail and trim
Exactly 201 §4: same keys (`tail_mode`, `tail_low_bytes`, `tail_high_bytes`, `tail_low_share`, `tail_high_share`, `cold_after_secs`), same defaults, same rule (trim past the high mark down to the low mark in whole turns, never the last turn; trim early on a cold cache). The code path is shared; log mode supplies a different "what replaces the cut" step.

### 4.2 Markers
At a trim, the cut turns become one marker line per `marker_turns` (default 8) turns, built deterministically from `events` with no model call:

```
<log seq="1200-1340" at="2026-12-03 08:41–09:02" turns="14">tools: shell×9, edit×4, read_file×6 · files: crates/agent/src/endless/pump.rs, docs/design/235-log-mode.md · errors: 2 (cargo test) · user: "keep the markers"</log>
```

- Fields: seq range, time range, turn count, tool histogram (top 5), files touched (from tool-call arguments: `path`, `paths`, `cwd`-relative shell targets where parseable; top 5), error count with the failing tool, and the first ≤ 80 chars of each user message in the range (truncated, not paraphrased — 201 D8).
- Size: ≤ `marker_bytes` (300) each.
- **Append-only.** A marker is written once and never edited.
- **Coarsening.** When the view passes `view_bytes` (default 16,000 for log mode), the oldest half of the markers is merged into markers covering 4× the turns each (same fields, histograms summed, file lists re-ranked). This rewrites the view: one full cache break, expected once per several hundred turns. Logged as `log: coarsen` with the before/after sizes.

### 4.3 The system note
One fixed paragraph added to the system prompt in log mode: older turns are in the log, the markers are an index of it, the four tools reach it, `seq` numbers in markers and search hits are the addresses `log_read` takes. It never changes, so it sits in the cached prefix.

## 5. The index file

### 5.1 Where and why separate
`~/.theuth/log.sqlite` (WAL), opened by the engine. Separate from `sessions.sqlite` because:
- it is derived and rebuildable; deleting it loses nothing;
- `sessions.sqlite` replicates through `session_log` changesets — a derived 1 GB of rows and FTS shadow tables must not ride the mesh or bump `SESSIONS_WIRE_SCHEMA` (see warning `theuth-sessions-wire-schema-is-pinned-in-several-tests`);
- FTS merges and the first build must not hold the write lock that every turn's `append_messages_batch` takes.

Each engine builds its own from its own `messages`, including replicated sessions.

### 5.2 Schema

```sql
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
  -- schema_version, extractor_version, source_path, follower cursor (last messages.rowid)
CREATE TABLE sessions(
  sid   INTEGER PRIMARY KEY,         -- small integer id, assigned on first sight
  uuid  TEXT UNIQUE NOT NULL,
  title TEXT, kind TEXT, created INTEGER);
CREATE TABLE events(
  id      INTEGER PRIMARY KEY,       -- insertion order; a session's rows are contiguous within a batch
  sid     INTEGER NOT NULL,
  seq     INTEGER NOT NULL,          -- messages.seq: the address the tools and markers use
  part    INTEGER NOT NULL,          -- index into ChatMessage.content
  at      INTEGER,                   -- unix ms
  role    INTEGER NOT NULL,          -- 0 user · 1 assistant · 2 tool · 3 system
  kind    TEXT NOT NULL,             -- text | call | result | thinking | binary
  tool    TEXT,                      -- call: fn_name; result: copied from its call
  call_id TEXT,
  is_error INTEGER,                  -- result: from tool_calls.is_error when present
  bytes   INTEGER NOT NULL,          -- size of the original part in body
  text    TEXT NOT NULL,             -- extracted plain text (§5.3)
  UNIQUE(sid, seq, part));
CREATE INDEX events_sid_seq ON events(sid, seq);
CREATE INDEX events_tool    ON events(tool, sid) WHERE tool IS NOT NULL;
CREATE INDEX events_at      ON events(at);
CREATE VIRTUAL TABLE events_fts USING fts5(text, content='events', content_rowid='id',
  tokenize='porter unicode61', detail=full);
CREATE VIRTUAL TABLE events_tri USING fts5(text, content='events', content_rowid='id',
  tokenize='trigram', detail=none);
```

### 5.3 Extraction (`extractor_version` 1)
One row per content part. Done in Rust from the `ChatMessage` already in hand on write, and from `serde_json` on backfill — never from SQL `json_*` at query time.

| Part | `kind` | `text` |
|---|---|---|
| Text | text | the text |
| ToolCall | call | `fn_name` + newline + `fn_arguments` pretty-printed one level, long string values cut at 4,000 chars head ⅔ / tail ⅓ |
| ToolResponse | result | the content, cut at `index_cap_chars` (65,536) head ⅔ / tail ⅓ with `[… N chars cut — log_read seq S for all]` |
| ReasoningContent | thinking | the text |
| Binary | binary | `[image: name, WxH, N bytes]` / `[document: name, N bytes]` (the `binary_tag` form) |
| ThoughtSignature | — | not indexed |

The cap bounds the index, not what the agent can see: `log_read` returns the full part from `messages`.

### 5.4 Keeping it current
- **On write.** After `append_messages_batch` / `insert_in` commit, the store sends the `(session, seq, ChatMessage)` to the index writer over a channel. The writer batches (≤ 50 ms or 256 rows) into one transaction on `log.sqlite`.
- **Follower.** The writer also tails `messages` by `rowid` from `meta.cursor`, so rows that arrive by replication, by other write paths (`store.rs` has four `INSERT INTO messages` sites) or while the engine was down are picked up. Duplicates are absorbed by `UNIQUE(sid, seq, part)` with `INSERT OR IGNORE`.
- **Exclusions and edits.** Rows later marked `excluded` or moved keep their events (the log is immutable); `messages.excluded` is copied to an `excluded` flag at query time by `log_read` re-reading the row. A session deleted from `sessions.sqlite` has its events deleted by the follower (by uuid) — deletion is the one non-append operation.
- **Backfill.** On first start with the feature present, the writer builds from rowid 0 at low priority (`nice` equivalent: yields between 2,000-row batches, one core). On this machine's 463k rows: ≈ 1 minute of work; the FTS tables are built after `events` in one pass each (`INSERT INTO events_fts(events_fts) VALUES('rebuild')`), then kept incrementally. Progress is shown in the Memory panel. Log-mode tools refuse with "index building, N % done" until the session's own rows are in (§6.5).
- **Rebuild.** `extractor_version` or `schema_version` mismatch → build a new file beside the old, swap atomically, delete the old. `t log reindex` forces it.
- **Maintenance.** `INSERT INTO events_fts(events_fts) VALUES('optimize')` (and for `events_tri`) once a night inside the dreaming window's idle slot, or after 50k new rows.

### 5.5 Size
≈ 1.1 GB today for 1.2 GB of JSON (679 MB events + 181 MB word + 241 MB trigram + indexes), growing linearly with `messages`. The Memory settings page shows it with a Rebuild and a Delete button.

## 6. Tools

Direct tools in log-mode sessions; defined from session creation, sorted with the rest (201 §11).

### 6.1 `log_describe()`
Returns the queryable views and their columns (§6.4), the `kind` values with counts for this session and overall, the session's seq range and the date range of the whole log, and three example queries. Small and fixed per call; the model calls it once.

### 6.2 `log_search(q, scope?, kind?, tool?, since?, until?, limit?)`
- `q`: words and phrases (FTS5 syntax: `"prefix cache"`, `compactor AND thinking`, `pump*`) → `events_fts`, ranked by bm25. A `q` that is a single token with punctuation (`prc_v2`, `pump.rs`, `E0277`) or is wrapped in backticks goes to `events_tri` as a substring.
- `scope`: `session` (default) · `all` · a session uuid · `agent:<name>`.
- Returns up to `limit` (10, max 50) hits: `session, seq, part, at, role, kind, tool`, a 32-token snippet with `[ ]` around matches. ≤ 4 KB per call.

### 6.3 `log_read(seq_from, seq_to?, session?, full?)`
The verbatim messages in the range from `messages` (not `events`), rendered like the tail renders them; binaries re-attached as 201 §8 `zoom` does. Default cap 16 KB per call with a `next_seq`; `full: true` lifts it to 64 KB. Reading one result of 9 MB pages through it.

### 6.4 `log_query(sql)`
Read-only SQL over the views:

```sql
CREATE TEMP VIEW events   AS SELECT e.id, s.uuid AS session, e.seq, e.part, e.at, e.role, e.kind, e.tool, e.call_id, e.is_error, e.bytes, e.text FROM main.events e JOIN main.sessions s USING(sid);
CREATE TEMP VIEW sessions AS SELECT uuid AS session, title, kind, created FROM main.sessions;
-- plus events_fts / events_tri usable in MATCH
```

Guards, on a dedicated read connection:
- `PRAGMA query_only = 1`; an authorizer that allows `SQLITE_SELECT`, `SQLITE_READ` on the views and their base tables, `SQLITE_FUNCTION` for an allowlist (core scalar, aggregate, date, `json_*`, `snippet`, `highlight`, `bm25`), and denies everything else (`ATTACH`, `PRAGMA`, writes, `load_extension`).
- A progress handler that aborts after `query_ms` (2,000).
- At most `query_rows` (200) rows and `query_bytes` (16 KB) returned, with a note when cut.
- `mmap_size` 2 GB on the read connection.
- `scope` is not enforced in SQL — `log_query` sees all sessions on this engine, as `scope: all` does. (Same trust as `session_read` today.)

### 6.5 Refusals
While the session's own rows are not yet indexed: "index building (N %); log_read works now" — `log_read` reads `messages` and never waits.

### 6.6 Prefetch
Before a turn, `log_search` runs over the new input's rare words (terms with document frequency below 1 %, at most 6), scoped to the session, and up to `prefetch_bytes` (2,000) of snippets are appended to the input block as `<log_hits>`. 201 D11's place and budget.

## 7. Secrets and privacy
- The index holds no more than `messages` does. Tool outputs are expected to be scrubbed of vault values before they are stored; this is not yet verified for every write path and is checked before P2 ships (O1).
- `log.sqlite` is created `0600`.
- Desks with `isolated_memory` (196) get `scope` clamped to their own sessions and `log_query` runs against views filtered to their sessions (`WHERE sid IN (...)` built into the temp views).

## 8. Config (`agent.log`, all optional, applied live)

| Key | Default | Range | Meaning |
|---|---|---|---|
| `index` | true | bool | build and keep `log.sqlite` (every session; L8). Off: log mode cannot be selected. |
| `trigram` | true | bool | keep `events_tri` (L9). Off: substring search scans. |
| `index_cap_chars` | 65,536 | 4,096–1,048,576 | per-part cap of indexed text (§5.3) |
| `marker_turns` | 8 | 1–64 | turns per marker at a trim (§4.2) |
| `marker_bytes` | 300 | 120–1,000 | one marker's ceiling |
| `view_bytes` | 16,000 | 4,000–64,000 | marker view before coarsening |
| `prefetch_bytes` | 2,000 | 0–8,000 | prefetch budget; 0 = off |
| `query_ms` | 2,000 | 200–10,000 | `log_query` time limit |
| `query_rows` | 200 | 10–2,000 | `log_query` row cap |
| `query_bytes` | 16,000 | 2,000–64,000 | cap on any one tool result |

The tail keys are 201's (`agent.endless.tail_*`, `cold_after_secs`) and apply to log-mode sessions unchanged; desk and desk-stream log sessions default to `DESK_LOG_LONG_TAIL` (`fixed`, `256_000` low / `512_000` high bytes) when no `config.yaml`, agent-file `tail_*`, or per-session override is set. The ledger keys (`ledger`, `ledger_bytes`) apply too, with `ledger_suggestions` off (there is no summary model to make them).

Per agent: `memory: log` in `agents/<name>.md`. Per session: `/log on`, `/log off` (back to the session's previous mode), and the Memory panel's mode picker.

## 9. UI
- **Settings › Context:** a "Log" section with every key of §8, the index size, row count, build state and last optimise, Rebuild and Delete buttons.
- **Chat Memory panel:** mode picker gains "Log"; in log mode it shows the markers, the tail fill against the marks, trims and coarsenings so far, and the last ten log tool calls.
- **Agent page:** `memory` select gains `log`.
- Wire: additive only — `MemoryMode::Log` (`"log"`), a `LogConfig` schema, a `LogIndexStatus` schema, methods `log_index_status` and `log_index_rebuild`. Accepted into `openrpc-v1.json` with `just wire-schema-accept` once Sky says so.

## 10. Switching
- **On** (`/log on`, idle session): the current transcript becomes the tail if it fits under the high mark; otherwise an immediate trim cuts to the low mark and writes markers for the cut — no backfill wait beyond the index (§6.5).
- **From endless:** the summary tree is left in place (not deleted) and stops being served; the tail carries over.
- **Off:** back to the previous mode. To `epochs`: the markers are written as the epoch head text. To `endless`: 201's switch-on path.

## 11. What log mode does not do
- No summary model calls, no dreaming dependency, no knowledge promotion.
- No change to `epochs`, `endless`, `default_chat`, `default_desk` or any default.
- No model-based selection of the mode.
- Does not shrink or vacuum `sessions.sqlite` (586,865 free pages there are a separate matter).

## 12. Verification
- **Unit:** extractor per part kind (golden rows from real bodies, including a 9.5 MB result and a Binary); marker builder (fields, caps, determinism); coarsening; authorizer refuses `ATTACH`, `PRAGMA`, `INSERT`, `load_extension`; progress-handler abort.
- **Cache invariant test:** over a scripted 60-turn session with two trims and one coarsening, every request between trims is a byte-for-byte extension of the previous one; at a trim the shared prefix ends exactly at the previous view end; at a coarsening it ends at the system.
- **Index currency:** follower catches rows written by each of the four `INSERT INTO messages` sites and by replication; a killed writer resumes from `meta.cursor` with no gaps or duplicates.
- **Speed gates** on a copy of this machine's `sessions.sqlite`: backfill < 3 min; `log_search` p95 < 50 ms (word and trigram), `log_read` p95 < 10 ms, write-path overhead per message < 1 ms p95.
- **Per-turn log line** (like 201's): `log: turn` with `cache_read`, `cache_write`, `prompt`, tail bytes, view bytes, log tool calls and their ms.
- No replay benchmark (as 201 D14). The essay's harness ([clavia-labs/agent-memory-benchmarks](https://github.com/clavia-labs/agent-memory-benchmarks)) can drive LongMemEval-S against the four tools later if wanted.

## 13. Build order
1. **P1 index:** `log.sqlite`, schema, extractor, writer + follower, backfill, rebuild, status RPC. Behind `agent.log.index`, which defaults true but is invisible until P2.
2. **P2 tools:** `log_describe`, `log_search`, `log_read`, `log_query` with guards; usable from any session via the runtime for testing, direct only in log mode.
3. **P3 mode:** `MemoryMode::Log`, frame with markers and the moved ledger, trim hook from 201, coarsening, system note, prefetch, `/log`.
4. **P4 UI and wire:** Settings, Memory panel, agent page; schema acceptance.
5. **P5 gates:** §12.

## 14. Open questions
- **O1.** Confirm on the build that every path writing tool output to `messages` scrubs vault values (checked by grepping a sample of `log.sqlite` for each current secret's hash prefix — the values are never read).
- **O2.** Files-touched extraction from free-form `shell` commands is best-effort; is a path regex over the command line enough for markers?
- **O3.** Whether `log_query` should also expose `tool_calls` (state, timings) and `turn_steps` as views — cheap, but widens the surface.
- **O4.** `index_cap_chars` 64 KB keeps the index near 1 GB; a larger cap makes the trigram index grow fastest. Revisit after a month of growth numbers.
