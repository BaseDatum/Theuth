# `new-chat` lane notes

## Files written

| File | Lines | Ported from |
|---|---:|---|
| `rune-ui/src/new_chat/mod.rs` | 310 | `NewChatState`, `start`, `on_event`, RPC refresh helpers (`EndlessSettingsGet`, `MemoryDefaultsGet`, `TitleModel`, `MeshStatus`, `SessionsSync`, `GetApprovals`, `GetCommunication`), `lib/endless.ts` (`compactor_label`), `lib/peer-sync.ts` (`is_peer_bootstrapping`), `NewChatPane.tsx` (`syncingTargetNote`), re-exports + `pub mod pickers;` |
| `rune-ui/src/new_chat/new_chat_pane.rs` | 414 | `components/chat/NewChatPane.tsx` (`NewChat` / `NewChatPane`, `CreateOptions`, Private toggle switch + `HatGlasses`, `ROW_SEP`, syncing target status banner, Private session caution card with 5 bullets and `"I understand"` checkbox) |
| `rune-ui/src/new_chat/header.rs` | 237 | `components/chat/Header.tsx` (as rendered on the new-chat route, `session = null`), `lib/header.ts` (`decide_tier`, `panel_geometry`, constants), `lib/sidebar-corner.ts` (`header_toggle`, `corner_pad_left`), `hooks/use-mobile.ts` (`MOBILE_BREAKPOINT = 768.0`) |
| `rune-ui/src/new_chat/eclipse_mark.rs` | 137 | `components/Mark.tsx` (`EclipseMark`, `Mark`) + `.theta-eclipse` keyframes from `styles.css` (`24s` and `8s` cycles at `64×64`, Reduced Motion crescent rest pose) |
| `rune-ui/src/new_chat/link_banner.rs` | 196 | `components/link/LinkFailure.tsx` (`LinkBanner`, `LinkFailureBanner`, `FailureText`) + `lib/link-status.ts` (`LinkFailure`, `LinkFailureKind`, `LinkFailureAction`) |
| `rune-ui/src/new_chat/node_update_banner.rs` | 251 | `components/link/NodeUpdateBanner.tsx` (`NodeUpdateBanner`, step progress strip, Keep waiting / Dismiss actions) |
| `rune-ui/src/new_chat/harness_cards.rs` | 28 | `components/chat/HarnessCards.tsx` (`tilde`, the only export imported by `NewChatPane.tsx`) |
| `rune-ui/src/new_chat/header_menu.rs` | 216 | `components/chat/HeaderMenu.tsx` (`HeaderMenu`, `MenuRow`) for narrow/compact desktop headers |
| `rune-ui/src/new_chat/session_menu.rs` | 369 | `components/chat/SessionMenu.tsx` (draft / new-chat mode when `session == ""`) |
| `rune-ui/src/new_chat/sidebar_toggle.rs` | 49 | `components/chat/SidebarToggle.tsx` + `components/icons/SidebarToggleIcon.tsx` |
| `rune-ui/src/new_chat/search_trigger.rs` | 39 | `components/sidebar/SearchTrigger.tsx` |
| `rune-ui/src/new_chat/unavailable.rs` | 27 | `rpc/capabilities.tsx` (`Unavailable`) |

**Crate dependencies needed:** none beyond `rune` and `serde` already in `rune-ui/Cargo.toml`.

## Assumptions about other lanes

### `pickers` lane (`crate::new_chat::pickers`)
- `src/new_chat/mod.rs` declares `pub mod pickers;`.
- `new_chat_pane.rs` calls the exact functions named in `CONTRACT.md`:
  `crate::new_chat::pickers::{mode_picker, mode_info, new_chat_profile_menu, machine_picker, project_picker}(s, cx)`.
- `new_chat_pane.rs` and `session_menu.rs` read `s.pickers.selection()` assuming `NewChatSelection` has fields:
  - `harness: Option<String>`
  - `mode: Option<crate::wire::types::MemoryMode>` (if `pickers` makes `mode: MemoryMode` non-optional, drop `.as_ref().map(..).unwrap_or(..)` in `new_chat_pane.rs`)
  - `engine: Option<String>` (if `pickers` names it `machine`, update `sel.engine` in `new_chat_pane.rs`)
- **Shared Private state**: `pickers/mode_picker.rs` and `pickers/mode_info.rs` read `s.pickers.effective_private()` (`s.pickers.private`), whereas `new_chat_pane.rs` currently toggles `s.new_chat.private_session`. The integrator should unify these (e.g. have `private_toggle` in `new_chat_pane.rs` mutate `s.pickers.private` / call a `pickers::set_private(s, next)` helper that also clears `engine`/`cwd` and clamps `Log -> Epochs` as in `NewChatPane.tsx` lines 1236–1240).
- **Harness picker**: `pickers/harness_picker.rs` defines `harness_picker(s, cx)` separately from `machine_picker`. `new_chat_pane.rs` currently places `machine_picker(s, cx)` per `CONTRACT.md`; if `machine_picker` does not embed `harness_picker`, add `.child(crate::new_chat::pickers::harness_picker(s, cx))` right before `machine_picker(s, cx)` in `create_options`.
- **Leading separator on `new_chat_profile_menu`**: `new_chat_pane.rs` assumes `new_chat_profile_menu` renders its own leading `ROW_SEP` when visible (matching `<NewChatProfileMenu leadingSeparator />` in `NewChatPane.tsx` line 1438).

