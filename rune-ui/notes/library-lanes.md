# Surface 4 — Library & Viewers Lane Briefs

> **Authoritative wire names**: Every exact generated `crate::wire::methods::*`, `crate::wire::types::*`, and `crate::wire::Event::*` identifier is verified in `rune-ui/CONTRACT.md` § L.7. Always import from `crate::wire::{methods, types, Event}`.

## LANE: doc-sync

- **React files ported**:
  - `crates/desktop/ui/src/lib/docSync.ts`
  - `crates/desktop/ui/src/lib/yjsProvider.ts`
  - `crates/desktop/ui/src/lib/docAwareness.ts`
  - Reference Rust server schema: `crates/document/src/mirror.rs` (Yjs `XmlFragment` `"document-store"` for notes/boards; 7 `yrs::Map`s `meta`, `cards`, `links`, `frames`, `ink`, `marks`, `aliases` for whiteboards)
- **Owned files (`rune-ui/`)**:
  - `src/doc_sync/mod.rs`
  - `src/doc_sync/provider.rs`
  - `src/doc_sync/queue.rs`
  - `src/doc_sync/awareness.rs`
- **Seams coded to**:
  - Frozen `DocSyncState`, `DocSession`, `ConnectionStatus`, `PeerPresence` and functions `start`, `ensure_open`, `release`, `apply_local_update`, `send_awareness`, `on_event`, `poll` in `src/doc_sync/mod.rs` (called from `app.rs`, `viewer-notes`, `viewer-editor-core`, `viewer-board`, `whiteboard-model`).
  - Uses `yrs = "=0.28.2"` (`Transact`, `ReadTxn`, `WriteTxn`, `Update`, `StateVector`, `updates::decoder::Decode`) and `base64 = "0.23"`.
  - Uses `WakeKey::DOC_SYNC_FLUSH` (40 ms outbound debounce) and `WakeKey::DOC_SYNC_RETRY` (exponential backoff on disconnect).
- **RPCs & Events**:
  - Methods: `DocOpen`, `DocUpdate`, `DocJoin`, `DocAwareness`, `DocSubscribe`, `DocUnsubscribe`.
  - Types: `DocOpen`, `DocEvent`, `Joined`.
  - Events: `Event::DocumentChanged`, `Event::DocumentSharing`, `Event::RpcStream`.
- **States to handle**: `Idle`, `Connecting`, `Synced`, `Reconnecting` (backoff + queue preservation), `Offline` (local edits queued and flushed on reconnect), multi-subscriber ref-counting (`ref_count` so opening a note in two panes shares one `yrs::Doc` and only sends `DocClose` when `ref_count == 0`), agent vs human `PeerPresence` awareness.
- **Tricky details**:
  - Always increment `session.revision += 1` inside both local and remote update applications so downstream viewers (`viewer-editor-core`, `viewer-board`, `whiteboard-model`) can memoize derived trees on `revision` without re-reading `yrs` every frame.
  - Decode/encode Yjs updates using `yrs::Update::decode_v1` / `txn.encode_update_v1()` (standard Yjs v1 framing matching `crates/document`). Never panic on malformed base64 or truncated remote frames; log and trigger resync.
  - Never poll unconditionally: only arm `WakeKey::DOC_SYNC_FLUSH` when `pending_updates` is non-empty and `WakeKey::DOC_SYNC_RETRY` when `status == Reconnecting`.

---

## LANE: library-core

- **React files ported**:
  - `crates/desktop/ui/src/components/library/librarySources.ts`
  - `crates/desktop/ui/src/components/library/libraryFilter.ts`
  - `crates/desktop/ui/src/components/library/useLibraryItems.ts`
  - `crates/desktop/ui/src/components/library/origin.ts`
  - `crates/desktop/ui/src/components/library/originBack.tsx`
  - `crates/desktop/ui/src/components/library/moved.ts`
  - `crates/desktop/ui/src/components/library/names.ts`
  - `crates/desktop/ui/src/components/library/requirements.ts`
  - `crates/desktop/ui/src/components/library/grouping.ts`
- **Owned files (`rune-ui/`)**:
  - `src/library/router.rs`
  - `src/library/sources_registry.rs`
  - `src/library/filter.rs`
  - `src/library/items.rs`
  - `src/library/origin.rs`
  - `src/library/grouping.rs`
- **Seams coded to**:
  - `src/library/mod.rs` (`LibraryState`, `view_route`, `navigate_tile`, `tile_go_back`) and `src/library/sources/mod.rs` (`ALL_SOURCES`).
  - Exports `LibraryRoute`, `ViewHost`, `parse_route`, `open_library_target`, `LibraryItemType`, `LibraryRow`, `LibrarySource`, `ParsedQuery`, `FilterToken`, `UpdatedWindow`, `SortOrder`, `apply_filter`, `LibraryItemsStore`, `OriginBack`, `view_origin_back`, `group_rows`.
- **RPCs & Events**:
  - Calls `source.load(s)` across `ALL_SOURCES`; reacts to `Event::DocumentChanged`, `Event::DeckChanged`, `Event::KnowledgeChanged`, `Event::MeetingEvent`, `Event::BriefEvent`, `Event::TerminalWake`, `Event::SourceEvent` to invalidate only the affected source cache.
- **States to handle**:
  - **SECRETS ISOLATION INVARIANT**: `LibraryItemType` MUST contain ONLY the 14 non-secret types (`Artifact`, `WebArchive`, `Knowledge`, `Skill`, `Note`, `Board`, `Whiteboard`, `Deck`, `Terminal`, `TerminalHistory`, `Notebook`, `Ask`, `Meeting`, `Brief`). Secrets must NEVER appear in `ALL_SOURCES`, counts, tokens, or suggestions.
  - All 24 `LibraryRoute` URL patterns + query params (`?q=`, `?tab=`, `?from=`, `?section=`, `?anchor=`, `?path=`, `?node=`).
  - Filter tokens: `type:<kind>` (multi-select), `project:<slug>`, `updated:<today|7d|30d>`, `sub:<subkind>`, plus case-insensitive free-text match across `title`, `subtitle`, `search_blob`.
  - Grouping buckets (`Today`, `Yesterday`, `This week`, `This month`, `Earlier`; or by `Project` with `No project` last; or `None`).
  - `OriginBack` pill showing return label ("Back to Library", "Back to Notebook", etc.) and navigating back in `ViewHost::Route` or `ViewHost::Tile`.
- **Tricky details**:
  - `open_library_target` must honor `split: bool` (`⌘+Click` / middle-click opens a Trellis pane via `crate::panes::tiles::open::open_view_from_card` or dedicated `TileKind`; plain click in `ViewHost::Route` calls `app::navigate_view`; plain click in `ViewHost::Tile` calls `library::navigate_tile`).
  - Keep `LibraryItemsStore` cached counts updated only when underlying source revisions change, never rebuilding all 14 `Vec<LibraryRow>` inside `view()`.

---

## LANE: library-sources-a

- **React files ported**:
  - `crates/desktop/ui/src/components/library/sources/helpers.ts`
  - `crates/desktop/ui/src/components/library/sources/artifacts.ts`
  - `crates/desktop/ui/src/components/library/sources/webArchives.ts`
  - `crates/desktop/ui/src/components/library/sources/knowledge.ts`
  - `crates/desktop/ui/src/components/library/sources/skills.ts`
  - `crates/desktop/ui/src/components/library/sources/notes.ts`
  - `crates/desktop/ui/src/components/library/sources/boards.ts`
- **Owned files (`rune-ui/`)**:
  - `src/library/sources/helpers.rs`
  - `src/library/sources/artifacts.rs`
  - `src/library/sources/web_archives.rs`
  - `src/library/sources/knowledge.rs`
  - `src/library/sources/skills.rs`
  - `src/library/sources/notes.rs`
  - `src/library/sources/boards.rs`
- **Seams coded to**:
  - Implements `crate::library::sources_registry::LibrarySource` for the first 7 sources; registered in `src/library/sources/mod.rs`.
  - Reads cached lists from `s.viewers.{artifacts,webarchive,knowledge,notes}` and `s.library.skills`.
- **RPCs & Events**:
  - Triggers `methods::ListArtifacts`, `methods::WebArchiveList`, `methods::KnowledgeList`, `methods::ListSkills`, `methods::DocList` (filtered by `kind == "note"` and `kind == "board"`), and delete RPCs (`DeleteArtifact`, `WebArchiveDelete`, `KnowledgeDelete`, `RemoveSkill`, `DocDelete`).
- **States to handle**: Initial load, loading flag, per-source error string, empty list, row subtitle/badge/sub-kind (`mime_type` for artifacts, domain for web archives, directory path for knowledge, repo/builtin for skills, word/block stats for notes/boards), `open_row` (route vs tile vs split), `delete_row` with confirmation.
- **Tricky details**:
  - `helpers.rs` must provide shared `relative_time_label(updated_at_ms, now_ms)` ("just now", "5m ago", "2h ago", "3d ago", "MMM D") and `project_name_for(s, project_id)` used by both `library-sources-a` and `library-sources-b`.
  - Notes and Boards share `DocList`; split cleanly by `doc.kind` (`"board"` vs `"note"`) so neither duplicates the other.

---

## LANE: library-sources-b

- **React files ported**:
  - `crates/desktop/ui/src/components/library/sources/whiteboards.ts`
  - `crates/desktop/ui/src/components/library/sources/decks.ts`
  - `crates/desktop/ui/src/components/library/sources/terminals.ts`
  - `crates/desktop/ui/src/components/library/sources/terminalHistory.ts`
  - `crates/desktop/ui/src/components/library/sources/notebooks.ts`
  - `crates/desktop/ui/src/components/library/sources/asks.ts`
  - `crates/desktop/ui/src/components/library/sources/meetings.ts`
  - `crates/desktop/ui/src/components/library/sources/briefs.ts`
- **Owned files (`rune-ui/`)**:
  - `src/library/sources/whiteboards.rs`
  - `src/library/sources/decks.rs`
  - `src/library/sources/terminals.rs`
  - `src/library/sources/terminal_history.rs`
  - `src/library/sources/notebooks.rs`
  - `src/library/sources/asks.rs`
  - `src/library/sources/meetings.rs`
  - `src/library/sources/briefs.rs`
- **Seams coded to**:
  - Implements `crate::library::sources_registry::LibrarySource` for the remaining 8 sources; uses `crate::library::sources::helpers`.
  - Reads cached lists from `s.whiteboard.list`, `s.deck.list`, `s.viewers.{terminals,notebooks,meetings}`.
- **RPCs & Events**:
  - Triggers `methods::DocList` (`kind == "whiteboard"`), `methods::DeckList`, `methods::TerminalsList`, `methods::TerminalHistoryList`, `methods::NotebookList`, `methods::NotebookAskList`, `methods::MeetingList`, `methods::BriefList`, plus delete RPCs (`DocDelete`, `DeckDelete`, `TerminalClose`, `TerminalHistoryDelete`, `NotebookDelete`, `MeetingDelete`, `BriefDelete`).
- **States to handle**: Live vs exited terminals (`badge`: `"Running"` / `"Exited"`), pinned decks (`pinned: true`), meeting status (`"Recording"`, `"Processing"`, `"Ready"`), notebook item count subtitle, ask question preview + parent notebook route (`/notebooks/:nb/asks/:id`), briefs preview + source meeting link.
- **Tricky details**:
  - Never list Secrets in any source. Ensure `open_row` sets the exact `TileKind` (`Whiteboard`, `Deck`, `Terminals`, or `View` with `route_path`) so dragging or `⌘+Click` opens the native pane kind.

