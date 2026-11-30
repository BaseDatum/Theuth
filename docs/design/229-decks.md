# 229 — Decks

Status: **Integrated** for `main`.

## 1. Product Contract & Motivation

A **Deck** is a first-class, collaborative live workspace document in Theuth — combining:

- **Collaborative visual sections** (`json_render`, restricted `openui`, live Markdown `note`, strict-CSP `html`) independently created and edited by humans and agents with stable IDs, optimistic concurrency (`expected_rev`), per-section revision history, attribution, and focus presence.
- **Review-gated (and optionally owner-trusted) Monty execution** backed by the exact same session runtime as normal agent sessions (reusing `agent::repl` pool/checkout construction, live `ToolRegistry::Invoke` & `ListTools(session)`, full configured MCP namespace injected as async SDK functions, tool risk/approval gates, secret expansion/redaction, and `.monty` persistence + `rebase_dump_stubs`).
- **Scheduled collection, persistent streaming, and sustained triggers** on portable bounded entrypoints (`on_start(last_state)`, `on_step()`, `collect()`, `on_action(action, args, ctx)`), keeping a supervised checkout and globals alive even with zero views open, and evaluating `deck_metric(...)` (plus fresh authenticated per-source mesh samples) against owner-reviewed sustained thresholds that fire existing routines.
- **Native Mesh Decks**: single authoritative home engine (`home_engine_id`, `home_epoch`) with authenticated per-source nodes, offline SQLite spooling, persistent deduplicated ingest/dispatch, and explicit cold-start `deck_move_home`.
- **Interactive UI actions** entering the SAME live checkout via declared JSON-Schema actions, returning per-caller private results while broadcasting shared frames only when Python explicitly calls `deck_emit(...)`.
- **Full-page views and reference-only whiteboard cards** sharing the same live subscription and renderer, with zero whiteboard Y.Doc churn on streaming/snapshot repaints.

Decks are native to Theuth — NOT `crates/plugins`, with no `plugin.yaml`, no external process SDK, and no user build toolchain.

---

## 2. Architecture

### 2.1 Strict Separation of Collaborative State vs. Executable / Runtime State

| Plane | Storage | Authority | Mutated by |
|---|---|---|---|
| **Visual / Collaborative Document** | `DocKind::Deck` in `crates/document` (pure `yrs::Doc` root maps: `meta`, `sections`, `order`, `aliases`, `script_refs`) | `DocumentActor` | Owner UI & Agent `deck_section_*` / `deck_focus` tools |
| **Executable Scripts, Review Gate & Machine-Local Trust** | SQLite `deck_script_revisions` (`pending_review` / `approved` / `rejected` / `superseded`), `deck_trust_grants`, `deck_trust_audit` in `crates/decks` | `DeckSupervisor` + owner-only `deck_script_approve` / `deck_trust_set` RPC | Propose: Owner or Agent; Approve/Reject/Trust: Home Owner RPC only |
| **Durable Runtime State & Snapshots** | SQLite `deck_meta` (including monotonic persisted `run_epoch`, `home_engine_id`, `home_epoch`), `deck_snapshots`, `deck_state_checkpoints`, `deck_run_log`, `deck_action_idempotency`, `deck_trigger_state`, `deck_sources`, `deck_source_*` | `DeckOwner` (single runtime owner per Deck on home engine) | `DeckOwner` / Monty cooperative builtins / authenticated home ingest |
| **Transient Live Frames & Push** | In-memory `DeckHub` bounded per-Deck subscription (`deck_subscribe`) with per-section coalescing & rate/size caps | `DeckHub` | `DeckOwner` (`deck_emit(durable=False/True)`) / home ingest |

**Security invariants**:
- Visual CRDT edits to `DocKind::Deck` can NEVER modify executable Python, self-authorize a script revision, or grant trust. `script_refs` in the Y.Doc stores read-only metadata pointers (`active_rev`, `pending_rev`, `mode`, `schedule`, `updated_at`) reconciled from authoritative SQLite state on read.
- By default (reviewed mode), script creation or modification ALWAYS creates a `pending_review` revision. Starting/running a Deck refuses unapproved revisions; only the owner-only `deck_script_approve(deck_id, rev, expected_digest)` RPC transitions a revision to `approved`.
- Permanent per-Deck owner trust (`deck_trust_set`) is strictly machine-local, home-engine-only (`human_press` in full-page UI, never embedded whiteboard cards, non-home viewers, agent tools, or CRDT), never replicates or transfers on `deck_move_home`, and logs every grant/auto-approval/revocation in `deck_trust_audit`.
- High-frequency transient live frames NEVER touch the global `RuntimeWire` (only coarse `DeckChanged` events on `decks.changed@1` are published on metadata/section/script/trust transitions) and NEVER mutate any whiteboard `Y.Doc`.

### 2.2 Collaborative Document Schema (`crates/document/src/deck/mod.rs`)

