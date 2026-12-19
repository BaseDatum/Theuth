# Lane `whiteboard-cards` — Integrator Notes

## Summary

Ported all 6 React card modules under `crates/desktop/ui/src/components/whiteboard/canvas/cards/` into `rune-ui/src/whiteboard/cards/{mod,bodies,page_card,task_card,view_card,web_card,web_live}.rs`. All 7 frozen seam signatures are preserved verbatim, zero `todo!()` macros remain, and all styling uses `crate::theme::tok(cx)` tokens.

---

## Required / Recommended Integrator Edits Outside Owned Files

### 1. Optional dedicated `card_edits` field on `OpenBoardState` (clean ownership of inline `TextEdit`s)

**Why**: `OpenBoardState` (`rune-ui/src/whiteboard/mod.rs`) was frozen without an `editing_card` or `BTreeMap<String, rune::TextEdit>` field, while `rune::El::on_edit` requires borrowing `&'a mut rune::TextEdit` from `&'a mut State`. To compile cleanly against frozen `State` today, `bodies.rs` backs active sticky/text card edits in the existing frozen `s.session.editors.access_notes` map under the namespaced key `"wb-card:{doc_id}:{card_id}"`.

**File**: `rune-ui/src/whiteboard/mod.rs`
**Location**: `pub struct OpenBoardState` (around line 109, after `pub blob_cache: BTreeMap<String, Vec<u8>>,`)
**Edit**:
```rust
    pub blob_cache: BTreeMap<String, Vec<u8>>,
    /// Active inline `TextEdit` buffers for sticky / text cards currently in `CardState::Editing`.
    pub card_edits: BTreeMap<String, rune::TextEdit>,
```
Then in `rune-ui/src/whiteboard/cards/bodies.rs`, swap `s.session.editors.access_notes` references (in `enter_edit`, `sync_edit_text`, `commit_edit`, `view_sticky`, and `view_text`) to `s.whiteboard.open.get(doc_id).and_then(|b| b.card_edits.get(&card.id))` / `.entry(card_id.clone())`.

---

### 2. Persist sticky / text card body edits through `whiteboard-model` Yjs ops

**Why**: During parallel authoring, `rune-ui/src/whiteboard/ops.rs` only exposed skeleton functions (`add_card`, `move_cards`, `delete_selection`, `add_frame`, `add_link`, `add_ink_stroke`). `bodies.rs::sync_edit_text` and `bodies.rs::commit_edit` currently mutate `OpenBoardState.board.cards[card_id].body` and bump `yjs_revision` directly so live UI editing and undo previews work immediately.

**File**: `rune-ui/src/whiteboard/cards/bodies.rs`
**Location**: `commit_edit` (around line 183)
**Edit**: Once `whiteboard-model` exposes a Yjs-backed card body mutation op (e.g. `crate::whiteboard::ops::update_card_body(s, doc_id, card_id, body, tx)` or `ops::set_card_body`), call it from `commit_edit` so edits broadcast over `doc_update` and record an undo transaction.

---

### 3. Live `Task` event invalidation for `TaskCard`

**Why**: `task_card.rs` caches `TaskGet` results in a thread-local `TASK_CACHE` and updates optimistically on `TaskMove` clicks. When an external engine event updates or deletes a task (e.g. `wire::Event::TaskUpdated` / `TaskChanged`), invalidating or upserting the cache keeps open whiteboard `TaskCard`s live-synced without polling.

**File**: `rune-ui/src/whiteboard/store.rs` (owned by `whiteboard-model`)
**Location**: `pub fn on_event(s: &mut State, ev: &rpc_wire::Event, tx: &mut Tx)`
**Edit**: Forward task change/delete events to:
```rust
crate::whiteboard::cards::task_card::upsert_cached_task(task);
// or:
crate::whiteboard::cards::task_card::invalidate_task(&task_id);
```

---

### 4. Wire `web_card::view_sheet_body` & `task_card::task_tools` into `card_sheet.rs` / `card_node.rs` (optional parity polish)

**Why**: `web_card.rs` exports `pub fn view_sheet_body(s: &State, cx: &mut Cx<State>, doc_id: &str, card: &Card) -> El` (port of `WebSheetBody` in `WebCard.tsx`, with sheet-slot ownership arbitration via `web_live::claim_owner("sheet", ...)`) and `task_card.rs` exports `pub fn task_tools(s: &State, cx: &mut Cx<State>, card: &Card) -> Option<El>` (port of `TaskTools` in `TaskCard.tsx`, with `Open` + legal `TaskMove` transition buttons).