---

## LANE: library-ui

- **React files ported**:
  - `crates/desktop/ui/src/routes/library.tsx`
  - `crates/desktop/ui/src/components/library/Page.tsx`
  - `crates/desktop/ui/src/components/library/Overview.tsx`
  - `crates/desktop/ui/src/components/library/UnifiedLibrary.tsx`
  - `crates/desktop/ui/src/components/library/LibraryOmnibox.tsx`
  - `crates/desktop/ui/src/components/library/ScrollableChipRow.tsx`
  - `crates/desktop/ui/src/components/library/WebArchiveGrid.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/library/page.rs`
  - `src/library/overview.rs`
  - `src/library/unified_library.rs`
  - `src/library/omnibox.rs`
  - `src/library/scrollable_chip_row.rs`
  - `src/library/web_archive_grid.rs`
- **Seams coded to**:
  - Called by `src/library/mod.rs` (`page::view`, `omnibox::on_key`, `unified_library::on_key`, `poll` for `WakeKey::LIBRARY_AGO`).
  - Calls `library::{filter, grouping, items, router, sources_registry}`.
- **RPCs & Events**: Indirect via `library::items` and `LibrarySource::load/open_row/delete_row`; New-item menu creates via `DocCreate`, `DeckCreate`, `NotebookCreate`, `TerminalOpen`, or navigates to `/meetings/new`.
- **States to handle**:
  - **Page**: Header (`Library` title, `+ New` dropdown menu, List/Grid toggle when Web Archives filter is active, Refresh button).
  - **Omnibox**: Removable `type:`/`project:`/`updated:`/`sub:` chips, free-text input, floating suggestion dropdown (`↑`/`↓`/`Enter`/`Tab` to insert chip, `Backspace` on empty text pops last chip, `Escape` closes dropdown, `/` focuses omnibox). Zero secret tokens/suggestions.
  - **ScrollableChipRow**: `All` + 14 multi-select type chips with live counts (`tabular-nums`), horizontal scroll with left/right fade gradients and chevron buttons.
  - **Filter/Sort row**: Project dropdown, Updated window dropdown, Grouping toggle (`Date`/`Project`/`None`), Sort select (`Newest`/`Oldest`/`Title`/`Type`), match count.
  - **UnifiedLibrary**: Virtualized (`El::virtual_rows`) 44px dense rows with group headers, kind icon, truncated title + subtitle + project badge, relative time, hover-revealed Split / Popout / More (`...`) menu (Open, Open in split, Open in new window, Copy link, Delete with confirm modal). Keyboard `↑`/`↓`/`Enter`/`⌘+Enter`.
  - **WebArchiveGrid**: Responsive 3-col thumbnail card grid (screenshot preview, favicon/domain, title, capture date, hover open/split/delete).
  - **Empty / Loading / Partial-Error**: Shimmer skeleton rows, filtered-empty state with `Clear filters`, total-empty onboarding state, per-source error banner with Retry.
- **Tricky details**:
  - Use `.hover_group("lib-row")` + `.group_opacity("lib-row", 0.0, 1.0)` for row action buttons — NEVER `on_hover` state mutations.
  - Arm `WakeKey::LIBRARY_AGO` (60 s) ONLY while `/library` is mounted.
  - Every virtualized row must have a stable unique key `format!("lib-row:{}:{}", row.kind as u8, row.id)`.

---

## LANE: library-tools

- **React files ported**:
  - `crates/desktop/ui/src/routes/tools.tsx`
  - `crates/desktop/ui/src/components/library/Tools.tsx`
  - `crates/desktop/ui/src/components/library/ToolCategories.tsx`
  - `crates/desktop/ui/src/components/library/Builtins.tsx`
  - `crates/desktop/ui/src/components/library/AddMcpDialog.tsx`
  - `crates/desktop/ui/src/components/library/AlwaysAskSelect.tsx`
  - `crates/desktop/ui/src/components/library/mcp-home.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/library/tools.rs`
  - `src/library/tool_categories.rs`
  - `src/library/builtins.rs`
  - `src/library/add_mcp_dialog.rs`
  - `src/library/always_ask_select.rs`
  - `src/library/mcp_home.rs`
- **Seams coded to**:
  - `ToolsState` in `src/library/tools.rs`, called by `src/library/mod.rs` (`tools::view`, `tools::ensure_loaded`, `tools::on_event`, `tools::on_key`).
- **RPCs & Events**:
  - Methods: `ListMcp`, `AddMcpServer`, `RemoveMcpServer`, `TestMcpServer`, `McpStart`, `McpStatus`, `McpLogin`, `McpLogout`, `SyncMcp`, `AddMcpRepo`, `SetMcpHome`, `SetMcpGate`, `SetMcpHidden`, `SetMcpCategory`, `ListBuiltins`, `SetBuiltinsDisabled`, `ListToolCategories`, `SetToolCategory`, `UpsertToolCategory`, `DeleteToolCategory`, `GetAlwaysAsk`, `SetAlwaysAsk`.
  - Types: `McpServer`, `McpToolInfo`, `McpTestResult`, `McpHomeAction`, `BuiltinTool`, `ToolCategoryInfo`, `AlwaysAskState`.
  - Events: `Event::ToolsMcpProgress`.
- **States to handle**:
  - 3 tabs (`MCP Servers`, `Builtins`, `Categories`) synced with `?tab=`, plus search filter and `OriginBack`.
  - **MCP Servers**: Server rows (status dot: connected/connecting/error/disabled, transport badge, tool count, Test button with latency/error readout, Enable toggle, Expand to inspect `McpToolInfo` schemas + per-tool `AlwaysAskSelect`, Remove with confirm), `McpHome` curated discovery/install banner, `Sync` button.
  - **AddMcpDialog**: Modal with Transport switcher (`stdio` command+args+env / `sse` url+headers / `http` url+headers), key-value env/header editor rows, Test Connection inline preview, validation error state, Save button.
  - **Builtins**: Filterable list of `BuiltinTool`s grouped by category, description, and per-tool `AlwaysAskSelect` (`Default` / `Always ask` / `Always allow`).
  - **Categories**: `ToolCategoryInfo` cards with master enable switch, tool count, description.
- **Tricky details**: Keep `AddMcpDialog` modal keyboard-trapped (`Escape` closes, `Enter` does not accidentally submit while editing env rows). Show live `McpProgress` text when a server is installing/connecting.

---

## LANE: library-skills

- **React files ported**:
  - `crates/desktop/ui/src/routes/skills.tsx`
  - `crates/desktop/ui/src/routes/skills.$name.tsx`
  - `crates/desktop/ui/src/components/library/Skills.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/library/skills.rs`
- **Seams coded to**:
  - `SkillsState` and `start`, `ensure_loaded`, `select_skill`, `view`, `on_key` in `src/library/skills.rs` (called by `src/library/mod.rs` and `src/panes/tiles/kinds/skill.rs`).
- **RPCs & Events**:
  - Methods: `ListSkills`, `LoadSkill`, `AddSkill`, `RemoveSkill`, `AddSkillRepo`, `RemoveSkillRepo`, `SyncSkills`.
  - Types: `SkillMeta`, `SkillBody`.
- **States to handle**:
  - Split master-detail view (when hosted at `/skills` or `/skills/:name`) or single skill detail (when opened in `TileKind::Skill`).
  - Left pane (`280px`): search input, `Sync` button (spinning icon while syncing), `+ Add skill` / `+ Add repo` inline modal, list of `SkillMeta` grouped by source (`User`, `Workspace`, `Built-in`, repos) with active selection highlight.
  - Right pane: skill header (name, source badge, description, slash-command pill `/skill-name`, Copy prompt, Open in New Chat, Remove button for removable skills) + full `SkillBody` rendered via `rune_kit::Markdown` + Raw source toggle.
  - Loading, empty ("No skills installed"), error, and not-found states.
- **Tricky details**: Reuse `rune_kit::Markdown` for `SKILL.md` body and `rune_kit::syntax` for raw frontmatter/markdown view. Preserve `?from=` `OriginBack` in header.

---

## LANE: sidebar-library-parity

- **React files ported**:
  - `crates/desktop/ui/src/components/sidebar/LibraryPopover.tsx`
  - `crates/desktop/ui/src/components/sidebar/CreateTerminal.tsx`
  - `crates/desktop/ui/src/components/sidebar/Decks.tsx`
  - `crates/desktop/ui/src/components/sidebar/Whiteboards.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/sidebar/library_popover.rs`
  - `src/sidebar/create_terminal.rs`
  - `src/sidebar/decks.rs`
  - `src/sidebar/whiteboards.rs`
- **Seams coded to**:
  - Existing `src/sidebar/mod.rs` (`SidebarState`) and `src/panes` (`open_tile`, `start_sidebar_drag`, `lib_popout::open_popout`), `crate::app::navigate_view`, `crate::library::{items, router}`.
- **RPCs & Events**:
  - `DocCreate` (note/board/whiteboard), `DeckCreate`, `TerminalOpen`, `DocList`, `DeckList`, `TerminalsList`.
- **States to handle**:
  - **LibraryPopover**: Remove all `open_unported_notice` placeholders! Implement full parity:
    1. Quick-create row (`New note`, `New board`, `New whiteboard`, `New deck`, `New terminal`) — click creates and opens in active pane; `⌘+Click` opens in split pane.
    2. Section links: `All Library` (`/library`), `Notes`, `Boards`, `Whiteboards`, `Decks`, `Notebooks`, `Knowledge`, `Artifacts`, `Terminals`, `Meetings`, `Tools & MCP`, `Skills` — plus a horizontal divider followed by **`Secrets Vault`** (`/secrets`, lock icon, isolated).
    3. **Recent** section (up to 6 most recent non-secret items from `s.library.items`): click opens, hover shows Split & Popout buttons (`hover_group`/`group_opacity`), pointer-drag starts `panes::start_sidebar_drag` with the item's `DragPayload::Tile` or `DragPayload::View`.
  - **CreateTerminal**: Inline terminal launcher modal/popover (working directory / project / shell / cloud node selector) -> `TerminalOpen` -> opens `TileKind::Terminals`.
  - **Decks & Whiteboards sidebar sections**: Real lists with `+ New` button, click to open in pane, `⌘+Click` split, popout, drag-to-pane, context menu (Rename, Pin/Unpin, Delete).
- **Tricky details**: Never mutate state on hover; use `hover_group` + `group_opacity`. Ensure clicking any popover item closes the rail/library popover cleanly.

---

## LANE: secrets-vault-list

