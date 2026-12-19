# Lane Notes: `session-tools-rich`

## Owned Files Written
- `rune-ui/src/session/mcp_app_card.rs` (1,463 lines)
- `rune-ui/src/session/view_cards.rs` (2,010 lines)
- `rune-ui/src/session/web_archive_card.rs` (1,467 lines)
- `rune-ui/src/session/share_publish_card.rs` (1,296 lines)
- `rune-ui/src/session/env_profile_cards.rs` (3,188 lines)

## Crate Dependencies Needed
**None.** All five modules rely solely on existing workspace crates (`rune`, `rune_kit`, `serde_json`) and verified existing crate symbols (`crate::wire::{methods, types}`, `crate::theme::tok`, `crate::theme_kit::kit`, `crate::icons`, `crate::panes`, `crate::ui_state`).

## Ephemeral State Storage (`State::ui`)
Because `State` and `SessionState` are frozen across lanes, per-card ephemeral UI state is stored in `s.ui` (`UiState::is_open` / `set_open` / `toggle` for booleans; `UiState::highlighted` / `set_highlighted` / `clear_highlighted` for strings and serialized RPC payloads) under disjoint, scoped key prefixes:
- `mcp-app/*` — fetched `McpAppView` JSON, busy/status/error state, declared-domains drawer, error log drawer, fullscreen modal open flag, heavy-page gate load trigger, action tool call status/result, closed state.
- `view-card/*` — `PtyViewCard` inline ANSI log toggle, `DesktopHandoffCard` resolve busy/error/outcome state, `BrowserLive` screenshot probe status/result, `BrowserTargets` picker popover open state.
- `job-log/*` — `view_job_log` follow-tail toggle (`follow`), line-wrap toggle (`wrap`), and copy-feedback flag (`copied`).
- `web-archive/*` — active snapshot ID, fetched `WebArchiveGet` history payload, active preview format tab (`reader` / `page` / `shot`), fetched `WebArchiveReadFormat` text, `⋯` menu open flag, saved-for-later / deleted optimistic state, copy feedback, batch card expanded toggle.
- `share-publish/*` — terms-acceptance busy/error/accepted state, revoke busy/error/revoked state, revealed one-time password + copy state, URL copy feedback, approval pending/decided state.
- `env-profile/*` — `EnvDraftCard` approve/edit/reject state & diff/spec tab, `EnvLoginCard` check/run-login busy/result/error state, `EnvRequestCard` allow-pattern add/revoke busy/result/error & approval state, `AccessRequestCard` approve/deny/preset-note state, `ProfileDraftCard` accept/reject/diff/edit state.

## Cross-Lane Seams & Assumptions

### 1. `session-tools-core` (`message_tool.rs`, `job_card.rs`)
- Expects `message_tool.rs` to dispatch to the exact frozen seams:
  - `mcp_app_card::view(s, cx, ctx, entry)` for `EntryKind::Tool` with `meta.mcpApp` / `meta.mcp_app` (including unavailable fallback when `meta.mcpApp.unavailable` is set).
  - `view_cards::view_show_card(s, cx, ctx, entry)` for `show_web`, `show_pty`, `show_window`, `show_desktop`, `show_note`, `show_whiteboard`, `wb_create`, `desktop_handoff`, and `browser_*` tools (renders `BrowserLive` / `BrowserTargets` summary when invoked on browser tools).
  - `view_cards::view_job_log(s, cx, key, ansi_text, running)` for read-only ANSI output streams (also invoked by `panes-adapter-tiles` in `kinds/jobs.rs`).
  - `web_archive_card::view(s, cx, ctx, entry)` for `archive_page` (handles both single-page and batch receipts).
  - `share_publish_card::view(s, cx, ctx, entry)` for `share_publish`.
  - `env_profile_cards::view(s, cx, ctx, entry)` for `env_draft`, `env_login`, `env_request`, `env.activate`, `env_request_access`, and `profile_draft`.
- Additional helper exports available for peer lanes:
  - `view_cards::{split_engine_prefix, BrowserTarget, host_of, target_label, browser_targets, browser_targets_button}`
  - `share_publish_card::{SharePublishDescription, format_access_label, format_access_chip, format_expiry_label, describe_share_publish, live_badge, password_once, view_approval}`
  - `env_profile_cards::{format_login_remaining, format_tokens, env_request_approval}`

### 2. `session-approvals` (`approval_card.rs`)
- `share_publish_card::view_approval(...)` ports `SharePublishApproval.tsx` and can be called directly for `share_publish` tool approvals.
- `env_profile_cards::env_request_approval(...)` ports the `EnvRequestCard` approval presentation and can be called for `env_request` / `env.activate` approvals.

