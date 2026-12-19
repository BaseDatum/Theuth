# Integrator Notes — `deck-runtime` Lane

All 9 owned files in `rune-ui/src/deck/` have been completely ported with zero `todo!()` stubs and zero external crate additions:
- `rune-ui/src/deck/types.rs` ← `crates/desktop/ui/src/components/decks/types.ts`
- `rune-ui/src/deck/store.rs` ← `crates/desktop/ui/src/components/decks/useDeckLive.ts`
- `rune-ui/src/deck/rpc.rs` ← `crates/desktop/ui/src/components/decks/deck-rpc.ts`
- `rune-ui/src/deck/bind.rs` ← `crates/desktop/ui/src/components/decks/deck-bind.ts`
- `rune-ui/src/deck/format.rs` ← `crates/desktop/ui/src/components/decks/deck-format.ts`
- `rune-ui/src/deck/frontpage_rpc.rs` ← `crates/desktop/ui/src/components/decks/frontpage-rpc.ts` (+ Front Page helpers from `lib/attach.ts` & `lib/deep-links.ts`)
- `rune-ui/src/deck/frontpage_ask.rs` ← `crates/desktop/ui/src/components/decks/frontpage-ask.ts`
- `rune-ui/src/deck/frontpage_opml.rs` ← `crates/desktop/ui/src/components/decks/frontpage-opml.ts`
- `rune-ui/src/deck/render_client.rs` ← `crates/desktop/ui/src/components/decks/deck-render-client.tsx`

## Architectural Decisions

1. **Frozen `DeckState` & `DeckLiveEntry` preservation**:
   Because `rune-ui/src/deck/mod.rs` is read-only, all core fields on `s.deck` and `DeckLiveEntry` (`detail`, `loading`, `error`, `stream_handle`, `run_epoch`, `last_seq`, `live_data`, `selected_snapshot_id`, `script_check_output`, `list`, `list_loaded`, `list_loading`, `frontpage`, `frontpage_loading`, `frontpage_query`) are updated directly, while extended per-deck runtime state (section-scoped `LiveFrame` / `DeckSnapshot` maps, live `DeckRuntimeStatus`, `PendingApproval`, `DeckLastActionResult`, `DeckRetryRequest`, in-flight action deduplication, `DeckMeshStatus`, cached snapshots list, `ScriptCheckResult`, section history, reconnect backoff, and auto-refresh deadlines) lives in a sidecar `OnceLock<Mutex<DeckRuntimeStore>>` in `deck/store.rs` (matching the existing `status/store.rs` and `panes/lib_panes.rs` pattern). Full read-only accessors (`store::live_snapshot`, `store::effective_live_data`, `store::runtime_summary_for_deck`, `store::bind_reports_for_deck`, `store::close_deck`, `store::set_pinned_snapshot`, `store::set_refresh_interval`, etc.) are exported for `deck-view` and `deck-sections`.