- **React files ported**:
  - `crates/desktop/ui/src/routes/secrets.tsx`
  - `crates/desktop/ui/src/routes/vault.tsx`
  - `crates/desktop/ui/src/routes/vault.environments.tsx`
  - `crates/desktop/ui/src/components/library/secrets/VaultView.tsx`
  - `crates/desktop/ui/src/components/library/secrets/VaultListPane.tsx`
  - `crates/desktop/ui/src/components/library/secrets/vaultFilter.ts`
  - `crates/desktop/ui/src/components/library/secrets/labels.ts`
  - `crates/desktop/ui/src/components/library/secrets/types.ts`
  - `crates/desktop/ui/src/components/library/secrets/sso.ts`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/secrets/vault_view.rs`
  - `src/viewers/secrets/vault_list_pane.rs`
  - `src/viewers/secrets/vault_filter.rs`
  - `src/viewers/secrets/labels.rs`
  - `src/viewers/secrets/types.rs`
  - `src/viewers/secrets/sso.rs`
- **Seams coded to**:
  - `src/viewers/secrets/mod.rs` (`SecretsVaultState`, `VaultTab`); calls `vault_detail_pane::view` (lane `secrets-vault-detail`) and `unlock_host::view` / `settings_tab::view` / `add_connection::view` (lane `secrets-vault-conn`).
- **RPCs & Events**:
  - Methods: `VaultStatus`, `ListSecrets`, `ListSecretConnections`, `ListExternalSecrets`, `ListSends`, `VaultSeal`.
  - Types: `VaultStatus`, `SecretInfo`, `ConnInfo`, `SendRecord`, `SecretsKind`, `SecretSourceKind`.
  - Events: `Event::SecretsEvents`.
- **States to handle**:
  - Vault locked / uninitialized / unsealing -> delegates to `unlock_host::view`.
  - Vault unlocked -> top bar (`Secrets` | `External` | `Sends` | `Settings` tabs, `+ Add secret`, `Lock vault` button, SSO pending banner from `sso.rs`).
  - Left `VaultListPane` (`300px`): search box, filter pills (`All`, `Login`, `API Key`, `Env`, `Note`, external connection chips), virtualized `El::virtual_rows` list with kind icon, name, username/path subtitle, external provider badge, selected highlight, empty/filtered-empty/loading states.
  - `/vault/environments` route opens directly to the environment-filtered view.
- **Tricky details**: Strictly isolated from `/library`. Ensure `start`, `ensure_loaded`, `on_event`, `poll`, `on_key`, `view` match `src/viewers/secrets/mod.rs` signatures exactly.

---

## LANE: secrets-vault-detail

- **React files ported**:
  - `crates/desktop/ui/src/components/library/secrets/VaultDetailPane.tsx`
  - `crates/desktop/ui/src/components/library/secrets/reveal.ts`
  - `crates/desktop/ui/src/components/library/secrets/AddSecretModal.tsx`
  - `crates/desktop/ui/src/components/library/secrets/SendDialog.tsx`
  - `crates/desktop/ui/src/components/library/secrets/DestinationPicker.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/secrets/vault_detail_pane.rs`
  - `src/viewers/secrets/reveal.rs`
  - `src/viewers/secrets/add_secret_modal.rs`
  - `src/viewers/secrets/send_dialog.rs`
  - `src/viewers/secrets/destination_picker.rs`
- **Seams coded to**:
  - `SecretsVaultState`, `AddSecretModalState`, `SendDialogState` in `src/viewers/secrets/mod.rs`; `reveal::poll` wired from `secrets/mod.rs`.
- **RPCs & Events**:
  - Methods: `SecretShowCard`, `SecretShowReveal`, `SetSecret`, `DeleteSecret`, `RestoreSecret`, `RevealExternalSecret`, `DeleteExternalSecret`, `ImportExternalSecret`, `CreateSend`, `RevokeSend`, `CopySendLink`.
  - Types: `SecretInfo`, `SecretShowReveal`, `SecretShowTotp`, `SendRecord`, `DestinationView`, `VersionInfo`.
- **States to handle**:
  - **VaultDetailPane**: No-selection empty state; selected secret view (header with kind icon, title, destination chip, `Send`, `Edit`, `Delete` with confirm); field rows with masked `••••••••` value, Reveal toggle (with 30 s auto-remask timer via `WakeKey::SECRETS_REVEAL`), Copy button ("Copied" feedback), TOTP live 6-digit code + 30 s progress bar, Notes section, Version history collapsible list.
  - **AddSecretModal**: Create & Edit modes; kind selector (`Login`, `API Key`, `Env`, `Secure Note`), dynamic key/value field editor, `DestinationPicker` (Local Vault vs connected External vaults), validation, saving spinner.
  - **SendDialog**: Create expiring share link (expiry picker 1h/24h/7d, max views, optional password), generated URL box with Copy button, active Sends list with Revoke action.
- **Tricky details**: Never leave revealed plaintext in memory after `WakeKey::SECRETS_REVEAL` expires or when the user locks the vault or selects a different secret — zero/clear `revealed_values` immediately.

---

## LANE: secrets-vault-conn

- **React files ported**:
  - `crates/desktop/ui/src/components/library/secrets/AddConnection.tsx`
  - `crates/desktop/ui/src/components/library/secrets/ConnSettings.tsx`
  - `crates/desktop/ui/src/components/library/secrets/SettingsTab.tsx`
  - `crates/desktop/ui/src/components/library/secrets/UnlockCard.tsx`
  - `crates/desktop/ui/src/components/library/secrets/UnlockHost.tsx`
  - `crates/desktop/ui/src/components/library/secrets/VaultSettings.tsx`
  - `crates/desktop/ui/src/components/library/secrets/PasswordForm.tsx`
  - `crates/desktop/ui/src/components/library/secrets/unseal.ts`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/secrets/add_connection.rs`
  - `src/viewers/secrets/conn_settings.rs`
  - `src/viewers/secrets/settings_tab.rs`
  - `src/viewers/secrets/unlock_card.rs`
  - `src/viewers/secrets/unlock_host.rs`
  - `src/viewers/secrets/vault_settings.rs`
  - `src/viewers/secrets/password_form.rs`
  - `src/viewers/secrets/unseal.rs`
- **Seams coded to**:
  - `SecretsVaultState`, `AddConnectionState` in `src/viewers/secrets/mod.rs`; `unseal::poll` wired from `secrets/mod.rs`.
- **RPCs & Events**:
  - Methods: `VaultAddPassword`, `VaultChangePassword`, `VaultUnseal`, `VaultSeal`, `VaultSetAutoUnlock`, `AddSecretConnection`, `RemoveSecretConnection`, `ProbeSecretConnection`, `VaultUnsealRequests`, `VaultAnswerUnseal`, `VaultUnlockDevices`, `VaultAddDevice`, `VaultRemoveMethod`, `GetSecretUxSettings`, `SetSecretUxSetting`, `GetExternalSettings`, `SetExternalSetting`.
  - Types: `VaultStatus`, `ConnInfo`, `ConnConfig`, `ConnSettings`, `ConnStatus`, `LoginForm`, `LoginStep`, `UnlockDevice`, `UnsealRequestView`, `SecretUxSettings`, `ExternalSettings`.
- **States to handle**:
  - **UnlockHost / UnlockCard / PasswordForm**: First-time vault setup (create + confirm master password + strength bar), Locked state (master password submit, Touch ID / device unlock button, error shake/message), Unsealing state (pending `UnsealRequestView` approval cards polled via `WakeKey::VAULT_UNSEAL_POLL` only while pending).
  - **SettingsTab / VaultSettings**: Auto-lock timeout select, clipboard clear timeout, registered `UnlockDevice` list, Change password / Lock now actions.
  - **AddConnection / ConnSettings**: Provider selector (`1Password`, `Bitwarden`, `Vaultwarden`, `AWS Secrets Manager`, `Env file`), multi-step `LoginForm`/`LoginStep` auth (password / SSO / 2FA), Test connection badge, sync interval, Remove connection with confirm.
- **Tricky details**: Mask password inputs cleanly with eye toggle; stop `WakeKey::VAULT_UNSEAL_POLL` immediately once vault unlocks or leaves `/secrets`.

---

## LANE: viewer-artifacts

- **React files ported**:
  - `crates/desktop/ui/src/routes/artifacts.tsx`
  - `crates/desktop/ui/src/routes/artifacts.$id.tsx`
  - `crates/desktop/ui/src/components/artifacts/Viewer.tsx`
  - `crates/desktop/ui/src/components/artifacts/ArchiveView.tsx`
  - `crates/desktop/ui/src/components/artifacts/SessionLabel.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/artifacts/mod.rs`
  - `src/viewers/artifacts/viewer.rs`
  - `src/viewers/artifacts/archive_view.rs`
  - `src/viewers/artifacts/session_label.rs`
- **Seams coded to**:
  - `ArtifactsViewerState` and `start`, `on_event`, `on_key`, `view_list`, `view_detail` in `src/viewers/artifacts/mod.rs` (called by `viewers/mod.rs`, `library/mod.rs`, `panes/tiles/kinds/artifact.rs`).
  - **MUST REUSE** existing renderers: `crate::session::{artifact_card, mermaid_card, typst_card, model3d_card, media_image, media_player}`, `crate::typst_doc`, `crate::three_d`, `crate::web`, `rune_kit::{Markdown, syntax, Table, diff}`.
- **RPCs & Events**:
  - Methods: `ListArtifacts`, `GetArtifact`, `ReadArtifactBytes`, `SearchArtifacts`, `DeleteArtifact`, `ExportArtifact`, `ArtifactArchiveList`, `ArtifactArchiveExtract`.
  - Types: `Artifact`, `ArtifactManifest`, `ArtifactBytes`, `ArtifactSearchHit`, `ArchiveListing`, `ArchiveEntry`, `ExportResult`.
  - Events: `Event::ArtifactShown`.
- **States to handle**:
  - `/artifacts` index (search input, kind filter chips, list rows with size/MIME/session label).
  - `/artifacts/:id` detail: header (`OriginBack`, filename/title, `SessionLabel` clickable link to source chat session, MIME + byte size badge, version switcher if multi-version, Copy, Export dropdown, Open in split, Delete), body dispatching by kind (Markdown, Code with syntax highlight, HTML via `crate::web`, SVG/Image via `media_image`, Mermaid via `mermaid_card`, Typst via `typst_card`, 3D via `three_d`, CSV/TSV via `rune_kit::Table`, Audio/Video via `media_player`, Zip/Tar archive via `ArchiveView` tree + file preview + extract, Binary fallback download card).
- **Tricky details**: Decode `ArtifactBytes` base64 once on load into cached text/image handles in `ArtifactsViewerState` — never decode base64 inside `view()`.

---

## LANE: viewer-webarchive