- Root `Y.Map`s: `meta`, `sections`, `order`, `aliases`, `script_refs`.
- Each section in `sections[id]` has stable ULID/hex ID, human alias (`s1`, `s2`, ...), `kind` (`json_render | openui | note | html`), `title`, `content`, `col_span` (`1..=12`), optional `height` (`80..=2000` px cap; omitted auto-sizes up to 2000 px), optional `data_key`, `archived`, monotonic `rev`, `created_at/by`, `updated_at/by`, and bounded per-section `history` (`Y.Array`, capped at 50 revisions with byte caps and tiered compaction).
- Ordering uses finite fractional float ranks in `order[section_id]` with automatic re-normalization on underflow: moving one section updates a single key in `order` without rewriting sibling sections.
- Optimistic CAS: `SectionPatch` and `SectionArchive` accept optional `expected_rev` and return structured `DeckDocError::Conflict(SectionConflict)` on mismatch.
- `data_key` and `height` patching support omitted (unchanged), explicit `null` / `clear_data_key: true` / `clear_height: true` (clear), and valid values (set) across `DeckOp::SectionPatch`, agent `deck_section_patch`, and RPC `deck_section_patch`.
- Archived section cleanup: `SectionDelete` (`deck_section_delete`) permanently deletes an **archived** section (refusing active sections); `ArchivedPurge` (`deck_archived_purge`) removes all archived sections in one atomic Y.Doc write.

### 2.2.1 Live Data Binding Contract & Backend Bind Report (`crates/decks/src/binding.rs`)

A Deck's **frame** is the JSON object passed to `deck_emit(payload, durable=...)`. A **bind path** is a dot path into that frame (`kpis`, `raw.daily`, `rows.0.name`); an empty path selects the whole frame. Section-scoped emits (`deck_emit(payload, durable=True, section="kpis")`) merge `payload` into the Deck's last-good snapshot under that key/dot-path so they **never clobber other sections' last-good data** (including across cold starts).

Binding rules per section kind:

1. **`json_render`**:
   - Section `data_key` = bind path. If the resolved value is a full `json-render` spec (`{root, elements}`), it **replaces** the authored spec. Otherwise, element-level `"bind": "<path>"` properties (and `{{path}}` templates) resolve against the `data_key` slice when `data_key` is set, or against the whole frame when omitted.
   - Element-level `"bind"` value resolution:
     - **Object** → shallow-merged over `props`.
     - **Array** → assigned to the component's primary list prop (`MetricGrid`/`Bars`/`Checklist`/`KeyValueList`/`Timeline`/`Steps`/`Tags`/`LinkList`/`FileList`: `items`; `Table`: `rows`; `BarChart`/`LineChart`: `series` if items look like series else derive `{labels, series}` from `[{label, value}]`; `Sparkline`: `values`).
     - **Scalar** → `value` (`Metric`, `Gauge`, `Progress`) or `text` (`Text`, `Heading`).
     - **Missing path** → authored `props` kept, status `missing_key`.
   - Worked examples:
     - `MetricGrid` bound to `kpis`: `{"root":"kpis","elements":{"kpis":{"type":"MetricGrid","bind":"kpis","props":{"items":[]}}}}` with frame `{"kpis":[{"label":"ARR","value":"$482k","trend":"up"}]}`.
     - `BarChart` bound to `daily`: `{"root":"c","elements":{"c":{"type":"BarChart","bind":"daily","props":{"title":"Daily","labels":[],"series":[]}}}}` with frame `{"daily":[{"label":"Mon","value":12},{"label":"Tue","value":19}]}`.

2. **`openui` (64 KiB cap)**:
   - Full frame is exposed as live state `$deck_data` and runtime status as `$deck_status` (`{state, last_frame_at, error}`). Declaring `$deck_data = {}` in source validates and is overwritten by live data. If `data_key` is set, `$deck_data` is that slice.
   - Worked example:
     ```openui
     $deck_data = {}
     root = Card([Header("Overview", $deck_data.updated), Metric("Total", $deck_data.total)])
     ```

3. **`note` (Safe Live Markdown)**:
   - `{{path}}` (and `{{path|default}}`) interpolates dot paths into the frame (`{{total}}`, `{{raw.daily.0.value}}`).
   - Fenced ```` ```json-render ```` and ```` ```mermaid ```` blocks inside a `note` render as diagrams with `{{path}}` interpolation applied first.
   - Setting `data_key` on a `note` with no `{{...}}` placeholders reports `unsupported` in the bind report.
   - Worked example:
     ````markdown
     Total orders: **{{total|0}}**

     ```json-render
     {"root":"g","elements":{"g":{"type":"Gauge","props":{"label":"SLA","value":"{{sla_pct|0}}","max":100}}}}
     ```
     ````

4. **`html` (Strict-CSP Sandboxed Frame)**:
   - Keeps `postMessage({channel:"theuth-deck", kind:"data", payload})` and injects before author scripts:
     `window.theuthDeck = { data, status, onData(fn) -> unsubscribe, onStatus(fn), action(name, args) }` (`onData` fires immediately with last-good if present, then on every frame).
   - Host injects theme CSS variables into `:root` (`--background --foreground --muted --muted-foreground --card --border --primary --accent --chart-1..6 --radius --font-sans --font-mono`) and updates them on theme change.
   - Auto-sizes via `ResizeObserver` (`postMessage({channel:"theuth-deck", kind:"height", px})`) up to section `height` (`80..=2000` px, default cap `2000` px), then scrolls.
   - Exact CSP: `<iframe sandbox="allow-scripts">` (no `allow-same-origin`, no `allow-forms`), `Content-Security-Policy: sandbox allow-scripts; default-src 'none'; connect-src 'none'; form-action 'none'; base-uri 'none'; object-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; media-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'`, `X-DNS-Prefetch-Control: off`.
   - Worked example:
     ```html
     <div id="v" style="color:var(--primary)">—</div>
     <script>window.theuthDeck.onData(d => { document.getElementById('v').textContent = (d && d.total) ?? '—'; });</script>
     ```