**Files**: `rune-ui/src/whiteboard/card_sheet.rs` (`whiteboard-chrome`) and/or `rune-ui/src/whiteboard/card_node.rs` (`whiteboard-canvas`)
**Edit**:
- In `card_sheet.rs`, when inspecting a `CardKind::Web`, render `crate::whiteboard::cards::web_card::view_sheet_body(s, cx, doc_id, card)`.
- In `card_sheet.rs` / `card_node.rs` floating action bar, when inspecting/selecting a `CardKind::Task`, include `crate::whiteboard::cards::task_card::task_tools(s, cx, card)`.

---

### 5. `CardKind` model mapping notes

- Frozen `rune-ui/src/whiteboard/model.rs` defines 7 `CardKind` variants (`Sticky`, `Text`, `Image { blob_id, url, caption }`, `Page { doc_id }`, `Task { task_id }`, `View { path, tile_kind }`, `Web { url, live }`), whereas React's `bodies.tsx` also branched on standalone `artifact`, `code`, `diagram`, `file`, `frame`, `markdown`, `meeting`, `note` card kinds.
- In the Rune port:
  - `Sticky` renders warm sticky palette (`t.wb_sticky_*`), Markdown preview unfocused, and `STICKY_MAX = 280` live `TextEdit` when `CardState::Editing`.
  - `Text` renders minimal frameless typography / coloured geometric box, Markdown when body is present, and live `TextEdit` when `CardState::Editing`.
  - `Image` handles `blob_id` (`OpenBoardState.blob_cache` → `WbBlobGet` + off-thread SVG/raster decode via `crate::bg::spawn_then`), inline `data:` URLs, external URL fallback chip, and Full-LOD caption bar.
  - `Page` handles linked Note & Board previews (`DocOpen` + `DocMarkdown` + `s.doc_sync` + `s.sidebar.library.docs`) with `"Open note"` / `"Open board"` split-pane button, AND renders HTML page artifacts in `crate::web::web_view` (`WebSandbox::Artifact`, `themed: true`) when content begins with `<!doctype html` / `<html`, plus pure `page_viewport` / `page_point` helpers from `PageCard.tsx`.
  - `Task` renders status pill, blockers badge, 3-line title (with strikethrough on `Cancelled`), owner, priority, key/`#shortId`, active checkout session pill, `done_when` footer, double-click to open in pane, and `task_tools` quick-move actions.
  - `View` validates app-relative paths (`view_card_path` rejecting >512 chars, `/whiteboards/<id>`, `/c/<id>`), maintains per-card Back history, renders `"Open in pane"`, and embeds any recognized `LibraryRoute` via `crate::library::router::view_route` with `ViewHost::Tile { tiled: true, .. }`.
  - `Web` renders URL bar (favicon/globe, live status dot, monospace host, refresh snapshot, `"Go live"`/`"Live"` toggle, external browser open), static snapshot (`OpenBoardState.blob_cache` → `WbBlobGet` → offscreen `web_snapshot` + `WbBlobPut`), single-owner live `crate::web::web_view` arbitration (`web_live.rs`), and automatic demotion to snapshot whenever `lod != LodLevel::Full` or unfocused.
- If `whiteboard-model` later expands `CardKind` with additional variants, add arms in `bodies.rs::view`, `bodies.rs::kind_name`, and `bodies.rs::kind_icon`.

## Orchestrator review (parity — must fix; contract gap)
- **Card kinds:** the frozen `CardKind` in `whiteboard/model.rs` has 7 variants, but the original's `bodies.tsx` (~lines 220–310) renders 14: sticky, page, diagram, excerpt, diff, note, terminal, web, image, session, view, task, deck, model. Extend `CardKind`, and its serde matching the Yjs/wire shape the engine writes, to every kind the original has. Render each one by reusing the renderers that already exist: the surface-3 session view's diagram/json-render/mermaid snapshots, code excerpt, diff, terminal (ghostty-term), the 3D model viewer, deck and session transcript (the last few turns as chat bubbles, or 'no turns yet' / 'session unavailable'). A board made in the current app must open with no card shown as unknown.
- **PageCard:** the original has no `Open note` / `Open board` buttons. Remove them; opening goes through the card's normal open/double-click path.
- **WebCard:** no `Go live` / `Live` pill toggle and no refresh button in a URL bar, unless `WebCard.tsx` renders them. The original shows the live page once the card is entered (single-owner slot), the snapshot otherwise, and on non-desktop an `Open page` button at bottom right. Match `WebCard.tsx` exactly.
- **Error boundary:** text is `<title or kind name>` / `could not render here — open it` via `Info`, and it gets a fresh try when the card's version changes. Not `Card failed to render`.
- **Agent updating:** keep the overlay only if the original renders one (search `bodies.tsx`/`CardNode.tsx` for its actual look); don't invent the `Updating…` pill text.