- **React files ported**:
  - `crates/desktop/ui/src/routes/archives.$id.tsx`
  - `crates/desktop/ui/src/components/webarchive/WebArchiveViewer.tsx`
  - `crates/desktop/ui/src/components/webarchive/types.ts`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/webarchive/mod.rs`
  - `src/viewers/webarchive/viewer.rs`
  - `src/viewers/webarchive/types.rs`
- **Seams coded to**:
  - `WebArchiveViewerState` and `start`, `on_event`, `poll`, `on_key`, `view` in `src/viewers/webarchive/mod.rs` (called by `library/mod.rs` and `panes/tiles/kinds/archive.rs`).
  - **MUST REUSE** `rune_kit::Markdown` (Reader mode), `crate::web` (Rendered HTML mode), `rune_kit::media_viewer` (Screenshot mode), `rune_kit::syntax` (Raw HTML/JSON).
- **RPCs & Events**:
  - Methods: `WebArchiveList`, `WebArchiveGet`, `WebArchiveFormat`, `WebArchiveDelete`, `WebArchiveSearch`, `WebArchiveTag`.
  - Types: `WebArchiveDetail`, `WebArchiveFormatPayload`, `WebArchiveSnapshotRow`, `WebArchiveListItem`, `OutboundLink`, `HttpMeta`.
- **States to handle**:
  - Top bar: `OriginBack`, page title + clickable source URL, capture timestamp, Snapshot switcher dropdown (`WebArchiveSnapshotRow`), Format segmented control (`Reader` | `HTML` | `Screenshot` | `Links` | `Metadata` | `Raw`), Tag pills + add/remove tag input, Open original URL, Delete with confirm.
  - Per-format lazy loading (`WebArchiveFormat` fetched on tab switch and cached per `(archive_id, snapshot_id, format)`).
  - Loading, format-unavailable notice, and error states.
- **Tricky details**: Release the `crate::web::WebSurface` cleanly whenever the user leaves `HTML` format or closes the archive tile.

---

## LANE: viewer-notes

- **React files ported**:
  - `crates/desktop/ui/src/routes/notes.tsx`
  - `crates/desktop/ui/src/routes/notes.$id.tsx`
  - `crates/desktop/ui/src/routes/boards.tsx`
  - `crates/desktop/ui/src/components/notes/NotesList.tsx`
  - `crates/desktop/ui/src/components/notes/NotePage.tsx`
  - `crates/desktop/ui/src/components/notes/NoteOutline.tsx`
  - `crates/desktop/ui/src/components/notes/NoteChat.tsx`
  - `crates/desktop/ui/src/components/notes/ChatPicker.tsx`
  - `crates/desktop/ui/src/components/notes/ExportMenu.tsx`
  - `crates/desktop/ui/src/components/notes/MoveNote.tsx`
  - `crates/desktop/ui/src/components/notes/ServerChip.tsx`
  - `crates/desktop/ui/src/components/notes/wideLayout.ts`
  - `crates/desktop/ui/src/components/notes/stats.ts`
  - `crates/desktop/ui/src/components/notes/groups.ts`
  - `crates/desktop/ui/src/components/notes/create.ts`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/notes/{mod,notes_list,note_page,note_outline,note_chat,chat_picker,export_menu,move_note,server_chip,wide_layout,stats,groups,create}.rs`
- **Seams coded to**:
  - `NotesState` in `src/viewers/notes/mod.rs` (called by `library/mod.rs`, `panes/tiles/kinds/note.rs`, `viewer-notebooks`).
  - Calls `doc_sync::ensure_open(s, doc_id, "note", tx)` and delegates editor body to `crate::viewers::editor::document_page::view`.
- **RPCs & Events**:
  - Methods: `DocList`, `DocCreate`, `DocDelete`, `DocRename`, `DocMove`, `DocExport`, `DocSnapshots`, `DocSnapshotCreate`, `DocSnapshotRead`, `DocRestore`, `DocStats`.
  - Types: `DocSummary`, `DocMeta`, `DocStats`, `SnapshotInfo`, `DocumentSharing`.
  - Events: `Event::DocumentChanged`, `Event::DocEvent`.
- **States to handle**:
  - `/notes` & `/boards` index pages: search filter, grouped sections (Pinned / Today / This week / Earlier or by Project), `+ New note` / `+ New board`, row hover actions (split, popout, move, delete).
  - `/notes/:id` (`NotePage`): sticky header (`OriginBack`, inline editable title, sync status badge, `ServerChip` showing connected agents/peers, Wide/Narrow layout toggle `680px`/`1040px`, Outline rail toggle, Linked Chat panel toggle + `ChatPicker`, `ExportMenu` Markdown/HTML/PDF/Copy, Snapshots history drawer with Create & Restore, `MoveNote` project dialog, Delete with confirm), footer word/char/reading-time `stats`.
- **Tricky details**: `NoteChat` embeds a compact linked session thread via existing `crate::session` read/send helpers (do NOT re-port transcript rendering). Ensure clicking an item in `NoteOutline` scrolls the editor block into view via `Tx::scroll_to_anchor`.

---

## LANE: viewer-editor-core

- **React files ported**:
  - `crates/desktop/ui/src/components/editor/DocumentPage.tsx`
  - `crates/desktop/ui/src/components/editor/Editor.tsx`
  - `crates/desktop/ui/src/components/editor/blocks.ts`
  - `crates/desktop/ui/src/components/editor/CodeBlock.tsx`
  - `crates/desktop/ui/src/components/editor/FrontmatterBlock.tsx`
  - `crates/desktop/ui/src/components/editor/FileBlock.tsx`
  - `crates/desktop/ui/src/components/editor/ImageBlock.tsx`
  - `crates/desktop/ui/src/components/editor/noteImages.ts`
  - `crates/desktop/ui/src/components/editor/noteLinks.ts`
  - `crates/desktop/ui/src/components/editor/taskKeyLinks.ts`
  - `crates/desktop/ui/src/components/editor/reveal.ts`
  - `crates/desktop/ui/src/components/editor/shortcuts.ts`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/editor/{document_page,editor,blocks,code_block,frontmatter_block,file_block,image_block,note_images,note_links,task_key_links,reveal,shortcuts}.rs`
- **Seams coded to**:
  - `src/viewers/editor/mod.rs` (`EditorState`, `BlockKind`, `BlockNode`, `Selection`), `crate::doc_sync` (`yrs::XmlFragment` `"document-store"`), and chrome overlays in `viewer-editor-chrome` (`formatting_toolbar`, `find_bar`, `image_lightbox`, `guest_attachments`).
- **RPCs & Events**:
  - Methods: `DocAttach`, `DocReadAttachment` (for image/file blocks); Yjs mutations go through `doc_sync::apply_local_update`.
- **States to handle**:
  - Block types: `Paragraph`, `Heading(1..=3)`, `BulletListItem`, `NumberedListItem`, `CheckListItem` (interactive checkbox), `Quote`, `CodeBlock` (`rune_kit::CodeEditor` + language picker + copy), `FrontmatterBlock` (collapsible YAML key-value table), `ImageBlock` (caption, resize, click -> `image_lightbox`), `FileBlock` (filename, size, download/open), `Table`, `Divider`.
  - Slash command popover (`/`) to insert/turn-into any block kind; Markdown auto-shortcuts (`# `, `- `, `1. `, `[ ] `, ```` ``` ````, `> `, `---`).
  - Inline `[[note-link]]` autocomplete & click navigation, `TASK-123` link pills, `reveal` highlight pulse when navigated via `#anchor`.
  - Drag handle (`grip_vertical`) for block reorder via `rune_kit::sortable`, `Tab`/`Shift+Tab` indent/outdent, `⌘Z`/`⌘⇧Z` undo/redo, `⌘B`/`⌘I`/`⌘U`/`⌘E`/`⌘K`.
- **Tricky details**:
  - **CRITICAL RUNE PERF RULE**: Only mount ONE live editable `TextArea`/`TextInput` for the currently focused block; render all other blocks as lightweight styled `Text`/`Markdown` rows and switch focus on click or `↑`/`↓` boundary keys.
  - Cache parsed `Vec<BlockNode>` keyed by `doc_session.revision: u64`; never walk `yrs::XmlFragment` on every `view()`.

---

## LANE: viewer-editor-chrome

- **React files ported**:
  - `crates/desktop/ui/src/components/editor/FormattingToolbar.tsx`
  - `crates/desktop/ui/src/components/editor/FindBar.tsx`
  - `crates/desktop/ui/src/components/editor/findPlugin.ts`
  - `crates/desktop/ui/src/components/editor/ImageLightbox.tsx`
  - `crates/desktop/ui/src/components/editor/GuestAttachments.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/editor/formatting_toolbar.rs`
  - `src/viewers/editor/find_bar.rs`
  - `src/viewers/editor/find_plugin.rs`
  - `src/viewers/editor/image_lightbox.rs`
  - `src/viewers/editor/guest_attachments.rs`
- **Seams coded to**:
  - `EditorState`, `FindBarState`, `ImageLightboxState` in `src/viewers/editor/mod.rs`; called by `viewer-editor-core` (`document_page.rs`, `editor.rs`, `image_block.rs`).
- **RPCs & Events**: Indirect via `doc_sync` and `DocReadAttachment`.
- **States to handle**:
  - **FormattingToolbar**: Floating pill toolbar anchored above non-empty text selection: Bold, Italic, Underline, Strikethrough, Inline Code, Highlight, Link popover (URL input + apply/unlink), Block-type turn-into dropdown, Indent/Outdent.
  - **FindBar & find_plugin**: `⌘F` / `⌘⌥F` floating top-right bar with Find input, Replace input (collapsible), Case-sensitive (`case_sensitive`), Whole-word (`whole_word`) toggles, `N of M` match counter, Prev/Next (`Enter`/`Shift+Enter`), Replace / Replace All (`replace`/`replace_all`), Close (`Escape`). Debounce search via `WakeKey::EDITOR_FIND_DEBOUNCE` (120 ms).
  - **ImageLightbox**: Fullscreen backdrop modal showing `rune_kit::media_viewer` zoom/pan image, caption, prev/next across document images, download/copy, `Escape` to close.
  - **GuestAttachments**: Compact attachment chip strip for shared/guest-attached files on a document.
- **Tricky details**: `find_plugin` returns `(block_id, byte_range)` match spans consumed by `viewer-editor-core` for match highlighting; keep active match highlighted in `accent` and other matches in `accent/25`.


---

## LANE: viewer-board