**Backend Bind Report & Dry-Run Check**:
- `compute_bind_report(sections, frame, last_frame_at)` in `crates/decks/src/binding.rs` is the backend source of truth, returned in `deck_get`, `deck_read`, `deck_script_check`, and `deck_runtime(op="run_once")`.
- Each section reports `{section_id, title, kind, bind, status: "bound"|"missing_key"|"unsupported"|"no_frame"|"static", last_frame_at, detail, binds?: [{element, path, status}]}`.
- `deck_script_check(deck_id, code)` (agent tool + owner RPC) runs the identical `deck_repl_config` (`session_repl_config`) Monty/ty type check used at runtime/approval plus a no-write dry run of one collection step with real tools, returning `{ok, type_errors[], exception, frame, bind_report}` without requiring approval.
- Recommended authoring happy path: `deck_create` → `deck_section_add` (with binds) → `deck_script_check` → `deck_script_propose` → `deck_read` & `deck_render` (verify `bind_report`, `runtime_summary`, rendered section PNGs, heights, and zero render/console errors).
- **Offscreen Visual Inspection (`deck_render`, `crates/decks/src/render.rs`)**:
  - `deck_render(deck_id, section_id=None, width=None, appearance=None)` (`DIRECT = true`, `Risk::ReadOnly`) lets an agent see a live Deck without borrowing the user's screen. Mirrors `artifact::preview` (`page_preview`): publishes internal wire event `DeckRenderRequested` (`decks.render-requested@1`), waits for `Started` within 2 s (or fast-fails with `"no renderer connected"` when no desktop/web client stream is live) and `Done`/`Failed` within 20 s via owner RPC `answer_deck_render(id, answer, session)`, then publishes `DeckRenderResolved` (`decks.render-resolved@1`).
  - The connected desktop/web client (`components/decks/deck-render-client.tsx`, wired alongside `installPagePreview` in `App.tsx`) mounts the existing Deck section renderers (`DeckSurfaceSection`, `DeckOpenUISection`, `DeckHtmlSection`, `DeckNoteSection`) offscreen at `width` (`240..=1600`, default `960`) with the Deck's last-good frame, waits for them to settle (`html`: height message or 1.5 s; `json_render`/`openui`/`note`: animation frames / pending diagram settle), collects validation/parse/console/`kind:"error"` errors, captures each section to PNG (reusing the app's DOM-to-SVG-`<foreignObject>`-to-Canvas rasterizer from `FenceSnapshot`/`diagram-export`), and replies with `{sections: [{section_id, title, kind, height, png_base64, errors, bind_status}]}`. For `html` sections, `DeckHtmlSection.requestSnapshot` asks the injected iframe bridge (`deck-html-bridge.ts` + `deck-html-snapshot.ts`) to self-snapshot inside the opaque `sandbox="allow-scripts"` frame (inlining computed styles, `<canvas>` bitmaps, `<video>` frames/posters, and inline SVG into `<foreignObject>`, with a host-side SVG rasterization fallback if in-frame canvas drawing is tainted, a 3 s timeout, and an 8 MB base64 cap) and composites any host error banner above it without loosening CSP or sandbox isolation.
  - Server-side `build_tool_output` caps calls at 12 sections, fits/validates each PNG via `tools::images::{fit, save_fitted}`, attaches them via `ToolOutput.files` so the model sees every section image, and returns per-section errors, server-authoritative `bind_status`, rendered `height`, and deck-level `runtime_summary`.

### 2.3 Monty Session Runtime & Single-Owner Execution (`crates/decks/src/{runtime,owner}.rs`)

- Each Deck receives its own persisted `SessionId`, isolated `.monty` dump path (`<data_dir>/decks/runtime/<session_id>.monty`), and isolated per-Deck working/write directory (`<data_dir>/deck-work/<deck_id>`), reusing `agent::repl` (`open_default_pool`, `session_repl_config`, `session_mounts`, `session_tool_specs`, `find_session_tool`, `rebase_dump_stubs`, `tool_result`, `os_answer`).
- **Full tool parity**: Every `ToolCall` / `ListTools` runs directly through `ToolRegistry::Invoke` and `ToolRegistry::ListTools` with the Deck's `SessionId`, exposing the full configured MCP namespace as async Python SDK functions (`mcp__<server>__<tool>` / `tools()` / `help()` / `bindings()`), normal tool policies/approvals, and secret expansion + output redaction (`tools::secrets::redact` / `redact_value`).
- **Portable bounded entrypoints & cooperative builtins**:
  - `on_start(last_state)` — cold start / state restoration entrypoint.
  - `on_step()` — bounded streaming iteration (never one infinite feed; respects worker/inproc clamps).
  - `collect()` — scheduled / one-shot collection entrypoint.
  - `on_action(action, args, ctx)` — interactive action handler on the SAME live checkout.
  - Cooperative host builtins: `deck_emit(payload, durable=False, section=None)`, `deck_metric(name, value, meta=None)`, `deck_checkpoint(state)`, `deck_sleep(seconds)` (strictly validates finite non-negative numeric seconds), `deck_state()`, `deck_last_snapshot()`.