2. **Strict `WakeKey` discipline (zero idle churn)**:
   - `crate::bg::wake_keys::DECK_REFRESH` is armed **only** for open decks in `s.deck.open` that have an active auto-refresh interval (`>= 5s`) or pending stream reconnect backoff. Closing a deck (`store::close_deck`) or unsubscribing (`store::unsubscribe_deck`) cancels `DECK_REFRESH` immediately whenever no remaining open deck needs it.
   - `crate::bg::wake_keys::DECK_SNAP_TIMEOUT` is armed **only** while at least one `DecksRenderRequested` job is running (18 s deadline inside the engine's 20 s extended window) and is cancelled immediately once the final job completes, times out, or receives `DecksRenderResolved`.

3. **Pure std-Rust parsing & formatting (no new Cargo deps)**:
   - `format.rs`: pure std-Rust RFC 3339 / ISO-8601 parser (`to_epoch_ms`), Howard Hinnant UTC civil calendar conversion (`epoch_ms_to_civil_utc`), and RFC 1123 UTC formatter (`format_rfc1123_utc`).
   - `frontpage_opml.rs`: pure std-Rust XML `<outline>` parser (`parse_opml`), OPML 2.0 serializer (`build_opml`), and HTTP(S) feed URL normalizer (`normalize_feed_url`).
   - `bind.rs`: reuses `crate::session::surface::parse::repair_json` instead of adding a JSON-repair crate.

4. **Cross-lane integration with `deck-sections` (`html_snapshot.rs`)**:
   - `render_client::poll` calls `crate::deck::html_snapshot::drain_offscreen_completions(s)` and ORs its dirty flag into the return value, fulfilling Note #1 from `rune-ui/notes/library/deck-sections.md`.
   - `render_client.rs` handles all 5 `SectionKind`s (`JsonRender`, `Openui`, `Note`, `Model3d`, `Html`) end-to-end off the UI thread, and additionally exposes `render_client::deliver_html_section_snapshot` if the integrator prefers routing HTML snapshots through mounted webviews via `html_snapshot::request_snapshot`.

## Suggested Integrator Wiring (Outside Owned Files)

None of the following are required for `deck-runtime` to compile, as every frozen seam in `deck/mod.rs` is satisfied verbatim. They are recommended polish items for the final integration pass:

1. **Close deck stream on pane close (`rune-ui/src/panes/lib_panes.rs` or `rune-ui/src/deck/deck_view.rs`)**:
   When a Deck tab/pane (`TileKind::Deck`) or `/decks/$id` route closes, call:
   ```rust
   crate::deck::store::close_deck(s, &deck_id, tx);
   ```
   so its `deck_subscribe` stream is unsubscribed immediately and `WakeKey::DECK_REFRESH` is cancelled when no open deck retains an active refresh cadence.

2. **Re-sync `deck-view` cadence helper (optional deduplication)**:
   `rune-ui/src/deck/interval_picker.rs` currently imports `crate::deck::deck_view::format_cadence(Option<u64>, Option<&str>)`, while `deck/format.rs` exposes the frozen seam `pub fn format_cadence(secs: u64) -> String` alongside `format_interval(Option<u64>)` and `format_short_interval(Option<u64>)`. Both coexist cleanly with no collision.

3. **Reset unsupported RPC cache on engine reconnect (`rune-ui/src/deck/store.rs` -> already automatic, or `rune-ui/src/app.rs`)**:
   On RPC reconnect, if the user upgraded the engine while the app stayed open, calling `crate::deck::rpc::reset_deck_rpc_support()` re-enables OpenRPC capability checks for newly added methods.

## Frozen Seam Verification

All frozen signatures in `rune-ui/src/deck/mod.rs` and skeletons were preserved verbatim:
- `types::DeckRefreshInterval` (`Manual`, `Every1m`, `Every5m`, `Every15m`, `Every1h`, `Daily`)
- `store::ensure_list_loaded(s: &mut State)`
- `store::ensure_loaded(s: &mut State, deck_id: &str, tx: &mut Tx)`
- `store::on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx)`
- `store::poll(s: &mut State, now: f64, tx: &mut Tx) -> bool`
- `rpc::interact(s: &mut State, deck_id: &str, section_id: &str, action: serde_json::Value, tx: &mut Tx)`
- `bind::status_label(status: &BindStatus) -> &'static str`
- `format::format_cadence(secs: u64) -> String`
- `frontpage_rpc::ensure_loaded(s: &mut State, tx: &mut Tx)`
- `frontpage_ask::ask(s: &mut State, question: &str, tx: &mut Tx)`
- `frontpage_opml::import_opml(s: &mut State, xml: &str, tx: &mut Tx)`
- `render_client::start(s: &mut State)`
- `render_client::on_event(s: &mut State, ev: &wire::Event, tx: &mut Tx)`
- `render_client::poll(s: &mut State, now: f64, tx: &mut Tx) -> bool`

No deviations from frozen seams.