### `composer` and `composer_meta` lanes
- `new_chat_pane.rs` calls `crate::composer::composer(s, cx, ComposerMode::NewChat)` directly inside the vertically centered `col().items_center()`.
- `session_menu.rs` calls `s.meta.selected_model() -> Option<String>` and `s.meta.selected_effort() -> Option<String>` per `CONTRACT.md`.
- `s.new_chat.opening` mirrors `useDrafts((s) => s.opening !== null)` to disable the Private switch while the first message is creating a session; `composer` can toggle it during submit or `new_chat_pane` can read `s.composer`'s opening flag once finalized.

### `theme` and `icons` lanes (verified against disk)
- Verified against `rune-ui/src/theme.rs`: `tok(cx)` fields (`background`, `foreground`, `fg_secondary`, `fg_tertiary`, `border`, `input`, `accent`, `primary`, `primary_foreground`, `secondary`, `secondary_foreground`, `popover`, `status_warning_fg`, `status_warning_bg`, `status_warning_border`, `status_info_fg`, `status_info_bg`, `status_info_border`, `radius`) and `theme::mark_pen()` (`#8F2F1F` carnelian in both light and dark).
- Verified against `rune-ui/src/icons.rs`: `app_window`, `check`, `chevron_down`, `chevron_right`, `hat_glasses`, `loader_2`, `more_horizontal`, `search` all take `(size: f32, color: rune::Color) -> rune::El`.
- All typography uses `rune::TextStyle::new(size, weight).lh(lh)` matching Tailwind v4 exact scales (`12/16`, `13/18`, `14/20`, `16/24`, `28/36` weight `600`).

### `wire` and `rpc` lanes (verified against disk)
- Verified against `rune-ui/src/wire/methods.rs`:
  - `EndlessSettingsGet` (`Params = ()`, `Result = types::AgentEndlessConfig`)
  - `MemoryDefaultsGet` (`Params = ()`, `Result = types::MemoryDefaults`)
  - `TitleModel` (`Params = ()`, `Result = Option<types::ModelInfo>`)
  - `MeshStatus` (`Params = ()`, `Result = types::MeshStatus`)
  - `SessionsSync` (`Params = ()`, `Result = Vec<types::PeerSync>`)
  - `GetApprovals` (`Params = (Option<types::SessionId>,)`, `Result = types::ApprovalsState`)
  - `GetCommunication` (`Params = (Option<types::SessionId>,)`, `Result = types::CommunicationState`)
- Verified against `rune-ui/src/wire/event.rs`: `on_event` matches `Event::MeshEvents`, `Event::ToolsApprovalsChanged`, `Event::ToolsApprovalRequested`, `Event::ToolsApprovalResolved`, `Event::AgentCommunication`, `Event::A2aChanged`, `Event::AgentLogin`.
- Verified against `rune-ui/src/rpc/mod.rs` and `rpc/client.rs`: `s.rpc.call::<M>(params, done)` and `ConnState::Open`.

### `ui` lane
- To avoid guessing `crate::ui` argument orders across parallel lanes, buttons, the `sm` Private toggle switch, and the `HeaderMenu` / `SessionMenu` anchored popovers are built directly with Rune primitives (`el`/`row`/`col`/`anchored`/`modal_tx`/`on_escape`/`help`) using exact Tailwind measurements and `crate::theme::tok(cx)`. They can optionally be swapped to `crate::ui::*` wrappers later if desired.

### `app` lane (verified against disk)
- `new_chat_pane` leaves `new-chat/root` transparent (no `.fill(t.background)`) so `app.rs`'s vibrancy-aware `shell_bg` shows through.
- `NewChatState::sidebar_open` defaults to `false` (no sidebar in surface 1), so macOS `corner_pad_left` clears the 80 pt traffic-light inset (`pl-20`) and renders `SearchTrigger` + `SidebarToggle` on the left of the 52 pt header, matching Tauri with the sidebar closed.

## Open items

1. **Unify `private` state between `new_chat` and `pickers`**: wire `private_toggle` in `new_chat_pane.rs` to `s.pickers.private` (or add a setter on `PickersState` that also clears `engine`/`cwd` and clamps `Log -> Epochs`), and expose `s.new_chat.private_acknowledged` to `composer` if send gating on private acknowledgement is enforced.
2. **Engine capability discovery wiring**: `NewChatState` capability flags (`private_supported`, `endless_supported`, `log_supported`, `search_supported`, `session_menu_supported`, `approvals_supported`) default to `true`. Wire them to `crate::rpc::discovery::supports` once `Discovery` is stored on `State` or `Rpc`.
3. **Secondary surfaces out of scope for surface 1**: Search dialog (`SearchTrigger`), Pop-out window (`AppWindow`), Approvals sheet (`Pending approvals`), Draft memory dialog (`Memory…`), Messaging sheet (`Messaging…`), Tools sheet (`Tools…`), and Re-pair route (`LinkBanner`) currently record a descriptive `status_notice` on click.
4. **Split-pane `NewChatPane` wrapper**: `NewChatPane({ id, first })` and `NewChatOnMenu` (sidebar popover) belong to workspace tiling / sidebar surfaces (future surfaces).
5. **Header natural-width measurement (`useTier`)**: `header.rs` ports `decide_tier` and `panel_geometry` verbatim and computes `is_compact` deterministically from `cx.window_width()` thresholds; if dynamic pill widths are added in surface 2 (session header), hook `decide_tier` to `cx.layout_size`.
