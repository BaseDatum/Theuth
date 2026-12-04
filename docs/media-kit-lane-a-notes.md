# Media Kit — Lane A (Rust Backend) Integration Notes

Exact wire events, RPC methods, Tauri commands, and JSON payload shapes implemented by Lane A
for Lanes B and C to integrate against.

---

## 1. Artifact Cards & `MediaMeta` (`show`)

### New `Artifact.kind` values
- `"video"` — `.mp4`, `.webm`, `.mov`, `.m4v`
- `"audio"` — `.mp3`, `.wav`, `.ogg`, `.m4a`, `.flac`, `.aac`
- `"image"` — `.png`, `.jpg`, `.jpeg`, `.gif`, `.webp` (existing, now carries `artifact.media`)

### `Artifact.media` (`MediaMeta`, optional JSON field on `Artifact`)
Included on `ArtifactShown` wire events (`artifact.shown@1`), `list_artifacts`, `get_artifact`,
and `show` tool structured output:

```json
{
  "kind": "video" | "audio" | "image",
  "path": "/abs/path/to/<data_dir>/artifacts/<id>.<ext>",
  "mime": "video/mp4",
  "bytes": 123456,
  "duration_ms": 5000,
  "width": 1920,
  "height": 1080,
  "fps": 30.0,
  "sample_rate": 48000,
  "channels": 2,
  "peaks_url": "/abs/path/to/<data_dir>/artifacts/<id>.peaks.json",
  "captions": [
    {
      "lang": "en",
      "label": "English",
      "path": "/abs/path/to/<data_dir>/artifacts/<id>.caption.0.en.vtt"
    }
  ],
  "poster": "/abs/path/to/<data_dir>/artifacts/<id>.poster.png",
  "group": "gallery-019...",
  "compare_to": "/abs/path/to/<data_dir>/artifacts/<id>.compare.png",
  "items": [
    {
      "path": "/abs/path/to/<data_dir>/artifacts/<id>.png",
      "name": "a.png",
      "mime": "image/png",
      "bytes": 10240,
      "width": 800,
      "height": 600
    }
  ]
}
```

Notes for UI:
- All optional fields are omitted when `None`.
- All paths (`path`, `peaks_url`, `captions[].path`, `poster`, `compare_to`, `items[].path`)
  point to immutable content-addressed blobs/sidecars under `<data_dir>/artifacts/`.
  - On Desktop (Tauri), load via `convertFileSrc(path)` (`asset://` protocol with HTTP Range 206 support)
    or via RPC `artifact_bytes(path, session)`.
  - On Web/Remote, load via RPC `artifact_bytes(path, session)`.
- `peaks_url` JSON shape:
  ```json
  { "peaks": [[-0.75, 0.75], [-0.42, 0.41]], "per_second": 50 }
  ```
- `show{paths: [p0, p1, ...]}` produces one `kind: "image"` artifact card with `media.group` set
  and `media.items` listing all images in order (item 0 is also `artifact.path`).
- Separate `show{path}` image calls in the same turn can also share `media.group` (when `group` is passed)
  or be grouped by the UI per turn.
- `show{path, compare_to}` produces one `kind: "image"` artifact card with `media.compare_to` pointing
  to the stored comparison image blob.

---

## 2. Agent Control (`media_control`) — Rust ↔ UI Channel

Reuses the exact existing `wire::WireEvent` + jsonrpsee WebSocket RPC channel used by
`layout-agent.ts` (`answer_layout_command`), `page-preview.ts`, and `fence-snapshot.ts`.

### Rust → UI Wire Events
Subscribe via `on(topic, type, cb)` in `@/store/sessions`:

1. **Request**:
   - Topic: `"media:control@1"` (`WireEvent::TOPIC = "media:control"`, `VERSION = 1`, `EXPOSURE = Internal`)
   - Type tag: `"MediaControlRequested"`
   - Payload:
     ```json
     {
       "type": "MediaControlRequested",
       "request_id": "019...",
       "session": "<SessionId uuid>",
       "card": "<artifact call_id>",
       "action": "play" | "pause" | "seek" | "frame_step" | "rate" | "loop" | "mute" | "volume" | "captions" | "zoom" | "region" | "open" | "compare" | "snapshot" | "state",
       "args": { ... }
     }
     ```
   - Normalized `args` per action:
     - `play`, `pause`, `snapshot`, `state`: `{}`
     - `seek`: `{ "ms": number }`
     - `frame_step`: `{ "n": number }`
     - `rate`: `{ "x": number }`
     - `loop`: `{ "a_ms": number, "b_ms": number }` or `{ "off": true }`
     - `mute`: `{ "muted": boolean }`
     - `volume`: `{ "volume": number }` (`0..1`)
     - `captions`: `{ "lang": string }` or `{ "off": true }`
     - `zoom`: `{ "factor": number }`
     - `region`: `{ "a_ms": number, "b_ms": number, "label": string }`
     - `open`: `{ "index": number }`
     - `compare`: `{ "position": number }` (`0..1`)

