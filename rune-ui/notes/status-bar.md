# Lane Notes — `status-bar`

## Owned Files
- `rune-ui/src/status/model.rs` — Status dot tone/pulse (`dot_of`), 5 s liveness grace (`live_state`), `KindTagStyle`, 1-2-1 smoothed Plucked-Cord transverse-wave math (`spark_points`, `spark_paths`, `spark_energy`), event-rate & time formatters (`event_rate`, `format_rate`, `hhmm`, `paused_when`), and pure view-models for `DesktopViewingPill`, `EventsChip`, and `PublicSharePill`.
- `rune-ui/src/status/store.rs` — Full runtime stores (`notices`, `event-rate`, Plucked-Cord spring physics, `pause-all`, `events-status`, `public-shares`, `desktop-viewing`, `WorkspaceChip` transient state, popover coordination, and 0%-CPU idle `poll()`).
- `rune-ui/src/status/parts.rs` — Reusable atoms (`status_dot`, `kind_tag`, `needs_you_count`, `queued_chip`, `needs_you_badge`, `reconnect_strip` + 10 s `Relaunch`, `sep`, `engine_name`, `act_notice`, `close_notice`, `phone_status_line`, popover helper atoms).
- `rune-ui/src/status/bar.rs` — Global 22 px bottom `StatusBar` (`STATUS_BAR_HEIGHT = 22.0`), left/center/right layout, animated `NoticeSlot`, `DesktopViewingPill`, `PublicSharePill`, `EventsChip` with 1.8 s blip ring, unread error badge, Plucked-Cord cubic-Bezier `Canvas` sparkline + `ev/s` mono readout, and portaled `NoticeHistory`.
- `rune-ui/src/status/workspace_chip.rs` — `WorkspaceChip` pill with mineral colour dot, 160 ms horizontal slide transition on switch, horizontal swipe-to-cycle drag gesture (`30 px` threshold), and switcher popover (active spaces, `⌘1..⌘9` hints, right-click inline actions bar with inline rename/edit/delete, archived spaces restore, "New space…").
- `rune-ui/src/status/pause_all.rs` — `PauseAll` chip & popovers for all 3 states: idle `Pause` confirmation popover, `Pause state unknown` retry + pause popover, and active amber `Automation paused · Resume` chip with narrow-viewport label collapse and error handling.
- `rune-ui/src/status/notice_history.rs` — Anchored `NoticeHistory` popover (`340 px` wide, `max_h = min(420, 0.7 * win_h)`), filter chips (`All`, `Errors`, `Warn`, `Done`, `Info`, `Working`), `HH:MM` timestamped rows, `KindTag`, sticky action/cancel buttons, per-row dismiss, and `"Clear all"`.

## Crate Dependencies Needed
- None. Uses only existing workspace dependencies (`rune`, `serde_json`, `std`).

## Architecture & Frozen Seam Decisions
1. **`StatusState` is frozen in `rune-ui/src/status/mod.rs`**:
   - Supplementary runtime state not represented on `StatusState` (open-second event count, unread error counter, dismissed notice ids, notice action/cancel callbacks, `PauseAll` metadata/retry state, `EventsStatus` receiver/endpoints, `PublicShares` map/traffic/edge_pending, `DesktopViewing` viewer count/displays, Plucked-Cord spring velocity/width, engine 10 s down-timer, and `WorkspaceChip` slide/swipe/action-bar state) is stored in a UI-thread `thread_local! { RefCell<ExtraStatusStore> }` in `src/status/store.rs`.
   - All view readers synchronize with / fall back to the public fields of `s.status.*` (`s.status.pause_all`, `s.status.notices`, `s.status.current_notice`, `s.status.held_notice`, `s.status.buckets`, `s.status.spark_snap_dir`, `s.status.spark_snap_age_s`, `s.status.desktop_viewing`, `s.status.active_public_shares`, `s.status.events_blip_until_ms`, `s.status.active_popover`) so headless scene fixtures in `s3-scenes` that directly seed `s.status.*` render accurately without needing private setters.
2. **Inline rename `TextEdit` in `WorkspaceChip`**:
   - Because Rune's `text_input(...).on_edit(|s: &mut State| &mut TextEdit)` requires borrowing `&mut TextEdit` directly from `&mut State`, `WorkspaceChip`'s inline rename reuses `s.sidebar.spaces.rename_edit` (already `pub(crate)` on `SpacesState`), while keeping its active `ws_renaming_id` isolated so it never collides with `sidebar/workspaces.rs`.
