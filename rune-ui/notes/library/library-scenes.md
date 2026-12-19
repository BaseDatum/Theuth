# Integrator Notes — Lane `library-scenes`

Owned file: [`rune-ui/src/library/scenes.rs`](../../src/library/scenes.rs)

## Summary
Implemented all **30** Surface 4 headless verification scenes registered in `rune-ui/src/scenes.rs` (`library-home` through `viewer-deck-dark`) as pure, deterministic, zero-network in-memory fixtures anchored at `SCENE_NOW_MS = 1_760_544_000_000` (`2025-10-15T16:00:00Z`).

- All 30 frozen `pub fn scene_*(s: &mut State)` signatures match `rune-ui/src/scenes.rs` verbatim.
- `s.conn = ConnState::Open`, sidebar expanded via `crate::sidebar::scenes::scene_sidebar_open(s)`, panes cleared so full-page `Route::View(...)` renders cleanly, and `s.status.bar_hidden = false`.
- **Secrets isolation**: `s.library.items.by_source` populates all 14 non-secret sources (`artifacts`, `web_archives`, `knowledge`, `skills`, `notes`, `boards`, `whiteboards`, `decks`, `terminals`, `terminal_history`, `notebooks`, `asks`, `meetings`, `briefs`) and strictly excludes secrets.
- **Real `yrs 0.28.2` docs**: Notes (`note-01`, `nb-note-01`), Board (`board-01`), and Whiteboard (`wb-01`) seed both live `yrs::Doc` channels in `s.doc_sync.channels` (BlockNote `XmlFragment` `"document-store"` and 7-map whiteboard schema `v=1`) and their decoded viewer state structs.

## Route & Fixture Decisions

1. **`viewer-board` / `viewer-board-dark` -> `Route::View("/notes/board-01")`**:
   - `src/library/router.rs` does not define a separate `/boards/:id` route; `LibraryRoute::NoteDetail` dispatches `DocKind::Board` to `viewers::board::view_reader` via `viewers::notes::note_page::view`.
   - `board-01` is seeded with `DocKind::Board`, `meta.kind = "board"`, `editing_board = false`, `toc_open = true`, `side_pane_open = true`, `side_pane_width = 360.0`, `active_anchor = Some("crates/document/src/actor.rs#L118-L144")`, and `tour_step = Some(0)`.

2. **`viewer-terminals` / `viewer-terminals-dark` -> `Route::View("/terminals/01J9TERMHIST00000000000001")`**:
   - Routes to `LibraryRoute::TerminalHistory` so the ANSI transcript (`rune_kit::ansi_log`), command index, and event timeline render directly, while also seeding `live_terminals` (2 running PTYs) and `history_records` (2 settled records) in `s.viewers.terminals`.
   - If the integrator also wants a dedicated `/terminals` list snapshot, a separate scene entry can call `seed_viewer_terminals(s)` and override `s.route = Route::View("/terminals".to_owned())`.

## Recommended Integrator Edits (Outside Owned Files)

### 1. Optional deterministic TOTP countdown bar in `viewer-secrets` (`src/viewers/secrets/reveal.rs`)
`RevealUiStore.totp` in `rune-ui/src/viewers/secrets/reveal.rs` is private thread-local state, and `store_revealed(...)` requires `tx: &mut Tx`, which scene entrypoints (`fn(&mut State)`) do not receive. Currently `scene_viewer_secrets` seeds 4 local secrets (with `"github/deploy-token"` selected and masked), 1 Bitwarden connection (`"bitwarden-work"`), 1 active `SendRecord` (`"send-01"`), and 1 enrolled unlock device.

If you want `scene_viewer_secrets` / `scene_viewer_secrets_dark` to also display a deterministic TOTP countdown bar (`18s / 30s`) on the selected secret without triggering an RPC, add this helper to `rune-ui/src/viewers/secrets/reveal.rs` and call it from `seed_viewer_secrets` in `src/library/scenes.rs`:

```rust
// File: rune-ui/src/viewers/secrets/reveal.rs (after `store_revealed`)
pub fn seed_scene_totp(
    s: &mut State,
    key: &str,
    code: &str,
    remaining_secs: u32,
    period_secs: u32,
    now_ms: u64,
) {
    s.viewers.secrets.revealed.insert(
        key.to_owned(),
        RevealedSecret {
            value: code.to_owned(),
            expires_at_ms: (now_ms + REVEAL_MS) as f64,
        },
    );
    REVEAL_UI.with(|cell| {
        let mut ui = cell.borrow_mut();
        ui.shown.insert(key.to_owned(), true);
        ui.totp.insert(
            key.to_owned(),
            TotpMeta {
                period_secs,
                fetched_at_ms: now_ms,
                initial_remaining_secs: remaining_secs,
                last_rendered_remaining: remaining_secs,
                source: TotpRefreshSource::None,
                refreshing: false,
            },
        );
    });
}
```

### 2. Verify `viewer-secrets` & `library-ui` state fields after remaining parallel lanes finish
At the time this lane completed, `src/library/unified_library.rs`, `src/library/tools.rs`, `src/viewers/secrets/mod.rs`, `src/viewers/notes/mod.rs`, `src/viewers/board/mod.rs`, `src/viewers/editor/mod.rs`, `src/whiteboard/mod.rs`, and `src/deck/mod.rs` still matched the frozen contract skeleton. Every state mutation in `src/library/scenes.rs` uses `Default::default()` plus field assignment (never exhaustive struct literals on sibling-owned `State` structs), so additions by those lanes will not break `scenes.rs` compilation. If any of those lanes introduce a required `pub` render cache field (similar to `ArtifactsViewerState::payload_cache` or `MeetingsState::transcripts`), populate it in the corresponding `seed_*` helper in `src/library/scenes.rs`.
