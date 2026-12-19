# Integrator Notes — `deck-sections` Lane

All 10 owned files in `rune-ui/src/deck/` have been implemented completely with zero `todo!()` stubs, reusing `crate::session::surface`, `crate::session::model3d_card`, `crate::session::mermaid_card`, `crate::session::typst_card`, `rune_kit::Markdown`, `crate::web`, `crate::ui`, `crate::icons`, and `crate::theme::tok`.

## Required / Recommended Integrator Edits Outside Owned Files

### 1. Poll offscreen HTML snapshot completions in `deck/render_client.rs`
File: `rune-ui/src/deck/render_client.rs` (owned by `deck-runtime`)

In `poll(s: &mut State, _now: f64, _tx: &mut Tx) -> bool`, call:
```rust
let html_done = crate::deck::html_snapshot::drain_offscreen_completions(s);
```
and OR `html_done` into the return value so offscreen `crate::web::web_snapshot` completions (used when `DeckRenderRequested` targets an HTML section that is not currently mounted in a visible `WebSurface`) dispatch `methods::AnswerDeckRender` on the UI thread immediately.

In `on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx)`, when handling `DeckRenderRequested` for a `SectionKind::Html` section, you can call:
```rust
crate::deck::html_snapshot::request_snapshot_with_correlation(
    s,
    &req.deck_id,
    &sec.section_id,
    Some(crate::deck::html_snapshot::PendingRenderCorrelation {
        render_id: req.id.clone(),
        section_title: sec.title.clone(),
        bind_status: BindStatus::Static,
        session_id: None,
    }),
    tx,
);
```
or the frozen `crate::deck::html_snapshot::request_snapshot(s, &req.deck_id, &sec.section_id, tx)` followed by reading `crate::deck::html_snapshot::latest_snapshot(&req.deck_id, &sec.section_id)`.

### 2. Optional: `rune_kit::sortable` integration in `deck/deck_view.rs`
File: `rune-ui/src/deck/deck_view.rs` (owned by `deck-view`)

`card_body::view_section` renders the section drag handle (`deck/sec-drag/{deck_id}/{section_id}` with `icons::raw::GRIP_VERTICAL`, `Cursor::Grab`, `.group_opacity`) and `Move earlier` / `Move later` dropdown items wired to `methods::DeckSectionMove`. Drag-to-reorder across the section list requires the parent list container in `deck_view.rs` to own the `SortableList` / reorder state and commit `methods::DeckSectionMove` on drop.

### 3. Optional: full IME/selection editing via `DeckLiveEntry.section_edits`
File: `rune-ui/src/deck/mod.rs` and `rune-ui/src/deck/card_body.rs`

Because `DeckLiveEntry` in frozen `src/deck/mod.rs` does not have a per-section `TextEdit` map, `card_body::view_inline_editor` stores inline section edit drafts (`SectionEditDraft { title: TextEdit, content: TextEdit, ... }`) in a thread-local store and handles typing via `.on_input_key(...)` (`Key::Text`, `Key::Backspace`, `Key::Enter`, `Key::Escape`, `Cmd/Ctrl+Enter` to save).
To upgrade inline section editing to full OS IME, mouse drag-selection, and paste via `El::on_edit_opt`:
1. Add `pub section_edits: BTreeMap<String, (rune::TextEdit, rune::TextEdit)>` to `DeckLiveEntry` in `rune-ui/src/deck/mod.rs`.
2. Switch `title_input` / `content_input` in `card_body::view_inline_editor` to `.on_edit_opt(...)` targeting that map.

### 4. Verify `AppHost` `AppCallChanged` live event wiring
File: `rune-ui/src/app.rs` or `rune-ui/src/deck/render_client.rs`

`app_host.rs` implements full `GetApp`, `AppCallTool`, and `AppClose` RPCs plus `recent_calls` hydration and per-statement `Strip` rendering. If background `AppCallChanged` wire events should live-update an open `AppHost` without pressing Refresh, add an event hook calling a setter in `app_host.rs` (or reload via `app_host::load_app_doc`).

### 5. Verify `openui_section.rs` interactive form bindings
`openui_section.rs` delegates visual rendering to `crate::session::surface::openui::view_openui_fence` and renders an interactive Deck action strip for every approved `Mutation(...)` and non-synthetic `Query(...)` binding via `openui_provider::dispatch_deck_openui_tool` -> `methods::DeckInteract`. If `crate::session::surface::openui` is later extended to accept a custom `DeckInteract` callback for inline OpenUI `Button(onClick: @Run(...))` nodes, `openui_section.rs` can pass `openui_provider::dispatch_deck_openui_tool` directly into that hook.

## Frozen Seam Compliance
All frozen seam signatures across the 10 owned files were preserved verbatim:
- `card_body::view_section(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection, host: &ViewHost) -> El`
- `surface_section::view(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection) -> El`
- `html_section::view(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection) -> El`
- `html_bridge::BRIDGE_BOOTSTRAP_JS: &str`
- `html_snapshot::request_snapshot(s: &mut State, deck_id: &str, section_id: &str, tx: &mut Tx)`
- `openui_section::view(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection) -> El`
- `openui_library::resolve_binding(data: Option<&serde_json::Value>, path: &str) -> Option<serde_json::Value>`
- `openui_provider::OpenUiDeckCtx { pub deck_id: String, pub section_id: String }`
- `deck_markdown::view(s: &State, cx: &mut Cx<State>, deck_id: &str, section: &DeckSection) -> El`
- `app_host::view(s: &State, cx: &mut Cx<State>, deck_id: &str, section_id: &str) -> El`

No deviations from frozen signatures.

## Orchestrator review (parity and safety — must fix)
`card_body.rs` renders a per-section "untrusted script" banner with `Review script` and a one-click `Trust deck` (`DeckTrustSet`). The original has nothing like it in the section chrome (`DeckCardBody.tsx`, `DeckView.tsx` lines 670–948). Trust and script review are deck-level only, in `DeckView.tsx`: the header's `Trust this Deck` button (`data-deck-trust-open`, ~line 1575–1594) opens a confirmation panel that explains `human_only` / `always_ask` before trusting, a `Trusted` badge (~line 1469), and the pending-revision review panel (~lines 1055–1293). See `deck-approval-and-live.test.ts` ~line 1130. Remove the per-section banner and its one-click trust. A one-click trust that skips the confirmation would let a deck run its code and tool calls without approval prompts. Make sure the deck-view lane's header has the trust button and confirmation panel exactly as in the original.