- **React files ported**:
  - `crates/desktop/ui/src/routes/boards.$id.tsx`
  - `crates/desktop/ui/src/components/board/BoardReader.tsx`
  - `crates/desktop/ui/src/components/board/sections.ts`
  - `crates/desktop/ui/src/components/board/Toc.tsx`
  - `crates/desktop/ui/src/components/board/SidePane.tsx`
  - `crates/desktop/ui/src/components/board/Ask.tsx`
  - `crates/desktop/ui/src/components/board/Tour.tsx`
  - `crates/desktop/ui/src/components/board/reveal.ts`
  - `crates/desktop/ui/src/components/board/anchors.ts`
  - `crates/desktop/ui/src/components/board/blocks.tsx`
  - `crates/desktop/ui/src/components/board/live.ts`
  - `crates/desktop/ui/src/components/board/units.ts`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/board/{mod,board_reader,sections,toc,side_pane,ask,tour,reveal,anchors,blocks,live,units}.rs`
- **Seams coded to**:
  - `BoardState` in `src/viewers/board/mod.rs` (called by `library/mod.rs` for `LibraryRoute::BoardDetail`).
  - Reads Yjs `"document-store"` via `crate::doc_sync::ensure_open(s, id, "board", tx)` and reuses `rune_kit::Markdown`, `crate::session::surface::registry`, `crate::session::{mermaid_card, typst_card, model3d_card}`.
- **RPCs & Events**:
  - Methods: `DocOpen`, `DocUpdate`, `DocClose` (via `doc_sync`), `DocExport`, plus session ask/send RPCs when the user asks a question about a highlighted excerpt/anchor.
  - Events: `Event::DocEvent`, `Event::DocumentChanged`.
- **States to handle**:
  - Read-first editorial layout: top header (`OriginBack`, board title, live agent activity indicator from `live.rs`, `TOC` toggle, `SidePane` toggle, `Tour` button, `Open in Editor` button).
  - Left `Toc` (`220px`): section tree with active-section highlight and anchor counts; clicking scrolls to section via `Tx::scroll_to_anchor`.
  - Center prose reader (`max-w-[740px]`): parsed sections/units (`sections.rs`, `units.rs`), rich block rendering (`blocks.rs`), inline `SectionAnchor` pills (`anchors.rs`), deep-link reveal pulse (`reveal.rs` for `?section=`/`?anchor=`), hover-revealed "Quote in Ask" / "Copy anchor link" button.
  - Floating bottom `Tour` bar (`tour.rs`): guided walkthrough step counter (`Step 2 of 6`), Prev/Next/Exit buttons, auto-scrolling and pulsing the active unit.
  - Right `SidePane` (`340px`): tabs for `Excerpts` (pinned quotes/anchors) and `Ask` (`ask.rs` inline Q&A bound to selected board excerpts).
- **Tricky details**: Memoize `parse_sections(ydoc)` on `doc_session.revision`. Support keyboard `j`/`k` or `←`/`→` stepping while a Tour is active and `Escape` to exit Tour.

---

## LANE: viewer-knowledge

- **React files ported**:
  - `crates/desktop/ui/src/routes/knowledge.tsx`
  - `crates/desktop/ui/src/routes/knowledge.$.tsx`
  - `crates/desktop/ui/src/components/knowledge/KnowledgeExplorer.tsx`
  - `crates/desktop/ui/src/components/knowledge/Tree.tsx`
  - `crates/desktop/ui/src/components/knowledge/Document.tsx`
  - `crates/desktop/ui/src/components/knowledge/Editor.tsx`
  - `crates/desktop/ui/src/components/knowledge/History.tsx`
  - `crates/desktop/ui/src/components/knowledge/Backlinks.tsx`
  - `crates/desktop/ui/src/components/knowledge/NewDocDialog.tsx`
  - `crates/desktop/ui/src/components/knowledge/SearchBox.tsx`
  - `crates/desktop/ui/src/components/knowledge/Frontmatter.tsx`
  - `crates/desktop/ui/src/components/knowledge/Status.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/knowledge/{mod,explorer,tree,document,editor,history,backlinks,new_doc_dialog,search_box,frontmatter,status}.rs`
- **Seams coded to**:
  - `KnowledgeState` in `src/viewers/knowledge/mod.rs` (called by `library/mod.rs` for `LibraryRoute::Knowledge`).
  - Reuses `rune_kit::Tree`, `rune_kit::Markdown`, `rune_kit::CodeEditor`, `rune_kit::diff::DiffView`.
- **RPCs & Events**:
  - Methods: `KnowledgeList`, `KnowledgeGet`, `KnowledgePut`, `KnowledgeDelete`, `KnowledgeSearch`, `KnowledgeHistory`, `KnowledgeRestore`, `KnowledgeStats`, `KnowledgeShare`.
  - Types: `Concept`, `Hit`, `Revision`, `History`, `KnowledgeSync`.
  - Events: `Event::KnowledgeChanged`.
- **States to handle**:
  - Left pane (`260px`): `SearchBox` (debounced via `WakeKey::KNOWLEDGE_SEARCH` 200 ms, shows `Hit` snippets when query non-empty), `+ New` button (`NewDocDialog` modal with path + title + template), directory `Tree` with collapsible folders and active doc highlight, bottom `Status` bar (doc count, sync status).
  - Right pane: Empty selection state; Document view (`OriginBack`, breadcrumb path, `Edit`, `History`, `Share`, `Delete` actions, parsed YAML `Frontmatter` badges/tags, `rune_kit::Markdown` body with clickable `[[wiki]]` links, collapsible `Backlinks` section); Edit mode (`rune_kit::CodeEditor` with `Save` / `Cancel` / dirty indicator / `⌘S`); `History` slide-over drawer (revision timeline, `DiffView` against current, `Restore` button).
- **Tricky details**: Handle deep paths like `/knowledge/architecture/sync.md` via `LibraryRoute::Knowledge { path: Some(...) }` and auto-expand ancestor folders in `expanded_dirs`.

---

## LANE: viewer-notebooks

- **React files ported**:
  - `crates/desktop/ui/src/routes/notebooks.tsx`
  - `crates/desktop/ui/src/routes/notebooks.$id.tsx`
  - `crates/desktop/ui/src/routes/notebooks.$id.asks.$askId.tsx`
  - `crates/desktop/ui/src/components/notebooks/NotebooksList.tsx`
  - `crates/desktop/ui/src/components/notebooks/NotebookPage.tsx`
  - `crates/desktop/ui/src/components/notebooks/NotesColumn.tsx`
  - `crates/desktop/ui/src/components/notebooks/ChatColumn.tsx`
  - `crates/desktop/ui/src/components/notebooks/OverviewsSection.tsx`
  - `crates/desktop/ui/src/components/notebooks/AskDialog.tsx`
  - `crates/desktop/ui/src/components/notebooks/AskView.tsx`
  - `crates/desktop/ui/src/components/notebooks/NotePane.tsx`
  - `crates/desktop/ui/src/components/notebooks/NotebookGuest.tsx`
  - `crates/desktop/ui/src/components/notebooks/HeaderActions.tsx`
  - `crates/desktop/ui/src/components/notebooks/store.ts`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/notebooks/{mod,notebooks_list,notebook_page,notes_column,chat_column,overviews_section,ask_dialog,ask_view,note_pane,notebook_guest,header_actions,store}.rs`
- **Seams coded to**:
  - `NotebooksState` in `src/viewers/notebooks/mod.rs`.
  - Calls `crate::viewers::sources::sources_column::view` (lane `viewer-sources`) for the left column and `crate::viewers::editor::document_page::view` (lane `viewer-editor-core`) for `NotePane`.
- **RPCs & Events**:
  - Methods: `NotebookList`, `NotebookCreate`, `NotebookGet`, `NotebookDelete`, `NotebookAdd`, `NotebookRemove`, `NotebookAsk`, `NotebookAskList`, `NotebookAskGet`, `NotebookOverviews`, `NotebookOverviewRun`, `NotebookContextEstimate`, `NotebookContextSet`, `NbSearch`.
  - Types: `Notebook`, `NotebookDetail`, `NotebookItem`, `NotebookAsk`.
  - Events: `Event::DocumentChanged`, `Event::SourceEvent`.
- **States to handle**:
  - `/notebooks`: card/list grid of notebooks (title, source/note counts, updated time, `+ New notebook`, delete with confirm).
  - `/notebooks/:id`: header (`OriginBack`, editable title, `HeaderActions`: Ask button, Context budget pill, Export, Delete), 3-column desktop split:
    1. Left `SourcesColumn` (`280px`, delegated to `viewer-sources`).
    2. Center (`flex-1`): toggle between `NotesColumn` + `OverviewsSection` (generate/run AI overviews, click note to open) and focused `NotePane` (inline Yjs editor with Back-to-notes button).
    3. Right `ChatColumn` (`360px`): notebook-scoped Q&A / asks list, inline composer, context source checkboxes, `AskDialog` modal.
  - `/notebooks/:id/asks/:askId` (`AskView`): full-page view of an ask response with citations to notebook sources and follow-up action.
- **Tricky details**: Always apply `.flex_1().min_w_0().min_h_0()` to all three columns so long source lists, notes, and chats scroll independently without clipping.

---

## LANE: viewer-sources

- **React files ported**:
  - `crates/desktop/ui/src/routes/sources.$id.tsx`
  - `crates/desktop/ui/src/components/sources/SourcesColumn.tsx`
  - `crates/desktop/ui/src/components/sources/SourceCard.tsx`
  - `crates/desktop/ui/src/components/sources/SourcePage.tsx`
  - `crates/desktop/ui/src/components/sources/AddSourceMenu.tsx`
  - `crates/desktop/ui/src/components/sources/origin.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/sources/{mod,sources_column,source_card,source_page,add_source_menu,origin}.rs`
- **Seams coded to**:
  - `SourcesState` in `src/viewers/sources/mod.rs`; `sources_column::view` called by `viewer-notebooks`, `source_page::view` called by `library/mod.rs` (`LibraryRoute::SourceDetail`).
- **RPCs & Events**:
  - Methods: `SourceList`, `SourceGet`, `SourceAdd`, `SourceRefresh`, `SourceDelete`.
  - Types: `RpcComposeSource`, `SharedSource`, `SourceAddArgs`, `SourceOrigin`, `SourceStatus`.
  - Events: `Event::SourceEvent`.
- **States to handle**:
  - **SourcesColumn**: header (`Sources`, count badge, `+ Add` opening `AddSourceMenu`), list of `SourceCard`s (include-in-context checkbox, kind icon, title, `origin` domain/path pill, status dot `Ready`/`Indexing`/`Error`, hover-revealed Refresh & Remove buttons), empty drop-prompt state.
  - **AddSourceMenu**: popover/modal supporting Add URL, Paste Text (title + body), Pick existing Note/Artifact/WebArchive, or Pick local file.
  - **SourcePage (`/sources/:id`)**: standalone reader with `OriginBack`, source metadata bar (origin URL/file, word/token count, last refreshed, `Refresh now`, `Delete`), extracted content rendered via `rune_kit::Markdown`.
- **Tricky details**: Use `.items_start()` on `SourceCard` rows so multi-line titles align cleanly with the leading checkbox and icon.

---

## LANE: viewer-terminals

- **React files ported**:
  - `crates/desktop/ui/src/routes/terminals.tsx`
  - `crates/desktop/ui/src/routes/terminals.$id.tsx`
  - `crates/desktop/ui/src/routes/terminal-history.$id.tsx`
  - `crates/desktop/ui/src/components/terminals/TerminalsList.tsx`
  - `crates/desktop/ui/src/components/terminals/TerminalHistoryViewer.tsx`
  - `crates/desktop/ui/src/components/terminals/NodeTerminal.tsx`
  - `crates/desktop/ui/src/components/terminals/TerminalComposer.tsx`
  - `crates/desktop/ui/src/components/terminals/composerModel.ts`
  - `crates/desktop/ui/src/components/terminals/format.ts`
  - `crates/desktop/ui/src/components/terminals/store.ts`
- **Owned files (`rune-ui/`)**:
  - `src/viewers/terminals/{mod,terminals_list,terminal_history_viewer,node_terminal,terminal_composer,composer_model,format,store}.rs`
- **Seams coded to**:
  - `TerminalsState` in `src/viewers/terminals/mod.rs` (called by `library/mod.rs` and `panes/tiles/kinds/terminals.rs`).
  - **MUST REUSE** existing `crate::term` (`ghostty-term`) for live PTY views (`node_terminal.rs`) and `rune_kit::ansi_log` for historical ANSI transcripts (`terminal_history_viewer.rs`).
- **RPCs & Events**:
  - Methods: `TerminalsList`, `TerminalOpen`, `TerminalClose`, `TerminalInput`, `TerminalResize`, `TerminalRead`, `TerminalHistoryList`, `TerminalHistoryGet`, `TerminalHistoryRead`, `TerminalHistoryEvents`, `TerminalHistorySearch`, `TerminalHistoryDelete`, `NodeShell`.
  - Types: `TerminalInfo`, `TerminalRecord`, `TerminalCommand`, `TerminalEvent`, `TerminalReadPage`, `TerminalHistoryEventsResp`.
  - Events: `Event::TerminalWake`, `Event::PtyViewOpened`.