### 3. `panes-adapter-tiles` & `panes-adapter-core`
- **Decoupling invariant verified**: zero imports of `trellis` anywhere in the 5 owned files. Every pane action goes through `crate::panes::open_tile(s, kind, host_session, key, title, props, edge, tx)` (or inspects `s.panes.tiles`).
- `TileKind` + `props` JSON shapes passed when opening panes:
  - `mcp_app_card.rs`: `TileKind::View` with `{ "kind": "mcp_app", "server", "resourceUri", "callId", "sessionId", "title" }`.
  - `view_cards.rs`:
    - `WebViewCard` -> `TileKind::Browser` with `{ "viewId", "url", "title", "mode" }`
    - `PtyViewCard` -> `TileKind::Terminals` with `{ "ptyId", "title" }` or `TileKind::Jobs` with `{ "jobId", "title" }`
    - `WindowViewCard` -> `TileKind::Window` with `{ "target", "engine", "windowId", "title" }`
    - `NoteViewCard` -> `TileKind::Note` with `{ "noteId", "path", "title" }`
    - `WhiteboardViewCard` -> `TileKind::Whiteboard` with `{ "boardId", "title" }`
    - `BrowserLive` / `BrowserTargets` -> `TileKind::Browser` with `{ "targetId", "url", "title", "engine" }`
  - `web_archive_card.rs`: `TileKind::Archive` with `{ "archiveId", "snapshotId", "url", "title" }`.
  - `env_profile_cards.rs`: `TileKind::Settings` with `{ "section": "environments" | "profiles", "envId" | "profileId" }` for "Open in Settings" links where applicable.

### 4. Wire Methods & Types Verified
All RPC calls use existing `crate::wire::methods::*` and `crate::wire::types::*` definitions:
- `McpAppGetView`, `McpAppCallTool`, `AppCallTool`, `AppCallStatus`, `AppClose`
- `HandoffResolve`, `BrowserScreenshot`
- `WebArchiveGet`, `WebArchiveReadFormat`, `WebArchiveUpdate`, `WebArchiveDelete`
- `ShareTermsAccept`, `ShareStop`, `SharePassword`
- `ApproveEnvironment`, `RunEnvironmentLogin`, `CheckEnvironmentLogins`, `ResolveAccessRequest`, `AddEnvAllowPattern`, `RevokeEnvAllowPattern`, `ProfileDraftDecide`

## Parity Notes & Open Items for Integrator
1. **No embedded HTML `<iframe>` inside transcript (`McpAppFrame`, `WebArchiveCard`)**:
   - Rune renders native UI trees rather than an inline DOM `<iframe>`.
   - `McpAppFrame` renders the full native chrome (server mono badge, lifecycle status pill, Q1 domain badge + expandable CSP/declared-domains drawer, error count + expandable error drawer, refresh via `McpAppGetView` + `AppCallStatus`, heavy-page `Load view` gate, structured `AppCallTool` / `McpAppCallTool` action controls, HTML snapshot text summary & structured result body, fullscreen modal overlay on `OVERLAY_MODALS` with `Escape` close, `Close` via `AppClose`, and `Open in pane` via `TileKind::View`).
   - `WebArchiveCard` renders full `Reader` markdown/text previews via `WebArchiveReadFormat`; `Page` (raw HTML) and `Shot` (binary PNG) render structured metadata/text-extract summaries with an `Open archive` button into `TileKind::Archive` (if a future native webview/image-decode surface is added for transcript cards, those two preview tabs can mount it directly).
2. **Read-only ANSI stream in `view_job_log` / `TerminalViewer`**:
   - Uses `rune_kit::ansi_log::{AnsiLog, AnsiLogView, AnsiPalette}` with `crate::theme_kit::kit(cx)` and `Tok::ansi_*` palette colours (never strips ANSI escape sequences into plain text). Includes follow-tail toggle, line-wrap toggle, and Copy button (`log.plain_text()` -> `tx.copy`). Interactive PTY emulation (`xterm.js`) lives in the dedicated `TileKind::Terminals` pane rather than inline in the transcript.
3. **`AccessRequestCard` deny note (`env_profile_cards.rs`)**:
   - Because `State` / `UiState` are frozen and do not expose a dynamic `TextEdit` map, clicking `+ note` reveals clickable preset deny-reason chips (`"Not needed for this task"`, `"Use read-only scope instead"`, `"Ask again later"`) that attach to `ResolveAccessRequest.note`. If free-text deny notes are desired later, add a `TextEdit` field to `SessionState` and swap the chip bar for a `TextField`.
4. **Non-card `public-share` chrome files**:
   - `crates/desktop/ui/src/components/public-share/{PublicSharePill,EventsChip,PublicShareHost}.tsx` are global window-chrome / top-bar / modal-host components rather than transcript tool cards, so they are not mounted inside `share_publish_card::view`. All transcript-facing modules (`SharePublishCard`, `SharePublishApproval`, `LiveBadge`, `PasswordOnce`, `wire.ts`, `actions.ts`) are ported and exported in `share_publish_card.rs`.
5. **Copy-button confirmation auto-reset**:
   - Copy confirmation flags in `s.ui` stay active until toggled/reset because there is no per-card timer on frozen `State`; a 1.5s auto-clear hook can be added in `session::poll` during integration if desired.
6. **Live push updates for `AppCallStatus` / `ShareStop` / `HandoffResolve`**:
   - Optimistic UI transitions and RPC responses are written immediately to `s.ui` so cards update cleanly even before the session reducer processes the follow-up daemon event. Once `session-store` / `reduce.rs` updates `entry.output` / `entry.meta`, card rendering naturally converges on the authoritative entry fields.
