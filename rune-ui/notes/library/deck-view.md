# Integrator Notes — `deck-view` Lane

All 6 owned files in `rune-ui/src/deck/` have been implemented completely with zero `todo!()` / `unimplemented!()` stubs and zero new Cargo dependencies:

- `rune-ui/src/deck/bind_badge.rs` ← `crates/desktop/ui/src/components/decks/DeckBindBadge.tsx` (`DeckBindBadge` + `DeckBindInspectBar`)
- `rune-ui/src/deck/interval_picker.rs` ← `crates/desktop/ui/src/components/decks/DeckIntervalPicker.tsx` (`DeckIntervalPicker`)
- `rune-ui/src/deck/pin_dialog.rs` ← `crates/desktop/ui/src/components/decks/DeckPinDialog.tsx` (`DeckPinDialog` + full ~170-icon catalog)
- `rune-ui/src/deck/decks_list.rs` ← `crates/desktop/ui/src/components/decks/DecksList.tsx` + `routes/decks.tsx`
- `rune-ui/src/deck/frontpage_settings.rs` ← `crates/desktop/ui/src/components/decks/FrontPageSettingsPanel.tsx` (+ modal wrapper for `/frontpage`)
- `rune-ui/src/deck/deck_view.rs` ← `crates/desktop/ui/src/components/decks/DeckView.tsx` + `routes/decks_.$id.tsx` + `routes/decks_.$id.$.tsx` + `routes/frontpage.tsx`

---

## Required Integrator Edit Outside Owned Files

### 1. Add `pub view: deck_view::DeckViewUiState` to `DeckState` in `rune-ui/src/deck/mod.rs`