- **States to handle**:
  - `/terminals`: Tabs or sections for `Live Terminals` (status dot, cwd, shell, command, Open / Close) and `Terminal History` (duration, exit code badge, command count, Open / Delete), plus `+ New terminal` button.
  - `/terminals/:id` (`NodeTerminal`): live `crate::term` PTY view + header (cwd, node badge if cloud node, kill/restart/clear) + optional bottom `TerminalComposer` (multiline command composer with `composer_model.rs` history `↑`/`↓` and `Enter` send).
  - `/terminal-history/:id` (`TerminalHistoryViewer`): header (`OriginBack`, title, cwd, duration, exit code, search box, Export transcript), 3 tabs: `Transcript` (`rune_kit::ansi_log`), `Commands` (selectable `TerminalCommand` timeline with exit codes & jump-to-offset), `Events` (raw `TerminalEvent` log).
- **Tricky details**: Only arm `WakeKey::TERMINAL_POLL` when a live terminal view is mounted and actively waiting for status refresh; do not poll idle history views.

---

## LANE: viewer-meetings

- **React files ported**:
  - `crates/desktop/ui/src/routes/meetings.tsx`
  - `crates/desktop/ui/src/routes/meetings.new.tsx`
  - `crates/desktop/ui/src/routes/meetings.$id.tsx`
  - `crates/desktop/ui/src/routes/briefs.tsx`
  - `crates/desktop/ui/src/components/meetings/*` (MeetingList, ControlCenter, Review, StartForm, BriefColumn, DetectionBanner, EnrollDialog, EventSwitcher, Actions, Bar, SegmentMenu, ProjectChip, store)
  - `crates/desktop/ui/src/components/briefs/*` (BriefSearch, BriefCard, BriefEditor)
- **Owned files (`rune-ui/`)**:
  - `src/viewers/meetings/{mod,meeting_list,control_center,review,start_form,brief_column,detection_banner,enroll_dialog,event_switcher,actions,bar,segment_menu,project_chip,brief_search,brief_card,brief_editor,store}.rs`
- **Seams coded to**:
  - `MeetingsState` in `src/viewers/meetings/mod.rs` (called by `library/mod.rs` for `Meetings`, `MeetingNew`, `MeetingDetail`, `Briefs`).
- **RPCs & Events**:
  - Methods: `MeetingList`, `MeetingGet`, `MeetingStart`, `MeetingStop`, `MeetingPause`, `MeetingResume`, `MeetingDelete`, `MeetingSearch`, `MeetingSpeakers`, `MeetingSuggestSpeakers`, `MeetingEnrollSpeaker`, `MeetingRenameSpeaker`, `MeetingSetProject`, `BriefList`, `BriefPut`, `BriefDelete`, `BriefSearch`.
  - Types: `MeetingSummary`, `MeetingManifest`, `MeetingTranscript`, `MeetingStatus`, `SpeakerLabel`, `Segment`, `Brief`, `Detection`, `MeetingCalEvent`.
  - Events: `Event::MeetingEvent`, `Event::BriefEvent`.
- **States to handle**:
  - `/meetings`: `DetectionBanner` (when an active call app is detected, quick `Record` CTA), `+ New meeting`, searchable list of past/active meetings (status pill, duration, attendee/speaker count, `ProjectChip`, hover delete).
  - `/meetings/new` (`StartForm`): meeting title input, `ProjectChip` picker, `EventSwitcher` (upcoming calendar events), audio source / mic toggle, `Start Recording` button.
  - `/meetings/:id`:
    - While recording/paused (`ControlCenter` + `Bar`): live elapsed timer (`WakeKey::MEETING_TICK` 1 s, armed ONLY while recording), audio level bar, Pause/Resume/Stop/Mic mute buttons, live streaming transcript segments + right `BriefColumn`.
    - Completed (`Review`): speaker filter pills, search within transcript, virtualized transcript segments (speaker badge, timestamp, text, `SegmentMenu` to assign speaker / open `EnrollDialog` / copy / send to chat), right `BriefColumn` + `BriefEditor` + `Actions` (export markdown, send to chat, delete).
  - `/briefs`: `BriefSearch` bar + grid/list of `BriefCard`s + inline `BriefEditor` drawer.
- **Tricky details**: Stop `WakeKey::MEETING_TICK` immediately when recording stops or pauses. Use `.items_start()` on transcript segment rows so speaker avatar/timestamp pins to line 1.

---

## LANE: whiteboard-model

- **React files ported**:
  - `crates/desktop/ui/src/components/whiteboard/canvas/model.ts`
  - `crates/desktop/ui/src/components/whiteboard/canvas/ops.ts`
  - `crates/desktop/ui/src/components/whiteboard/canvas/store.ts`
  - `crates/desktop/ui/src/components/whiteboard/canvas/binding.ts`
  - `crates/desktop/ui/src/components/whiteboard/canvas/geom.ts`
  - `crates/desktop/ui/src/components/whiteboard/canvas/fit.ts`
  - `crates/desktop/ui/src/components/whiteboard/canvas/lod.ts`
  - `crates/desktop/ui/src/components/whiteboard/canvas/undo.ts`
  - `crates/desktop/ui/src/components/whiteboard/canvas/wire.ts`
- **Owned files (`rune-ui/`)**:
  - `src/whiteboard/{model,ops,store,binding,geom,fit,lod,undo,wire}.rs`
- **Seams coded to**:
  - `src/whiteboard/mod.rs` (`WhiteboardState`, `OpenBoardState`, re-exported `Board`, `Card`, `CardKind`, `CardState`, `Frame`, `FrameColour`, `InkColour`, `InkStroke`, `InkTool`, `Link`, `Port`, `Viewport`, `UndoHistory`).
  - Uses `crate::doc_sync` (`yrs::Map`s: `meta`, `cards`, `links`, `frames`, `ink`, `marks`, `aliases`, `WB_SCHEMA = 1`).
- **RPCs & Events**:
  - Methods: `DocList` (`kind == "whiteboard"`), `WhiteboardCreate`, `DocDelete`, `DocRename`, `WbBlobPut`, `WbBlobGet`, `WhiteboardUndoTurn`, `WhiteboardSessions`.
  - Types: `DocSummary`, `WhiteboardSession`, `WbBlob`, `WbBlobData`, `WbUndoResult`, `WbTurnInfo`.
  - Events: `Event::DocumentChanged`, `Event::ArtifactWhiteboardViewOpened`, `Event::RpcStream`.
- **States to handle**:
  - Full Yjs <-> `Board` bidirectional binding (`binding.rs`): read all 7 maps into `Board` on `doc_session.revision` change; apply atomic `ops.rs` mutations (`add_card`, `move_cards`, `resize_card`, `update_card`, `delete_selection`, `add_frame`, `resize_frame`, `add_link`, `delete_link`, `add_ink_stroke`, `erase_ink_strokes`, `bring_to_front`, `send_to_back`, `duplicate_selection`) with local undo/redo stack (`undo.rs`, max 100 steps).
  - Geometry (`geom.rs`): world <-> screen transforms, hit-testing cards/frames/links/ports/resize handles, bounding box union, smart port auto-routing, snap-to-grid/alignment guides.
  - `fit.rs`: fit-all, fit-selection, zoom-to-100%, animated viewport lerp targets.
  - `lod.rs`: `LodLevel::{Full, Compact, Schematic}` thresholds (`>= 0.55`, `0.25..0.55`, `< 0.25`).
- **Tricky details**: Match exact Yjs map keys and JSON field names from `whiteboard/canvas/model.ts` (`WB_SCHEMA = 1`) so boards authored in Tauri/React open identically in Rune and vice versa!

---

## LANE: whiteboard-canvas

- **React files ported**:
  - `crates/desktop/ui/src/components/whiteboard/canvas/Canvas.tsx`
  - `crates/desktop/ui/src/components/whiteboard/canvas/CardNode.tsx`
  - `crates/desktop/ui/src/components/whiteboard/canvas/FrameNode.tsx`
  - `crates/desktop/ui/src/components/whiteboard/canvas/LinkEdge.tsx`
  - `crates/desktop/ui/src/components/whiteboard/canvas/Overlays.tsx`
  - `crates/desktop/ui/src/components/whiteboard/canvas/input.ts`
  - `crates/desktop/ui/src/components/whiteboard/canvas/lasso.ts`
- **Owned files (`rune-ui/`)**:
  - `src/whiteboard/{canvas,card_node,frame_node,link_edge,overlays,input,lasso}.rs`
- **Seams coded to**:
  - `src/whiteboard/mod.rs`, `whiteboard-model` (`model`, `ops`, `geom`, `lod`, `fit`), `whiteboard-cards` (`cards::view_card_body`), `whiteboard-ink-send` (`ink_layer::view`).
  - Uses `rune_kit::zoom_pan`, `rune_kit::node_graph` helpers, and `rune::Canvas`.
- **RPCs & Events**: Indirect via `whiteboard-model::ops` -> `doc_sync`.
- **States to handle**:
  - Infinite dot-grid canvas (`Canvas` layer) with smooth trackpad pinch-zoom, wheel pan, Space+drag pan, zoom around cursor (`0.08..=4.0`).
  - Layered z-order: (1) dot grid, (2) `FrameNode`s (coloured translucent fill + border from `t.wb_*` tokens, editable title pill, drag moves contained cards), (3) `LinkEdge` Bezier curves with arrowheads, optional midpoint label, hover/select highlight, and live port-to-cursor rubberband line while linking, (4) `CardNode`s (selection outline, 8 resize handles, 4 port dots on hover, double-click inline edit, shimmer pulse when agent-edited via `WakeKey::WHITEBOARD_SHIMMER`), (5) `ink_layer::view`, (6) `Overlays` (marquee selection box, freehand `lasso` polygon, alignment snap guides, remote peer cursors from `doc_sync::PeerPresence`).
  - Full keyboard & pointer controller (`input.rs`): `V` Select, `H` Hand, `P` Pen, `M` Highlighter, `E` Eraser, `L` Lasso, `Delete`/`Backspace` delete selection, `⌘Z`/`⌘⇧Z` undo/redo, `⌘D` duplicate, `⌘A` select all, `⌘0`/`⌘1` fit/100%, arrow nudge (`Shift+Arrow` 10px).
- **Tricky details**:
  - **CRITICAL FPS RULE**: During pan, zoom, card drag, resize, link drag, or marquee/lasso drag, update transient visual offset via `Tx::live_only()` (`LiveValue` / `Canvas`) — NEVER mutate `yrs::Doc` or rebuild the full card tree on every `pointer_move`. Commit once on `pointer_up`!
  - Cull off-screen cards/frames/links outside the expanded viewport rect so large 200+ card boards stay 60+ fps.

---

## LANE: whiteboard-cards

- **React files ported**:
  - `crates/desktop/ui/src/components/whiteboard/cards/bodies.tsx`
  - `crates/desktop/ui/src/components/whiteboard/cards/PageCard.tsx`
  - `crates/desktop/ui/src/components/whiteboard/cards/TaskCard.tsx`
  - `crates/desktop/ui/src/components/whiteboard/cards/ViewCard.tsx`
  - `crates/desktop/ui/src/components/whiteboard/cards/WebCard.tsx`
  - `crates/desktop/ui/src/components/whiteboard/cards/webLive.ts`
- **Owned files (`rune-ui/`)**:
  - `src/whiteboard/cards/{mod,bodies,page_card,task_card,view_card,web_card,web_live}.rs`
- **Seams coded to**:
  - Called by `whiteboard-canvas` (`card_node.rs`) via `cards::view_card_body(s, cx, doc_id, card, lod) -> El`.
  - Uses theme tokens `t.wb_sticky_bg`, `t.wb_sticky_border`, `t.wb_sticky_fg`, `t.wb_{blue,green,amber,red,violet}` and existing `rune_kit::Markdown`, `crate::web::WebSurface`, `crate::viewers`, `crate::snapshot`.