2. **Resolution / cleanup** (sent on reply, 10 s timeout, or drop):
   - Topic: `"media:control-resolved@1"` (`WireEvent::TOPIC = "media:control-resolved"`, `VERSION = 1`)
   - Type tag: `"MediaControlResolved"`
   - Payload:
     ```json
     {
       "type": "MediaControlResolved",
       "request_id": "019..."
     }
     ```

### UI → Rust Reply (RPC `media_control_reply`)
Matches the contract's `media:reply {request_id, ok, result|error}` shape, invoked over the existing
WebSocket RPC connection (`api.media_control_reply(reply, session)`):

- RPC method name: `"media_control_reply"`
- Params: `(reply: MediaControlReply, session?: SessionId | null)`
- `MediaControlReply` payload:
  ```json
  {
    "request_id": "019...",
    "ok": true,
    "result": { ... },
    "error": null
  }
  ```
- Returns: `boolean` (`true` if the request was still pending).
- Timeout: `10 s` → tool returns error `"no client showing that card"`.

Special action results:
- `snapshot`: UI may return `{ "png_base64": "<base64 PNG or data:image/png;base64,...>" }`.
  Rust decodes and writes `<data_dir>/artifacts/<id>.snapshot-<uuid>.png`, rewrites `result.path`
  to that absolute path, and attaches the PNG file to the tool output so the model sees the frame.
  (If the UI already wrote a file, returning `{ "path": "/abs/path.png" }` also works.)
- `state`: UI returns `{ "time_ms", "playing", "rate", "loop", "regions", "annotations"? }`.
  Rust automatically ensures `result.annotations` includes the persisted `<artifact>.notes.json` notes.

---

## 3. Annotations & Feedback (`media_notes`, `media_notes_add`)

### Sidecar file
Stored beside the artifact blob as `<artifact.path>.notes.json` (JSON array of `MediaNote`).

### `MediaNote` JSON shape
```json
{
  "id": "note-019...",
  "card": "<artifact call_id>",
  "t_ms": 1250,
  "target": {
    "selector": {
      "type": "FragmentSelector",
      "conformsTo": "http://www.w3.org/TR/media-frags/",
      "value": "xywh=percent:10,20,30,40"
    },
    "normalized": { "x": 0.1, "y": 0.2, "w": 0.3, "h": 0.4 }
  },
  "body": {
    "text": "Fix shadow clipping here",
    "tags": ["lighting"]
  },
  "author": "user" | "agent",
  "created": "2026-12-04T12:00:00Z"
}
```
(`t_ms`, `target.normalized`, `target.source`, and `body.tags` are optional.)

### WebSocket RPC methods (recommended for desktop + web + mobile)
- `media_notes_get(card: string, session?: SessionId | null) -> MediaNote[]`
- `media_notes_put(card: string, notes: MediaNote[], session?: SessionId | null) -> MediaNote[]`
  (replaces all notes on the card and broadcasts `media:notes@1`)
- `media_notes_add(card: string, notes: NewMediaNote[], session?: SessionId | null) -> MediaNote[]`
  (appends or updates by `id`, defaults `author` to `"user"`, broadcasts `media:notes@1`)

### Tauri IPC commands (desktop convenience)
- `invoke("media_notes_read", { artifactPath: string }) -> MediaNote[]`
- `invoke("media_notes_write", { artifactPath: string, notes: MediaNote[] }) -> void`
  (strictly scoped to `<data_dir>/artifacts/`)

### Live Notes Update Wire Event (Rust → UI)
When an agent calls `media_notes_add` (or another window updates notes via RPC):
- Topic: `"media:notes@1"` (`WireEvent::TOPIC = "media:notes"`, `VERSION = 1`)
- Type tag: `"MediaNotesUpdated"`
- Payload:
  ```json
  {
    "type": "MediaNotesUpdated",
    "session": "<SessionId uuid>",
    "card": "<artifact call_id>",
    "notes": [ ... ]
  }
  ```