- **Cron & interval scheduling**: `schedule_cron` is evaluated via `croner::Cron` (clamped to `1..=MAX_INTERVAL_SECS`), falling back to `interval_secs` (or mode defaults) when unset.
- **Warm restore + cold fallback**: On startup/restart, `DeckCheckout` attempts warm `.monty` heap restore + `rebase_dump_stubs` when the saved `script_rev`, canonical `revision_sha256`, and actual `.monty` file byte SHA-256 match; on mismatch or corruption, it deletes the stale dump and falls back cleanly to a fresh checkout calling `on_start(last_state)` with the last durable JSON checkpoint.
- **Periodic clean-boundary rollover**: After `CHECKPOINT_ROLLOVER_STEPS` clean step/action boundaries, the checkout dumps heap state, refreshes tool stubs, and rolls cleanly without leaking memory.
- **Single-flight serialization & persisted fencing**: One `DeckOwner` task per Deck owns the checkout exclusively, serializing `on_step`, scheduled `collect`, and `on_action` calls at cooperative boundaries. Every run transition monotonically increments and persists `run_epoch` in SQLite `deck_meta` so post-restart snapshots strictly outrank pre-restart snapshots; stale frames/checkpoints from superseded epochs or deleted Decks are fenced out.
- **Failure / stale semantics**: Collection, step, or durable snapshot persistence failures preserve `last_ok_snapshot_id` and mark `runtime.stale = true` with redacted `last_error` and `consecutive_failures` (with exponential backoff on both initial `Start` and scheduled ticks) without clobbering the last-good snapshot. Durable `deck_emit(..., durable=True)` snapshots bypass transient frame rate limiting and persist atomically inside a SQLite `BEGIN IMMEDIATE` transaction.
- **Tool approval pause surfacing**: `DeckApprovalWatcher` subscribes to `ApprovalRequested` / `ApprovalResolved` on `RuntimeWire` for Deck sessions, immediately transitioning runtime state to `waiting_approval`, pushing `DeckRuntimeEvent::ApprovalPending` to `DeckHub` subscribers, fast-failing concurrent `deck_interact` calls with `WaitingApproval`, and restoring the pre-approval runtime state once resolved via standard `resolve_approval`.

### 2.4 Interactive Actions & Stream Controls

- **Declared actions only**: Every script revision declares `declared_actions: Vec<DeclaredAction>` with `name`, `title`, `description`, JSON `schema`, `mutates_state`, and `allow_while_paused`.
- `deck_interact` validates: (1) home authority (`not_home`), (2) no pending approval (`waiting_approval`), (3) action is declared, (4) `args` match JSON Schema via `jsonschema::validate`, (5) optional `expected_rev` matches active approved revision (`revision_mismatch`), (6) caller-scoped `(deck_id, caller_id, request_id)` idempotency cache in SQLite (`deck_action_idempotency` prevents replay on retry/disconnect and returns `conflict` on mismatched reuse), (7) bounded queue/busy/timeout handling, and (8) `allow_while_paused` when paused.
- **Privacy**: `on_action` return values (and redacted errors) are returned ONLY in the caller's `InteractResponse` (`private: true`); other viewers see shared updates ONLY when Python explicitly invokes `deck_emit(...)`.
- **Stream lifecycle & owner cadence controls**: `deck_runtime_control` (`start`, `pause`, `resume`, `stop`, `run_once`) and `deck_schedule_set(deck_id, interval_secs, cron)` (owner-only `human_press`; updates approved cadence in `[5s, 24h]` or 5-field cron without re-review). `deck_get` / `deck_read` expose `runtime_summary {state: "live"|"paused"|"stopped"|"error"|"pending_review"|"idle", interval_secs, cron, next_run_at, last_frame_at, last_error: {message, at, line?}|null}` alongside `bind_report`. Agents can invoke `pause`, `stop`, and `run_once` (returning `{frame, bind_report, error}`) but never `start`, `resume`, or `deck_schedule_set`.

### 2.5 Hybrid UI, Strict CSP Sandbox, Navigation & Whiteboard Integration