- **RPCs & Events**: `WbBlobGet` (for image cards), `DocOpen` (when `PageCard` previews a linked note), `WebView*` / `crate::web` for live `WebCard`.
- **States to handle**:
  - Every `CardKind` across all 3 `LodLevel`s (`Full`, `Compact`, `Schematic`):
    - **Sticky / Note text card**: warm sticky palette (`t.wb_sticky_*`), markdown preview when unfocused, live `TextArea` when `editing_card == Some(id)`.
    - **Image / Media card**: thumbnail/full image decoded from `WbBlobGet` or URL + caption.
    - **PageCard**: linked Note/Board preview card with title header, excerpt markdown body, "Open note" button (opens in split pane).
    - **TaskCard**: linked task/session card with status pill, priority, assignee/agent, click to open session/task.
    - **ViewCard**: embedded preview of a library viewer (artifact, diagram, deck, knowledge) with "Open in pane" button.
    - **WebCard**: URL bar + static screenshot/preview by default, plus "Go live" toggle (`web_live.rs`) mounting a `crate::web::WebSurface` strictly for the active live card (auto-demoting to snapshot when zoomed out below `LodLevel::Full` or unfocused so multiple live webviews never thrash).
    - **Shape / Text label card**: minimal frameless typography / geometric box.
- **Tricky details**: At `LodLevel::Schematic`, render ultra-cheap colour block + single truncated title line (zero `Markdown`, zero `WebSurface`) so zoomed-out overviews render in < 1 ms.

---

## LANE: whiteboard-ink-send

- **React files ported**:
  - `crates/desktop/ui/src/components/whiteboard/ink/ink.ts`
  - `crates/desktop/ui/src/components/whiteboard/ink/InkLayer.tsx`
  - `crates/desktop/ui/src/components/whiteboard/ink/pack.ts`
  - `crates/desktop/ui/src/components/whiteboard/ink/stroke.ts`
  - `crates/desktop/ui/src/components/whiteboard/ink/pencilGestures.ts`
  - `crates/desktop/ui/src/components/whiteboard/send/send.ts`
  - `crates/desktop/ui/src/components/whiteboard/send/budget.ts`
- **Owned files (`rune-ui/`)**:
  - `src/whiteboard/{ink,ink_layer,ink_pack,ink_stroke,pencil_gestures,send,send_budget}.rs`
- **Seams coded to**:
  - `src/whiteboard/mod.rs`, `whiteboard-model` (`ops`, `geom`), called by `whiteboard-canvas` (`ink_layer::view`) and `whiteboard-chrome` (`send::*`).
- **RPCs & Events**:
  - Methods: `WhiteboardSendContext`, `WbBlobPut` (canvas snapshot attachment), `WhiteboardSessions`.
  - Types: `WhiteboardSession`, `WbTurnInfo`, `WbSkipped`.
- **States to handle**:
  - **Ink Engine (`ink`, `ink_stroke`, `ink_pack`, `ink_layer`)**: Pen (opaque, pressure/velocity-tapered variable width), Highlighter (0.35 alpha wide flat stroke), Eraser (stroke intersection hit-test with erase preview). Smooth Catmull-Rom / quadratic Bezier path generation on `rune::Canvas`; delta-quantized binary/base64 packing (`ink_pack.rs`) matching React's Yjs `ink` format; idle commit timer (`WakeKey::WHITEBOARD_INK_IDLE`, 1500 ms).
  - **Pencil Gestures (`pencil_gestures.rs`)**: Circle-around-cards gesture (selects enclosed cards), scratch-out zig-zag gesture (deletes touched stroke/card), straight-line hold-to-snap.
  - **Send-to-Chat (`send.rs`, `send_budget.rs`)**: Compute selection payload (text excerpts from selected cards/frames + rendered PNG region crop + ink annotations), token & byte budget gauge (`send_budget.rs`, warning/over-budget state with skipped items list `WbSkipped`), dispatch via `WhiteboardSendContext` to target session or create new session.
- **Tricky details**: Keep live stroke points in a transient buffer painted directly in `Canvas` via `Tx::live_only()`; never re-pack or write to Yjs mid-stroke.

---

## LANE: whiteboard-chrome

- **React files ported**:
  - `crates/desktop/ui/src/routes/whiteboards.tsx`
  - `crates/desktop/ui/src/routes/whiteboards.$id.tsx`
  - `crates/desktop/ui/src/components/whiteboard/WhiteboardView.tsx`
  - `crates/desktop/ui/src/components/whiteboard/WhiteboardsList.tsx`
  - `crates/desktop/ui/src/components/whiteboard/Cluster.tsx`
  - `crates/desktop/ui/src/components/whiteboard/OutlineView.tsx`
  - `crates/desktop/ui/src/components/whiteboard/CardSheet.tsx`
  - `crates/desktop/ui/src/components/whiteboard/Composer.tsx`
  - `crates/desktop/ui/src/components/whiteboard/TasksPicker.tsx`
  - `crates/desktop/ui/src/components/whiteboard/ViewPicker.tsx`
  - `crates/desktop/ui/src/components/whiteboard/AddToWhiteboard.tsx`
  - `crates/desktop/ui/src/components/whiteboard/Bubble.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/whiteboard/{whiteboard_view,whiteboards_list,cluster,outline_view,card_sheet,composer,tasks_picker,view_picker,add_to_whiteboard,bubble}.rs`
- **Seams coded to**:
  - `src/whiteboard/mod.rs`, `whiteboard-canvas` (`canvas::view`), `whiteboard-ink-send` (`send::*`), `whiteboard-model` (`ops`, `fit`, `store`).
- **RPCs & Events**: `WhiteboardCreate`, `DocRename`, `DocDelete`, `WhiteboardSessions`, `WhiteboardSendContext`.
- **States to handle**:
  - `/whiteboards` (`WhiteboardsList`): card/row list of whiteboards, `+ New whiteboard`, search, rename, delete, open/split/popout.
  - `/whiteboards/:id` (`WhiteboardView`):
    - Top floating header pills: `OriginBack`, editable board title, sync dot, peer presence avatars, `Outline` drawer toggle, `Fit` / Zoom % pill (`-`, `100%`, `+`, `Fit all`), `Share`/`Export` menu.
    - Bottom floating tool dock: `Select`, `Hand`, `Pen` (+ colour/width popover), `Highlighter`, `Eraser`, `Lasso`, divider, `+ Sticky`, `+ Frame`, `+ Page`, `+ Task` (`TasksPicker`), `+ View` (`ViewPicker`), `+ Web`, divider, `Undo`/`Redo`.
    - Contextual selection `Bubble` floating above selected card(s): colour swatches, `Cluster` auto-layout (`cluster.rs`), `Frame selection`, `Inspect` (`CardSheet` right inspector drawer), `Duplicate`, `Delete`.
    - Floating `Composer` bar (`composer.rs`): target session picker (`WhiteboardSession` list or "New chat"), prompt input, selection count + `send_budget` bar, `Send to agent` button.
    - `OutlineView` side drawer: hierarchical list of Frames & Cards; click focuses & pans viewport to item.
    - `AddToWhiteboard` reusable modal dialog (pick an existing whiteboard or create new to drop an artifact/note/view onto).
- **Tricky details**: Ensure floating overlays (header pills, tool dock, selection bubble, composer) swallow pointer events so clicking toolbar buttons never starts a canvas marquee or ink stroke underneath.

---

## LANE: deck-runtime

- **React files ported**:
  - `crates/desktop/ui/src/components/deck/types.ts`
  - `crates/desktop/ui/src/components/deck/store.ts`
  - `crates/desktop/ui/src/components/deck/rpc.ts`
  - `crates/desktop/ui/src/components/deck/bind.ts`
  - `crates/desktop/ui/src/components/deck/format.ts`
  - `crates/desktop/ui/src/components/deck/frontpage/rpc.ts`
  - `crates/desktop/ui/src/components/deck/frontpage/ask.ts`
  - `crates/desktop/ui/src/components/deck/frontpage/opml.ts`
  - `crates/desktop/ui/src/components/deck/renderClient.ts`
- **Owned files (`rune-ui/`)**:
  - `src/deck/{types,store,rpc,bind,format,frontpage_rpc,frontpage_ask,frontpage_opml,render_client}.rs`
- **Seams coded to**:
  - `src/deck/mod.rs` (`DeckState`, `DeckLiveEntry`, `store::*`, `frontpage_rpc::ensure_loaded`, `render_client::*`).
- **RPCs & Events**:
  - Methods: `DeckList`, `DeckCreate`, `DeckGet`, `DeckMoveHome`, `DeckSectionAdd`, `DeckSectionPatch`, `DeckSectionMove`, `DeckSectionArchive`, `DeckSectionDelete`, `DeckSectionHistory`, `DeckArchivedPurge`, `DeckFocus`, `DeckInteract`, `DeckRuntimeControl`, `DeckScheduleSet`, `DeckSubscribe`, `DeckUnsubscribe`, `DeckScriptRead`, `DeckScriptCheck`, `DeckScriptPropose`, `DeckScriptApprove`, `DeckScriptReject`, `DeckPinSet`, `DeckTrustSet`, `DeckSnapshots`, `DeckSnapshotGet`, `AnswerDeckRender`, `FrontpageGet`, `FrontpageSearch`.
  - Types: `DeckSummary`, `DeckDetail`, `DeckSection`, `DeckRuntimeStatus`, `DecksRuntimeState`, `DeckPin`, `DeckRenderRequested`, `DeckRenderAnswer`, `FrontpageGetResult`, `FrontpageSearchResult`, `FpStoryItem`, `FpFeedInfo`, `ScriptCheckResult`, `InteractResponse`, `SectionBindReport`, `BindStatus`.
  - Events: `Event::DecksChanged`, `Event::DecksRenderRequested`, `Event::DecksRenderResolved`, `Event::RpcStream`.
- **States to handle**:
  - Live deck store: caches `DeckSummary` list + per-id `DeckLiveEntry` (detail, live frames, section status, script revision & check results, pending approvals, archived sections).
  - Bind freshness computation (`bind.rs`) & formatting (`format.rs`) for `BindBadge`.
  - Headless/agent render responder (`render_client.rs`): handles `Event::DeckRenderRequested`, coordinates with `html_snapshot.rs` (lane `deck-sections`) to capture rendered HTML/Surface sections with timeout guard (`WakeKey::DECK_SNAP_TIMEOUT`) and replies via `DeckRenderAnswer`.
  - Frontpage RPC store (`frontpage_rpc.rs`), ask flow (`frontpage_ask.rs`), and OPML import/export (`frontpage_opml.rs`).
- **Tricky details**: Arm `WakeKey::DECK_REFRESH` ONLY for open decks with an active refresh interval; cancel immediately when deck closes.

---

## LANE: deck-sections

- **React files ported**:
  - `crates/desktop/ui/src/components/deck/SurfaceSection.tsx`
  - `crates/desktop/ui/src/components/deck/HtmlSection.tsx`
  - `crates/desktop/ui/src/components/deck/htmlBridge.ts`
  - `crates/desktop/ui/src/components/deck/htmlSnapshot.ts`
  - `crates/desktop/ui/src/components/deck/OpenUISection.tsx`
  - `crates/desktop/ui/src/components/deck/openuiLibrary.ts`
  - `crates/desktop/ui/src/components/deck/OpenUIProvider.tsx`
  - `crates/desktop/ui/src/components/deck/DeckMarkdown.tsx`
  - `crates/desktop/ui/src/components/deck/CardBody.tsx`
  - `crates/desktop/ui/src/components/deck/AppHost.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/deck/{surface_section,html_section,html_bridge,html_snapshot,openui_section,openui_library,openui_provider,deck_markdown,card_body,app_host}.rs`