3. **Right-side pill popovers**:
   - Frozen `StatusPopover` contains `NoticeHistory | WorkspaceSwitcher | PauseAll | Advisor | Web | Double | ToolEnv | StopHold`. The three right-side pill popovers (`DesktopViewingPill`, `PublicSharePill`, `EventsChip`) coordinate through `s.ui` keys (`"status/desktop-viewing"`, `"status/public-shares"`, `"status/events"`) and mutually exclude `s.status.active_popover` via `store::toggle_pill_popover` / `store::open_popover`.
4. **0% idle CPU in `store::poll(s, now, tx)`**:
   - Returns `false` in headless mode and whenever idle: no notice expiry or 200 ms fade hold pending, Plucked-Cord spring settled (`|target - w| < 0.25 && |vel| < 0.8 && spark_energy <= 0.008`), connection open with no countdown tick, no events-blip expiry pending, no pause-all backoff retry due, no public-share countdown text change, and event-rate bucket roll is silence-on-silence (`open_count == 0 && buckets.all(|b| b == 0)`).

## Assumptions About Other Lanes
- **`s3-scenes`**:
  - `scene_status_bar_full` can seed `s.status.buckets`, `s.status.current_notice`, `s.status.pause_all`, `s.status.desktop_viewing`, `s.status.active_public_shares`, `s.status.events_blip_until_ms`, `s.composer.outbox.held`, and `s.session.approvals` / `s.sidebar.store.attention` directly; `bar::view` renders every chip from those public fields.
  - `scene_status_bar_menus` can set `s.status.active_popover = Some(StatusPopover::NoticeHistory)` or `Some(StatusPopover::WorkspaceSwitcher)` (or `Some(StatusPopover::PauseAll)`), which opens the corresponding anchored popover immediately.
- **`sidebar-spaces`**:
  - Reuses `pub(crate)` helpers in `crate::sidebar::workspaces` (`active_lens`, `active_lenses`, `archived_lenses`, `switch_space`, `space_swatch_color`, `shortcut_hint`, `open_create_space_editor`, `open_edit_space_editor`, `update_space_inline`, `restore_space_rpc`, `open_delete_confirm`) and `s.sidebar.spaces.rename_edit`.
- **`sidebar-attention` & `session-approvals`**:
  - `needs_you_count(s)` checks `crate::sidebar::attention_badge::lane1_count(&s.sidebar.store.attention)` first, falling back to `s.session.approvals.len() + s.session.asks.len() + s.session.secrets.len()`.
  - Clicking `NeedsYou` navigates to the first lane-1 attention item or pending approval/ask/secret session via `crate::app::navigate(s, Route::Session(sid), tx)`.
- **`composer`**:
  - `QueuedChip` reads `s.composer.outbox.held.len()`.
- **`rpc`**:
  - Uses `s.rpc.supports_query(...)`, `s.rpc.call::<M>(...)`, `s.rpc.retry()`, `s.rpc.retry_now()`, `s.rpc.generation()`, `s.rpc.last_rx_ms()`, and `crate::rpc::METHOD_NOT_FOUND_CODE` (`i64`).

## Open Items / Follow-Ups for Integrator
1. **Engine Relaunch action**: `parts::reconnect_strip` offers the `Relaunch` button after 10 s down and invokes `store::request_relaunch(s)` which calls `s.rpc.retry_now()` and pushes a status notice. Once a native Rune desktop process-relaunch bridge (equivalent to Tauri's `relaunchEngine()`) is wired in the app shell, hook it into `store::request_relaunch`.
2. **Webhook receiver typed events**: `wire::Event` currently has no generated typed variants for `events.received`, `events.changed`, or `events.receiver`. `store::on_event` inspects `Event::Unknown(Value)` for those topics/type strings and refreshes `events_receiver_status` + `events_list` (triggering the 1.8 s blip ring on `events.received`). Once generated into `Event`, add typed match arms alongside `Event::Unknown`.
3. **Settings deep links from `PublicSharePill` / `EventsChip` popovers**: `Route` currently only has `Route::NewChat` and `Route::Session(String)`. Once Settings routes exist in Surface 4+, add `"Manage in Settings"` buttons to the `PublicSharePill` and `EventsChip` popovers.
4. **Local timezone offset for `NoticeHistory` `HH:MM`**: `model::hhmm(ms)` formats 24-hour UTC `HH:MM` to avoid adding `chrono`/`libc` dependencies. If `rune-ui` adds a shared local-time helper later, swap `model::hhmm` to use it.