- **Navigation**: `/decks` and `/decks/$id` inside normal harness chrome (`cornerPad`, drag region, `SidebarLead`, `document.title`, popout query params), registered in `nav.ts`, `view-catalog.ts`, `view-title.ts`, and `tileview.rs` (`show_view` / `show_deck` split & popout support). Collapsed left rail has **exactly ONE** `DecksRail` button opening a popover listing recent Decks (capped at `POPOVER_CAP`), `New deck`, `Workspace Pulse (Example)`, and `All decks →`.
- **Native interactive catalog (`crates/surface`)**: Added `ActionButton`, `StreamControls`, `ResultBanner` (60 total components) with strict schema parity across Rust `validate.rs`, TUI `render.rs` (width-wrapped), markdown `export.rs`, and Desktop UI `parse.ts`/`catalog.ts`/`registry.tsx`. Outside `DeckInteractContext` (ordinary chat fences), all three render disabled/inert (`data-deck-inert="true"`).
- **Strict Deck HTML sandbox**:
  - Rust (`crates/desktop/src/pages.rs`): `PageProfile::parse` fails closed; `PageProfile::DeckStrict` (`profile: "deck"`) serves `theuth-page` responses with `Content-Security-Policy: sandbox allow-scripts; default-src 'none'; connect-src 'none'; form-action 'none'; base-uri 'none'; object-src 'none'; frame-src 'none'; child-src 'none'; worker-src 'none'; media-src 'none'; img-src data:; font-src data:; style-src 'unsafe-inline'; script-src 'unsafe-inline'` and `X-DNS-Prefetch-Control: off`. Standard artifact pages remain untouched.
  - UI (`DeckHtmlSection.tsx` + `deck-html-bridge.ts`): `<iframe sandbox="allow-scripts">` (NO `allow-same-origin`, NO `allow-forms`), waits for Tauri `pagePut(..., 'deck')` without falling back to `srcDoc` in Tauri, strips `<base>`, `<noscript>`, and author `http-equiv` `<meta>` tags, blocks top-level/SVG `xlink:href` navigation and form submission, injects locked-down CSP meta + per-`(sectionId, html)` 128-bit hex nonce `window.theuthDeck` bridge (`onData`, `onTheme`/`theme`, bounded height-sync, and `action(name, args)` returning a `Promise` correlated by `requestId` with private result/error — guest `control` remains disabled). Host `parseDeckGuestIntent` enforces `ev.source === iframe.contentWindow`, `ev.origin === 'null'`, active focus + `userActivation`, rate limiting, and plain-JSON payload validation (no arbitrary tool/MCP/RPC calls).
- **First-class OpenUI section (`SectionKind::Openui` / `'openui'`, 64 KiB cap)**:
  - Hosted by `DeckOpenUISection` via `@theuth/apps/renderer` (`AppRenderer` + `OpenUITheme`) with a Deck-only synthetic catalog (`deck-openui-provider.ts`) exposing ONLY `deck_data`, `deck_status`, and the active approved script's `declared_actions` (never session or MCP tools).
  - Static fail-closed `check(source, tools)` rejects unknown tools, mutating `Query` calls, polling intervals on Monty read-only queries, and `Mutation` calls targeting `deck_data`/`deck_status`.
  - Live `dataVersion` ticks call `runtime.refresh(localQueryIds)` strictly for `deck_data`/`deck_status` query IDs so local `$state` is preserved and remote Monty queries are never spammed on high-frequency frames.
  - Mutations require `interactive && !pinned && ctx.trigger === 'press' && ctx.action_id` and an approved active script, passing `expectedRev`, deterministic idempotency `requestId`, and private result/error propagation.
  - Restricted OpenUI library (`deck-openui-library.tsx`) refuses password inputs and raw HTML, blocks dynamic external `http(s)` image URLs across all image-bearing components and markdown, allows only safe `http(s)` `open_url` and clipboard copy, and leaves `@ToAssistant` inert.
- **Cross-format live parity**:
  - **Per-section routing**: `DeckHub` coalesces pending frames per section scope and `useDeckLive` indexes live frames & durable snapshots by section ID/alias alongside global emits while preserving `(run_epoch, seq)` ordering.
  - **Notes/Markdown**: `DeckNoteSection` renders safe static Markdown (`Streamdown` `mode="static"`, `skipHtml`, no raw HTML plugin) with `{{path|default}}` live interpolation from `data_key` and image URL guards, while keeping collaborative editing intact.
  - **JSON-render**: Stable `DisclosureScope` keyed by `section.id` prevents live updates from collapsing disclosures; exact whole-string placeholders (`"{{path}}"`) return prototype-sanitized structured JSON values (arrays/objects/numbers/booleans) while embedded placeholders remain string-safe.
  - **Explicitly unsupported in Decks**: Session-only artifact adapters (`mermaid`, `cells`, whiteboard-in-Deck) are **not** supported in Decks and are rejected by `SectionKind` validation.
- **Whiteboard live card (`CardKind::Deck`)**:
  - `CardKind::Deck` is `in_place = true`, `fits_content = false` in both Rust (`crates/document/src/wb/model.rs`) and UI (`canvas/ops.ts`, `canvas/fit.ts`).
  - `Source::Deck { deck, section, snapshot_id }` stores references ONLY (with validated `[A-Za-z0-9_-]` IDs) — zero script, HTML, or snapshot bytes in the whiteboard Y.Doc.
  - `DeckCardBody` renders the shared `DeckView` (`embedded`, forwarding `interactive`) backed by `useDeckLive`, isolating pointer/keyboard/wheel events only when active (`interactive={editing}`); streaming repaints update React state inside the card with zero whiteboard Y.Doc writes, zero card versions, and zero card resizing/movement. Embedded cards never expose script-approval or trust controls.

### 2.6 Agent Tools & Built-In Onboarding Skill

- 19 native tools in `crates/decks/src/tools.rs`: `deck_list`, `deck_create`, `deck_read`, `deck_render` (`DIRECT = true`, offscreen section PNG screenshots + render/console errors + bind status + height + `runtime_summary`), `deck_section_add`, `deck_section_patch`, `deck_section_move`, `deck_section_archive`, `deck_section_delete`, `deck_archived_purge`, `deck_section_history`, `deck_focus`, `deck_script_check`, `deck_script_propose`, `deck_script_read`, `deck_script_run`, `deck_runtime`, `deck_interact`, and `show_deck` (`DIRECT = true`, opens `/decks/<id>` via `artifact::layout::call`).
- Bundled binary-owned onboarding skill `crates/decks/decks.md` installed/refreshed on startup (`first_run` in `crates/theuth/src/main.rs`) and discoverable via `list_skills` / `load_skill("decks")` and the Skills UI. Guides agents to interview the user, discover real existing MCP/tools/secrets/OAuth connections, label synthetic example data honestly, use sustained triggers & OpenUI sections appropriately, and work with reviewed or owner-trusted Decks.