- **Seams coded to**:
  - `src/deck/mod.rs` and `deck-runtime` (`rpc`, `types`, `render_client`); called by `deck-view` (`deck_view.rs`) via `card_body::view_section`.
  - **MUST REUSE** `crate::session::surface::{parse, catalog, registry, openui}`, `rune_kit::Markdown`, and `crate::web` (`WebSurface` / `postMessage` JS bridge).
- **RPCs & Events**: `DeckInteract`, `DeckRenderAnswer` (via `deck-runtime`).
- **States to handle**:
  - **CardBody**: Section card chrome (title, subtitle, `BindBadge` freshness pill, section actions: Refresh, Focus, Move up/down, History, Archive, Delete, drag handle via `rune_kit::sortable`) + body dispatch across all `SectionKind`s:
    - `SurfaceSection`: renders `json-render` spec via `crate::session::surface::registry` with action callbacks routed to `DeckInteract`.
    - `OpenUISection` / `OpenUIProvider` / `openui_library`: renders OpenUI spec via `crate::session::surface::openui` with deck-specific data bindings and interactive form/button dispatch.
    - `DeckMarkdown`: renders Markdown with deck citation/action link handling via `rune_kit::Markdown`.
    - `HtmlSection` + `html_bridge` + `html_snapshot` + `AppHost`: mounts `crate::web::WebSurface` sandboxed with CSP/offline trust state, injects bridge script forwarding `window.theuth.interact(...)` -> `DeckInteract`, and responds to `html_snapshot` requests for `DeckRenderRequested`.
  - Loading skeleton, stale-data banner, error boundary with error stack/retry, and untrusted-script approval banner (`DeckTrustState`).
- **Tricky details**: Key each `HtmlSection` `WebSurface` by `(deck_id, section_id)` so reordering or patching other sections never reloads unrelated HTML webviews.

---

## LANE: deck-view

- **React files ported**:
  - `crates/desktop/ui/src/routes/decks.tsx`
  - `crates/desktop/ui/src/routes/decks.$id.tsx`
  - `crates/desktop/ui/src/routes/frontpage.tsx`
  - `crates/desktop/ui/src/components/deck/DeckView.tsx`
  - `crates/desktop/ui/src/components/deck/DecksList.tsx`
  - `crates/desktop/ui/src/components/deck/BindBadge.tsx`
  - `crates/desktop/ui/src/components/deck/IntervalPicker.tsx`
  - `crates/desktop/ui/src/components/deck/PinDialog.tsx`
  - `crates/desktop/ui/src/components/deck/frontpage/FrontpageSettings.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/deck/{deck_view,decks_list,bind_badge,interval_picker,pin_dialog,frontpage_settings}.rs`
- **Seams coded to**:
  - `src/deck/mod.rs`, `deck-runtime` (`store`, `rpc`, `bind`, `frontpage_rpc`, `frontpage_ask`, `frontpage_opml`), `deck-sections` (`card_body::view_section`).
- **RPCs & Events**: Calls `deck-runtime::rpc` helpers for create/rename/delete/pin/runtime-control/script-run/frontpage.
- **States to handle**:
  - `/decks` (`DecksList`): search, pinned section + all decks list (runtime status dot, section count, last updated, `+ New deck`, Pin/Unpin, Open/Split/Popout, Delete).
  - `/decks/:id` (`DeckView`):
    - Sticky header (`OriginBack`, editable title, `BindBadge`, `IntervalPicker` manual/1m/5m/15m/1h/daily, Run/Refresh now button, `PinDialog` toggle for sidebar pinning, Script drawer toggle with `rune_kit::CodeEditor` + Check + Run + Propose, Archived sections drawer with Restore & Purge, `+ Add Section` menu).
    - Multi-column responsive section grid rendering `card_body::view_section`, plus Focused single-section maximized mode (`DeckFocus`), empty-deck onboarding state, and runtime error banner.
  - `/frontpage` (`deck_view::view_frontpage` + `FrontpageSettings`): daily edition header, topic/feed filter bar, story cards with citations/badges/read-status, `FrontpageSearch`, inline Ask Frontpage input, and `FrontpageSettings` modal (feeds list, add/remove feed, refresh cadence, OPML import/export).
- **Tricky details**: `BindBadge` must clearly distinguish `Fresh` (green), `Stale` (amber), `Error` (red), `Running` (accent pulse), and `Manual` (muted) with hover tooltip showing last run timestamp & trigger.

---

## LANE: library-panes-wiring

- **React files ported**:
  - `crates/desktop/ui/src/components/panes/tiles/registry.ts` (Surface 4 tile registrations)
  - `crates/desktop/ui/src/components/panes/tiles/ViewTile.tsx`
  - `crates/desktop/ui/src/components/panes/tiles/NoteTile.tsx`
  - `crates/desktop/ui/src/components/panes/tiles/WhiteboardTile.tsx`
  - `crates/desktop/ui/src/components/panes/tiles/SkillTile.tsx`
  - `crates/desktop/ui/src/components/panes/tiles/TerminalsTile.tsx`
  - `crates/desktop/ui/src/components/panes/tiles/ArchiveTile.tsx`
- **Owned files (`rune-ui/`)**:
  - `src/panes/tiles/registry.rs`
  - `src/panes/tiles/kinds/view.rs`
  - `src/panes/tiles/kinds/note.rs`
  - `src/panes/tiles/kinds/whiteboard.rs`
  - `src/panes/tiles/kinds/skill.rs`
  - `src/panes/tiles/kinds/terminals.rs`
  - `src/panes/tiles/kinds/archive.rs`
- **Seams coded to**:
  - Existing `src/panes/mod.rs` (`TileKind`, `TileRecord`), `src/library/mod.rs` (`view_route`, `navigate_tile`, `tile_go_back`, `ViewTileHistory`), `src/viewers/*`, `src/whiteboard/mod.rs`, `src/deck/mod.rs`.
- **RPCs & Events**: None directly (delegates to each viewer's `ensure_loaded` / `view`).
- **States to handle**:
  - **`ViewTile` (`kinds/view.rs`)**: Reads active path from `s.library.view_tile_history.get(tile_id)` (falling back to `props["path"]`), renders optional compact tile back/forward bar when `history.len() > 1`, syncs tile title on in-tile navigation, delegates body to `crate::library::view_route(s, cx, &path, ViewHost::Tile { tile_id })`.
  - **`NoteTile` (`kinds/note.rs`)**: Calls `crate::viewers::notes::view_note` (or `board::view` if `kind == "board"`) with `ViewHost::Tile`.
  - **`WhiteboardTile` (`kinds/whiteboard.rs`)**: Calls `crate::whiteboard::view_board` with `ViewHost::Tile`.
  - **`SkillTile` (`kinds/skill.rs`)**: Calls `crate::library::skills::view` focused on `props["name"]` with `ViewHost::Tile`.
  - **`TerminalsTile` (`kinds/terminals.rs`)**: Calls `crate::viewers::terminals::view_live` / `view_history` / `view_list` with `ViewHost::Tile`.
  - **`ArchiveTile` (`kinds/archive.rs`)**: Calls `crate::viewers::webarchive::view` with `ViewHost::Tile`.
  - **`registry.rs`**: Wire `TileKind::Deck` to `crate::deck::view_deck` (or `decks_list` / `frontpage`) and ensure all 7 tile kinds have proper icon, default title, dedupe key, and popout URL mapping.
- **Tricky details**: Do NOT touch any other `kinds/*.rs` files (owned by earlier surfaces). Ensure `TileKind::View` cleans up its `view_tile_history` entry when closed or gracefully ignores stale entries.

---

## LANE: library-scenes

- **React files ported**: None (headless verification fixture suite for all 30 Surface 4 scenes).
- **Owned files (`rune-ui/`)**:
  - `src/library/scenes.rs`
- **Seams coded to**:
  - All 30 scene entrypoints registered in `src/scenes.rs`:
    `scene_library_home`, `scene_library_home_dark`, `scene_library_omnibox`, `scene_library_archive_grid`, `scene_library_tools`, `scene_library_tools_dark`, `scene_library_skills`, `scene_library_skills_dark`, `scene_viewer_secrets`, `scene_viewer_secrets_dark`, `scene_viewer_artifact`, `scene_viewer_artifact_dark`, `scene_viewer_webarchive`, `scene_viewer_webarchive_dark`, `scene_viewer_note`, `scene_viewer_note_dark`, `scene_viewer_board`, `scene_viewer_board_dark`, `scene_viewer_knowledge`, `scene_viewer_knowledge_dark`, `scene_viewer_notebook`, `scene_viewer_notebook_dark`, `scene_viewer_terminals`, `scene_viewer_terminals_dark`, `scene_viewer_meetings`, `scene_viewer_meetings_dark`, `scene_viewer_whiteboard`, `scene_viewer_whiteboard_dark`, `scene_viewer_deck`, `scene_viewer_deck_dark`.
- **RPCs & Events**: None (pure deterministic in-memory fixtures; must render cleanly with zero network/engine connection).
- **States to handle**:
  - Seed `s.conn = ConnState::Open`, realistic projects/sessions, and domain-specific fixture data for every scene:
    - `library-home` / `-dark`: 14 populated sources (NO secrets!), live counts on chips, grouped rows, one hover-preview row.
    - `library-omnibox`: active `type:note` + `project:theuth` + `updated:7d` chips + open suggestion dropdown.
    - `library-archive-grid`: 6 archived pages in thumbnail grid.
    - `library-tools` / `-dark`: 3 MCP servers (1 connected expanded with tools + `AlwaysAskSelect`, 1 connecting, 1 error) + Builtins + Categories.
    - `library-skills` / `-dark`: 5 skills + rendered Markdown `SKILL.md`.
    - `viewer-secrets` / `-dark`: unlocked 2-pane Vault with 4 local secrets, 1 external connection, selected secret showing masked fields + TOTP countdown bar + Send badge.
    - `viewer-artifact` / `-dark`, `viewer-webarchive` / `-dark`, `viewer-note` / `-dark` (seeded Yjs `XmlFragment` `"document-store"` with headings/checklist/code/callout + outline + find bar), `viewer-board` / `-dark` (TOC + anchors + tour bar + side pane), `viewer-knowledge` / `-dark` (tree + frontmatter + markdown + backlinks), `viewer-notebook` / `-dark` (3-col Sources | Note | Chat), `viewer-terminals` / `-dark` (live list + ANSI history), `viewer-meetings` / `-dark` (active review with speakers, transcript segments, brief column), `viewer-whiteboard` / `-dark` (seeded Yjs board with 2 frames, 5 cards across sticky/page/task/web kinds, 3 Bezier links, 2 ink strokes, toolbar, send bar), `viewer-deck` / `-dark` (4 sections: Surface, Markdown, OpenUI, HTML preview + `BindBadge` + header).
- **Tricky details**: Every scene must set `s.route = Route::View(...)` to the exact canonical path and satisfy `tools/overflow.py` with **0 text/container overflows** in both light and dark modes.