### Chat feedback message format
When the UI posts `[media feedback <card> · N notes]` (optionally with notes already inline and/or
a user comment):
- If the UI already includes the notes JSON/block in the message, it passes straight through to the agent.
- If the UI sends just `[media feedback <card> · N notes]` (with or without extra prose), Rust's
  `agent::attach::expand_media_feedback` automatically resolves `<card>`'s `<artifact>.notes.json`
  and inlines `<media_notes card="<card>" count="N">\n[...]\n</media_notes>` right under the header
  before the agent turn runs.

---

## 4. Contract Alignment / Clarifications
- **Reply transport name**: The contract mentions `media:reply` as the conceptual UI→Rust reply.
  In theuth's jsonrpsee RPC + TS bindings architecture (matching `answer_layout_command`,
  `answer_page_preview`, `answer_web_view_call`), RPC method names are `snake_case` JS identifiers,
  so the RPC method is named `media_control_reply(reply, session)` where `reply` carries the exact
  `{ request_id, ok, result?, error? }` shape.
- **Wire topic version suffix**: All `wire::WireEvent` topics carry `@1` on the wire, so
  `media:control` arrives on topic `"media:control@1"` with `type: "MediaControlRequested"`
  (and cleanup on `"media:control-resolved@1"`).
- **Gallery `show{paths:[...]}`**: Because `artifacts.call_id` is a SQLite primary key (one row per
  `show` tool call), `show{paths:[a, b, c]}` emits a single `Kind::Image` card under `call_id`
  carrying both `media.group` AND `media.items: MediaGalleryItem[]` (with every image snapshotted
  into `<data_dir>/artifacts/`). Separate `show{path}` calls in one turn each emit their own
  `Kind::Image` card (optionally linked by `media.group`).

---

## 5. Addendum (Uncapped Streaming, Range Serving, Storage Stats, Provenance)

### Uncapped streaming media ingest
- `Kind::Video`, `Kind::Audio`, and `Kind::Image` artifacts have **no size cap** (the 32 MiB
  `MAX_BYTES` cap remains only for non-media kinds).
- Media ingest streams in 64 KiB chunks directly from `origin` into `<data_dir>/artifacts/<id>.<ext>`
  with incremental SHA-256 hashing — never loading whole files into `Vec<u8>`.
- Probing streams from disk (`media::probe_media_file`): `symphonia` reads directly from `std::fs::File`,
  MP4/MOV/M4V seeks past `mdat` to parse only `moov`, WebM/EBML stops at the first `Cluster`, and
  image dimensions read only header bytes.

### Ranged RPC read (`get_attachment_range`)
For remote/web/private clients that cannot use desktop-local `asset://` and would exceed the 64 MiB
JSON-RPC frame cap with `get_attachment`:
- RPC method: `"get_attachment_range"`
- Params: `(path: string, offset: number, len: number, session?: SessionId | null)`
- `len` is clamped to `MAX_RANGE_CHUNK_BYTES` (`4 MiB` raw ≈ `5.33 MiB` base64 per call).
- Return shape (`AttachmentRange`):
  ```json
  {
    "bytes": "<standard base64>",
    "mime": "video/mp4",
    "offset": 0,
    "len": 4194304,
    "total_bytes": 125829120,
    "eof": false
  }
  ```

### Storage totals RPC (`artifacts.storage_stats`)
Matches Lane D's `crates/desktop/ui/src/lib/artifactStorage.ts`:
- RPC method: `"artifacts.storage_stats"`
- Params: `()` (none)
- Return shape (`ArtifactStorageStats`):
  ```json
  {
    "kinds": [
      { "kind": "video", "bytes": 104857600, "count": 2 },
      { "kind": "audio", "bytes": 4194304, "count": 1 }
    ],
    "total_bytes": 109051904
  }
  ```
  (`bytes` are deduplicated per `(kind, id)`; `count` is the record count per kind; ordered by
  `bytes DESC, kind ASC`.)

### Provenance sidecar (`<blob>.provenance.json`)
- Placed beside `<blob>.notes.json` as `<artifact.path>.provenance.json` (i.e. `<id>.<ext>.provenance.json`).
- Automatically copied from `<source_path>.provenance.json` (when present, ≤ 4 MiB) during `show{path}`.
- Automatically preserved by `State::sweep()` (stem == `<id>`).
- Read by `artifact::media_notes::read_provenance(&artifact.path)` and automatically included under
  the `"provenance"` key in `media_control(card, "state")` responses when present.