---

## 3. As-Built Implementation Map

- **Document & Whiteboard**: `crates/document/src/deck/mod.rs`, `crates/document/src/{meta.rs,lib.rs,actor.rs,hub.rs}`, `crates/document/src/wb/{model.rs,place.rs,engine.rs,outline.rs,tools.rs}`, `crates/artifact/src/tileview.rs`.
- **Surface Catalog**: `crates/surface/src/{spec.rs,validate.rs,catalog.rs,prompt.rs,render.rs,export.rs,slack.rs,lib.rs}`, `crates/surface/visualize.md`, `crates/surface/fixtures/json-render/valid-deck-controls.json`, `crates/surface/tests/golden/valid-deck-controls-w{60,100}.txt`.
- **Agent REPL Extraction**: `crates/agent/src/repl.rs` (pub helpers for pool, mounts, tool specs, stub rebasing, tool results, OS answers, and `test_pool`).
- **Decks Engine Crate**: `crates/decks/src/{lib.rs,binding.rs,model.rs,store.rs,hub.rs,render.rs,runtime.rs,owner.rs,triggers.rs,mesh.rs,example.rs,rpc.rs,tools.rs}`, `crates/decks/decks.md`.
- **Desktop Sandbox, Wire & App Wiring**: `crates/desktop/src/pages.rs`, `crates/theuth/src/main.rs`, `crates/theuth/harness.md`, `crates/theuth/Cargo.toml`, `crates/theuth/tests/wire_exposure.rs`, `crates/theuth/tests/fixtures/wire/*`.
- **Desktop UI**: `crates/desktop/ui/src/components/decks/*`, `crates/desktop/ui/src/components/sidebar/{Decks.tsx,Decks.test.ts,AppSidebar.tsx}`, `crates/desktop/ui/src/components/library/Overview.tsx`, `crates/desktop/ui/src/components/chat/surface/{deck-context.ts,catalog.ts,parse.ts,registry.tsx,JsonRenderFence.tsx}`, `crates/desktop/ui/src/components/whiteboard/{add.ts,CardSheet.tsx,OutlineView.tsx,canvas/model.ts,canvas/ops.ts,canvas/lod.ts,canvas/CardNode.tsx,canvas/cards/bodies.tsx}`, `crates/desktop/ui/src/lib/{pages.ts,nav.ts,view-catalog.ts,view-title.ts}`, `crates/desktop/ui/src/routes/{decks.tsx,decks_.$id.tsx}`.

### 3.1 Security, Runtime Hardening & Permanent Per-Deck Owner Trust (As-Built)