Because Rune's `El::on_edit` / `CodeEditor::on_edit_opt` require `for<'a> Fn(&'a mut State) -> &'a mut TextEdit` (or `Option<&'a mut TextEdit>`) rooted in `crate::app::State`, all `TextEdit` input buffers and transient view/draft states for the 6 deck views live in `pub struct DeckViewUiState` (`#[derive(Default)]`) defined in `rune-ui/src/deck/deck_view.rs` and accessed via `s.deck.view`.

**Exact edit in `rune-ui/src/deck/mod.rs` (inside `pub struct DeckState`, ~lines 77–87):**

```rust
#[derive(Default)]
pub struct DeckState {
    pub list_loaded: bool,
    pub list_loading: bool,
    pub list: Vec<DeckSummary>,
    pub open: BTreeMap<String, DeckLiveEntry>,
    pub frontpage: Option<FrontpageGetResult>,
    pub frontpage_loading: bool,
    pub frontpage_settings_open: bool,
    pub frontpage_query: String,
    pub view: deck_view::DeckViewUiState,
}
```

No other edits to `rune-ui/src/deck/mod.rs`, `app.rs`, `theme.rs`, `icons.rs`, or `Cargo.toml` are required. `deck::on_key` already delegates to `deck_view::on_key(s, k, tx)`, and `deck::{view_list, view_detail, view_frontpage}` already delegate to `decks_list::view`, `deck_view::view`, and `deck_view::view_frontpage`.

---

## Integration & Parity Notes for the Final Pass

1. **Section card chrome deduplication with `deck-sections` (`card_body::view_section`)**:
   - In the React source, `DeckView.tsx`'s `SectionItem` owns the section card chrome (header, `DeckBindBadge`, `DeckBindInspectBar`, Focus/Edit/More actions, and CAS inline editor with conflict Reload/Overwrite), while `DeckCardBody.tsx` renders only the inner body (`Surface` / `OpenUI` / `Html` / `Model3d` / `Markdown`).
   - `deck_view.rs`'s `section_card_el` mirrors React's `SectionItem` and mounts `card_body::view_section(s, cx, deck_id, sec, host)` inside the card body container.
   - Because `deck-sections` implemented card-level chrome inside `card_body::view_section` as well (see `rune-ui/notes/library/deck-sections.md`), during integration please verify that a section card does not render duplicate headers (either strip the outer chrome from `card_body::view_section` to match `DeckCardBody.tsx`, or delegate the header strip from `section_card_el`). Keeping trust/script review strictly at the deck header level in `deck_view.rs` (with its explicit confirmation panel explaining `human_only` / `always_ask` before calling `methods::DeckTrustSet`) matches the React safety model.

2. **Optional live-data / runtime wiring with `deck-runtime` (`store.rs`)**:
   - `deck_view.rs` currently reads `DeckLiveEntry` (`detail`, `live_data`, `selected_snapshot_id`, `script_drawer_open`, `archive_drawer_open`, `settings_open`, `add_section_open`, `history_section_id`, `pin_dialog_open`) directly and computes `SectionBindReport` from `live_data` / `detail`.
   - `deck-runtime`'s `store.rs` now also exposes `store::runtime_summary_for_deck(s, deck_id)`, `store::bind_reports_for_deck(s, deck_id)`, `store::effective_live_data(s, deck_id, section_id)`, `store::live_snapshot(deck_id)`, and `store::refresh_mesh_status(s, deck_id)`.
   - During integration, `deck_view.rs` can optionally swap its local `compute_bind_report` / `detail.runtime` reads to prefer `store::bind_reports_for_deck` and `store::runtime_summary_for_deck` so live WebSocket/RPC stream updates (`DeckRuntimeStatus`, `DeckSourceStatus`, `PendingApproval`, `DeckMeshStatus`) flow automatically without waiting for a `DeckGet` reload.

3. **RPC calls**:
   - All 25 RPCs called by `deck-view` use verified `crate::wire::methods::*` types directly (`DeckArchivedPurge`, `DeckCreate`, `DeckFocus`, `DeckGet`, `DeckInteract`, `DeckLimitsSet`, `DeckPinSet`, `DeckRuntimeControl`, `DeckScheduleSet`, `DeckScriptApprove`, `DeckScriptCheck`, `DeckScriptPropose`, `DeckScriptReject`, `DeckSectionAdd`, `DeckSectionArchive`, `DeckSectionDelete`, `DeckSectionHistory`, `DeckSectionMove`, `DeckSectionPatch`, `DeckTrustSet`, `DocDelete`, `DocRename`, `FrontpageGet`, `FrontpageSearch`, `ResolveApproval`), plus frozen cross-lane seams `store::ensure_loaded`, `frontpage_rpc::ensure_loaded`, `frontpage_ask::ask`, `frontpage_opml::import_opml`, and `card_body::view_section`.

4. **`BindStatus` & `RuntimeSummaryState` mapping**:
   - `bind_badge::view` renders all 5 wire `BindStatus` variants (`Bound` green, `NoFrame` muted, `MissingKey` amber via `t.share_amber`, `Unsupported` danger via `t.status_danger_fg`, `Static` muted) with descriptive tooltips; `bind_badge::view_report` adds quiet-by-default hover reveal (`El::group_opacity(0.0, 1.0)`), persistent visibility on `MissingKey` / `Unsupported` or `inspect_mode`, and rich tooltip with `last_frame_at`, `bind` path, per-element bindings, and detail.
   - Deck runtime status badges in `decks_list.rs` and `deck_view.rs` distinguish `Live` (green), `Scheduled` / `Idle` (accent), `Paused` / `PendingReview` / `WaitingApproval` (amber), `Error` (red), and `Stopped` (muted).

5. **Close deck stream on unmount / pane close**:
   - Echoing `deck-runtime.md`: when closing a Deck tile or navigating away from `/decks/$id`, call `crate::deck::store::close_deck(s, &deck_id, tx)` so `WakeKey::DECK_REFRESH` is cancelled immediately.

---

## Frozen Seam Compliance

All 7 frozen seam signatures owned by `deck-view` were preserved verbatim:

- `bind_badge::view(s: &State, cx: &mut Cx<State>, status: &BindStatus) -> El`
- `interval_picker::view(s: &State, cx: &mut Cx<State>, deck_id: &str) -> El`
- `pin_dialog::view(s: &State, cx: &mut Cx<State>, deck_id: &str) -> Option<El>`
- `decks_list::view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El`
- `frontpage_settings::view(s: &State, cx: &mut Cx<State>) -> Option<El>`
- `deck_view::on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool`
- `deck_view::view(s: &State, cx: &mut Cx<State>, deck_id: &str, anchor: Option<&str>, host: &ViewHost) -> El`
- `deck_view::view_frontpage(s: &State, cx: &mut Cx<State>, anchor: Option<&str>, host: &ViewHost) -> El`

No deviations from frozen signatures.

## Orchestrator review (parity)
- Not optional: add the `DeckState.view` field, close the deck when its pane closes, and remove the duplicate section-card header. React shows one header per section.
- Live reads must use the deck-runtime store helpers (`runtime_summary_for_deck`, `bind_reports_for_deck`, `effective_live_data`). Don't keep a second copy of runtime state in the view.
