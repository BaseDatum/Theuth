# Lane `status-composer` Notes

## Files Implemented
- `rune-ui/src/status/background_area.rs`
- `rune-ui/src/status/tray_items.rs`
- `rune-ui/src/status/subagent_strip.rs`
- `rune-ui/src/status/composer_pills.rs`
- `rune-ui/src/status/held_strip.rs`
- `rune-ui/src/status/session_composer.rs`
- `rune-ui/src/status/streams_store.rs`
- `rune-ui/src/status/stream_rail.rs`
- `rune-ui/src/status/stream_header_pills.rs`
- `rune-ui/src/status/stream_drawer.rs`

## Crate Dependencies
- None added. Uses only existing workspace crates (`rune`, `serde_json`) and internal `crate::*` modules (`composer`, `composer_meta`, `panes`, `session`, `status`, `theme`, `ui`, `icons`, `wire`).

## Cross-Lane Assumptions & Seams
1. **`status/mod.rs` frozen state (`StatusState`, `SessionTrayState`, `SessionStreamsState`)**:
   - All views read directly from `s.status.trays.get(session_id)` and `s.status.streams.get(session_id)` (merging with `s.session.slices.get(session_id)` for `todos`, `title`, `model`, `fork_seq`, `running`, `wide`, and `s.meta.sessions.get(session_id)` for `advisor`, `cost`, `context_used`, `running`). This ensures headless scenes seeded by `s3-scenes` (`scene_status_tray_expanded`, `scene_status_stream_drawer`, `scene_status_bar_dark`) render richly even without live RPC fixtures.
   - `background_area::poll` tracks frame delta and 1 Hz deadline ticks using module-local `thread_local!` `Cell`s so no fields needed to be added to the frozen `StatusState` struct.
   - `StatusPopover::{Advisor, Web, Double, ToolEnv, StopHold}` is used as the single shared active-popover enum; opening any composer pill popover automatically closes any other open status popover.

2. **`panes` adapter seam (`crate::panes`)**:
   - Click-to-open-tile calls `crate::panes::open_tile(s, kind, host_session, key, title, props, None, tx)`.
   - Click-to-open-chat (subagent dashes/rows and `StreamDrawer` "Open in split pane") calls `crate::panes::open_chat(s, session_id, tx)`.
   - Every tray pill, doc dash/row, link dash/row, and subagent dash/row wires `.on_drag` with a `6.0 pt` threshold (`DRAG_THRESHOLD_PX`) calling `crate::panes::begin_drag(s, payload, label, d.x as f64, d.y as f64)` and updating `s.panes.sidebar_drag.pointer_x/y` during subsequent `Phase::Move` events. Assumes `panes-adapter-core` handles `sidebar_drag` drop targeting and completion on pointer up.

3. **`session` seam (`crate::session`)**:
   - `StreamDrawer` strictly passes `read_only: true` and `compact: true` in `CardCtx` to `crate::session::transcript::view(s, cx, &card_ctx)` and calls `crate::session::ensure_loaded(s, stream_id)` when selecting a stream.
   - `session_composer::view` toggles `s.session.slices.entry(session_id).or_default().wide` from the circular wide-mode toggle button (`FoldHorizontal` / `UnfoldHorizontal`). Assumes `session-chrome` (`live_session.rs`) passes `slice.wide` as the `wide` argument to `status::view_session_composer`.
   - `StreamRail` reads `s.status.streams.get(session_id).row_y_offsets` keyed by `StreamSummary::anchor_entry_id` (falling back to evenly spaced anchors when `row_y_offsets` is not yet populated by transcript layout measurement).

4. **Surface 1 & 2 reuse (`crate::composer`, `crate::composer_meta`)**:
   - `session_composer::view` mounts `crate::composer::composer(s, cx, ComposerMode::Session(session_id.to_string()))` directly without duplicating the text input, attachments, slash menu, or `ModelMenu`.
   - `AdvisorPill` reuses `s.meta.open_model_menu(true)` for its "Change model…" action so the existing Surface 1 `ModelMenu` Advisor level opens cleanly.
   - `session_composer::view` reuses `crate::composer_meta::context_meter` and `crate::composer_meta::cost_pill` directly.

5. **Wire RPCs & Events (`crate::wire`)**:
   - Wired: `methods::QueueReleaseHeld`, `methods::QueueDiscardHeld`, `methods::ArchiveFinishedSubagents`, `methods::AdvisorOn`, `methods::AdvisorStatus`, `methods::SetAdvisor`, `methods::ContactAnswer`, `methods::Cancel`, `methods::DoubleTakeOver`, `methods::DoublePause`, `methods::LoadSession`.
   - `streams_store::on_event` reduces `AgentEvent::{StreamForked, StreamNote, TurnStarted, TurnFinished, SessionDeleted, AdvisorChanged, QueueHeld, QueueReleased, SubagentSpawned}`.
   - `Loaded::more` (not `has_more`) is mapped onto `SessionSlice::has_more` on `LoadSession` responses.

## Decisions & Open Items
- `StreamDrawer` enforces the `320 pt` minimum transcript width invariant via `effective_docked(docked_pref, pane_width)` (`pane_width >= 960.0 && pane_width - 380.0 >= 320.0`), automatically switching to a right-edge `sheet_with` overlay whenever the window/pane is too narrow. Currently `pane_width` is read from `cx.window_size().0`; if `live_session.rs` later supplies per-pane measured width on `SessionStreamsState` or via a new parameter, `effective_docked` can accept that directly.
- `WebPill` provider selection updates `SessionTrayState::{web_enabled, web_provider}` locally; if a dedicated web-search provider RPC is exposed later, wire it in `web_pill`'s provider chip `.on_press`.
- `ToolEnvChips` detach updates `SessionTrayState::tool_envs` locally; if session-scoped env attach/detach RPCs are wired in `status/mod.rs` or `session`, hook them into the popover row handlers.
- Per-card collapse state inside the expanded `BackgroundArea` drawer is currently always expanded when the Folded Horizon drawer opens (cards render their body above the category mark header matching `BackgroundCard.tsx`). Adding individual card-level collapse toggles can be added if a `collapsed_cards: BTreeSet<String>` field is ever added to `SessionTrayState`.