- **RPC & subscription authorization (B1)**: Every `DecksApi` method and `deck_subscribe` enforces `owner_only` (authenticated, non-closed owner peer); security-sensitive transitions (`deck_script_approve`, `deck_script_reject`, `deck_runtime_control`, `deck_trust_set`, `deck_move_home`, `deck_source_register`, `deck_source_remove`, and mutating `deck_interact` actions with `mutates_state: true`) additionally enforce `human_press` on the RPC path (rejecting share guests, engine-internal peers, closed peers, and `Forwarded` calls), while leaving the explicit `Risk::Mutating` `DeckInteractTool` agent tool path intact. `UnsubGuard` is armed before `pending.accept()` so failed handshakes never leak subscribers.
- **Permanent per-Deck owner trust (`deck_trust_grants`, `deck_trust_audit`, `deck_trust_set`)**:
  - Strictly owner-only (`human_press` in full-page UI on the Deck's authoritative home engine; disabled/rejected on non-home viewers, never exposed on embedded whiteboard cards or as an agent tool or CRDT op).
  - Strictly machine-local in SQLite: grants never replicate via Yjs/CRDT, never transfer on `deck_move_home` (which revokes local trust on home change and cancels in-flight calls), and mesh source nodes require separate local grants.
  - When enabled: preserves current activity (never silently starts a paused/stopped Deck), auto-approves subsequent `deck_script_propose` revisions with canonical `revision_sha256` + `code_sha256` recorded in immutable `deck_trust_audit`, resets trigger states on revision replacement, and pins `SetApprovals { enabled: false }` on the Deck's `SessionId` while keeping non-bypassable `ToolRegistry` safeguards (`human_only`, `always_ask`, hard `Deny` risk caps, isolated `deck-work/<deck_id>`, blocked re-entrant `deck_*`/`DIRECT_ONLY` tools, secret redaction, and OS permissions) intact. Routine approvals remain governed separately by routines.
  - On revoke: immediately cancels in-flight tool calls (`CancelCalls` + `ForgetSession`) and active Monty execution via per-Deck cancellation token, restores `approvals=true`, bumps `run_epoch`, stops the runtime while keeping `last_snapshot` visible, logs a `revoked` audit row, and returns future proposals to `pending_review`.
- **Protected internal state & fail-closed path resolution (B2)**: `tools::seat::real` anchors relative paths and resolves components left-to-right (failing closed `None` on empty/root escape). `tools::seat::refuse_internal_state` and `ToolRegistry` hard-refuse all writes into `<data_dir>/decks` (including `<nonexistent>/..` traversals), with post-`create_dir_all` re-checks in `WriteFile::call`.
- **Canonical revision & `.monty` integrity (B2, B3)**: Every `ScriptRevision` persists and recomputes `code_sha256` and canonical `revision_sha256` over `(code, declared_actions, triggers, mode, interval_secs, schedule_cron)` on every SQLite load and approval. Warm `.monty` restore additionally verifies the actual `.monty` file bytes SHA-256 against `monty_dump_sha256`, deleting tampered files and falling back cleanly to cold `on_start(last_state)`.
- **Digest-bound, pending-only, manual-only approval (B3)**: In reviewed mode, `deck_script_approve(deck_id, rev, expected_digest)` runs inside `BEGIN IMMEDIATE`, requires `status = 'pending_review'` (prior pending proposals are atomically marked `superseded` on new proposals), verifies `expected_digest == revision_sha256`, stops any prior revision, resets trigger states, and leaves `schedule_enabled = 0, stream_enabled = 0` until explicit owner `Start`. Agent `deck_runtime` restricts `op` to `AgentRuntimeOp::{Pause, Stop, RunOnce}` (no `start`/`resume`).
- **Deadlock-free supervision & re-entrancy isolation (B4)**: `DeckSupervisor` reads `GetDeck`/`ListDecks`/`SubscribeDeckMsg` from a lock-free `LiveDeckCache` without awaiting `DeckOwner`, fast-fails `InteractMsg` when pending approvals exist, sends `RevisionApproved` non-blockingly, and excludes `DIRECT_ONLY`, `deck_*`, and `show_deck` from Deck scripts while keeping full normal session & MCP tool parity.
- **Caller-scoped idempotency privacy (B7)**: `deck_action_idempotency` is keyed by `(deck_id, caller_id, request_id)` and checks `(action_name, args_sha256, script_rev)` so one caller never reads another caller's private result and mismatched key reuse returns `InteractErrorCode::Conflict`.
- **Safe rollover & cold recovery (B8)**: If a rollover heap dump exceeds `DUMP_HARD_BYTES`, `maybe_refresh_or_rollover` returns `Err("rollover_dump_too_large")` instead of installing an empty VM, prompting `DeckOwner` to clear `.monty` metadata and cold-start `on_start(last_state)`.
- **Per-Deck isolation, lifecycle & boot recovery (H1–H4, H9–H10, M1–M3, L1, L3)**: Each Deck runs with isolated `<data_dir>/deck-work/<deck_id>` as `cwd`/`write_root` and per-session approval policy pinned (`approvals=true` by default and on all non-home engines; `approvals=false` only when locally trusted on home); phantom Decks are rejected; `DocumentChanged { deleted: true }` tears down SQLite, `.monty`, spill, work dir, hub state, and seat before broadcasting `Closed { reason: "deck_deleted" }`; startup awaits `RecoverEnabledDecksMsg` (indexing all live Deck sessions/seats and resuming previously enabled Decks on home), honors `decks.enabled`, and wires `DecksPlugin` into `cli.acp`; `DeckHub` coalesces unread `pending_frames` per section scope, clears on `Snapshot`/`Sync`/`Closed`, and prunes empty maps; all script/emit/stdout/action-return/interval caps and `checked_add`/`checked_sub` arithmetic are enforced; concurrent tool approvals queue per Deck and restore the exact pre-approval `RuntimeState`; `rebase_dump_stubs` uses sentinel-delimited managed blocks (`STUBS_BEGIN`/`STUBS_END`) supporting both `async def` and sync `def`.

### 3.2 Native Mesh Decks (Single Authoritative Home + Multi-Source Nodes)

- **Single authoritative home (NOT CRDT-elected)**: Deck documents/sections continue replicating through `DocumentActor` hub/relay (`DocKind::Deck.homed() == true`), while runtime execution, trust grants, trigger state writes, and routine dispatch belong exclusively to the Deck's persisted `home_engine_id` (and `home_epoch`). Non-home engines may render/read/subscribe and keep the last-good Deck visible when home is offline, but refuse source ingest, runtime controls, enabling trust, interactive actions (`InteractErrorCode::NotHome`), source registration, and boot auto-resume (pausing execution rather than dual-home firing).
- **Typed source identity & authenticated binding**: Registered `DeckSourceRegistration` records (`deck_sources`) bind each `source_id` to an `engine_id`. Incoming `deck_source_ingest` calls derive the caller's engine identity strictly from the authenticated mesh transport (`agent::rpc_forward::Forwarded(PeerId)` on `theuth/rpc/1`, or local engine ID for local owner calls) and never trust an engine ID from untrusted RPC args. Full session tools and MCP servers remain strictly **local** to each source engine — there is no distributed Python VM and no remote raw tool access.
- **Home ingest dedup, epoch fencing, redaction & caps**: Home validates deck existence, home ownership, registration, authenticated engine binding, payload caps (`MAX_SOURCE_PAYLOAD_BYTES`, `MAX_HEARTBEAT_PAYLOAD_BYTES`), metric caps (`MAX_SOURCE_METRICS`), and per-source rate limits, and redacts all payloads/sections/errors before persistence or fanout. Events are deduplicated persistently by `(deck_id, source_id, source_epoch, seq)` in `deck_source_dedup`; duplicate retries return the exact persisted `IngestSourceAck` without duplicating frames, snapshots, or trigger fires. Monotonic `source_epoch` fencing rejects older epochs (`IngestStatus::RejectedStaleEpoch`).
- **Local source runtime, bounded offline spool & replay invariants**: `DeckSourceRuntime` runs Monty locally on the source engine with its local `ToolRegistry`, allocates a monotonically increasing persisted `source_epoch`, and buffers events in a bounded SQLite offline spool (`deck_source_spool`, enforcing `max_events`/`max_bytes` backpressure) when home is unreachable. On reconnect, `flush_spool` drains strictly in `(source_epoch ASC, seq ASC)` order with `replay: true`. Replayed history transitions the source to `Replaying` (`is_healthy() == false`) and **never** marks a source `Live`, never emits fresh live snapshots, and never opens, advances, or fires a fresh sustained-time threshold breach. Heartbeat/liveness sweeps (`Live -> Stale -> Offline`) clear in-progress sustained windows when a source goes `Stale` or `Offline`.
- **No automatic failover; explicit cold-start `deck_move_home`**: There is no automatic failover. Explicit owner transfer (`deck_move_home`) requires both `confirm_cold_start = true` and `verify_local_mcp_and_approvals = true`, stops any prior owner, cancels in-flight tool calls, revokes local trust grants (never transferring trust), clears `.monty` heap dumps for mandatory cold start, verifies local tool/approval seating, bumps `home_epoch` + `run_epoch`, clears in-flight sustained windows, and leaves auto-resume disabled (`requires_owner_start = true`).
- **Delivery & dispatch semantics (no distributed exactly-once)**: Mesh Decks do **not** provide distributed exactly-once execution. They provide **at-least-once source delivery with persistent deduplicated home ingest and persistent deduplicated dispatch** keyed by `(deck_id, source_id, source_epoch, seq)` and `(deck_id, trigger_key, source_id, source_epoch, seq)`. Downstream side-effecting routines must still treat dispatch keys as idempotency tokens.
- **Trigger integration (`SourceTriggerAdapter` + `TriggerSpec`)**: Home ingest evaluates fresh authenticated per-source samples through `SourceTriggerAdapter` (`classify_trigger_evidence` + host `TriggerSpec` sustained-trigger evaluator), dispatching existing owner-reviewed routines via `schedule::FireTrigger` without duplicating transport, auth, dedup, epoch fencing, or replay/liveness rules. Per-source scope (`source_id`) is supported natively; multi-source `any`/`all`/`quorum`/`aggregate` scopes remain a documented follow-up.

---

## 4. Honest Remaining Limitations & Follow-Ups

1. **Browser / Relay web CSP for HTML sections**: In the Tauri desktop app, strict HTML sections are served via the dedicated `theuth-page` custom protocol with `PageProfile::DeckStrict` HTTP CSP (allowing inline scripts inside an opaque-origin `sandbox="allow-scripts"` frame with zero network/form/parent access). In the browser relay SPA (`crates/relay/src/web.rs`), `srcDoc` iframes inherit the parent SPA's HTTP CSP (`default-src 'self'` without `script-src 'unsafe-inline'`), so interactive inline scripts in HTML sections require Tauri desktop rather than weakening the parent relay SPA's XSS defense.
2. **Unsupported session artifact adapters**: `mermaid`, `cells`, and whiteboard-in-Deck adapters are intentionally unsupported in Decks; sections are restricted to `json_render`, `openui`, `note`, and strict-CSP `html`.
3. **Real-time Yjs section sync in Desktop UI**: Full-page Deck views currently load sections via `deck_get` and refresh on `decks.changed@1` events (with per-section optimistic CAS via `deck_section_patch`), rather than opening a live browser `Y.Doc` provider for character-level note typing. The backend `DocKind::Deck` already lives in `DocumentActor` with full `yrs` updates, so binding a live `y-provider` in `DeckView` is incremental.
4. **Whiteboard "+ Add Deck" picker UI**: Agents and tests can place `CardKind::Deck` cards on whiteboards via `wb_place` / `addCard`, and whiteboards render and open them live; adding a dedicated "+ Add → Deck" modal picker in the whiteboard cluster toolbar is a small UI follow-up.
5. **Script editor UI**: Owners can review, approve, approve-and-start, and reject proposed script revisions in the Deck UI, and agents/RPC can propose new revisions; an inline CodeMirror script editor in the Script drawer for direct human Python authoring is a follow-up.
6. **External SaaS / OAuth discovery wizard**: The bundled `decks.md` skill guides agents to use existing Theuth MCP/secrets/OAuth flows; an interactive one-click integration discovery wizard is optional follow-up per the product contract.
7. **Mesh Deck follow-ups**: Multi-source aggregation/quorum trigger scopes (`any`/`all`/`quorum`/`aggregate`) and automatic background source daemon management/provisioning UI remain follow-ups. No automatic failover and no distributed exactly-once execution (persistent deduplicated dispatch only).
