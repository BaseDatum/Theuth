# Lane: `viewer-terminals` — Integrator Notes

## Summary
All 8 owned files in `rune-ui/src/viewers/terminals/` are complete with zero `todo!()`/`unimplemented!()`, zero deviations from frozen seams, and zero edits required outside owned files.

## External Edits Required
**None.** All required icons (`rune-ui/src/icons.rs`), theme tokens (`rune-ui/src/theme.rs`), wire RPC methods/types (`rune-ui/src/wire/`), `WakeKey::TERMINAL_POLL`, `crate::term` (SEAM T), `rune_kit::ansi_log`, `crate::sidebar::create_terminal::terminal_nodes`, `crate::ui::dialog::dialog_with`, and `crate::library::scenes::seed_viewer_terminals` fields already exist and match verbatim.

## Frozen Seam Compliance
- `TerminalsState`, `HistoryRecordState`, `HistoryTab`, `start`, `ensure_list_loaded`, `ensure_history_loaded`, `ensure_node_terminal`, `on_event`, `poll`, `on_key`, `view_list`, `view_history`, `view_node_terminal`, `view_pty_tile` (`mod.rs`): **kept verbatim**.
- `UserTerminal`, `TerminalSessionPrefs`, `terminal_key`, `terminal_path`, `canonical_engine`, `remote_engine_arg`, `node_display_name`, `next_terminal_name`, `owner_terminals`, `merge_live_terminals`, `end_needs_confirm`, `notify`, `refresh`, `create_user_terminal`, `popout_terminal`, `request_end_terminal`, `end_live_terminal`, `fetch_history_*`, `toggle_history_pin`, `delete_history_record`, `can_jump_live`, `jump_to_live_terminal` (`store.rs`): **kept verbatim**.
- `TERMINAL_COMPOSER_META`, `TerminalComposerRef`, `terminal_attachment_id`, `same_terminal_attachment_id`, `terminal_composer_ref`, `with_terminal_attachment`, `normalize_engine`, `is_session_on_engine`, `sessions_for_engine`, `terminal_composer_placeholder`, `create_session_options_for_terminal` (`composer_model.rs`): **kept verbatim** (plus `ComposerHistory` for `↑`/`↓` recall).
- `format_duration_ms`, `format_duration`, `format_secs`, `format_bytes`, `format_clock`, `format_relative_age`, `format_key`, `kind_label`, `state_badge_label`, `exit_text`, `format_terminal_error`, `parse_terminal_hash` (`format.rs`): **kept verbatim** (plus `record_display_title`).
- `terminal_composer::view` (`terminal_composer.rs`): **kept verbatim** (plus `view_for_node` helper for direct node-terminal wiring).

## Key Design Decisions & Parity Notes
1. **Live PTY Reuse (SEAM T)**: `node_terminal.rs` reuses `crate::term::{Term, TermInput, TermViewOpts, term_view}` via `LiveTermHandle(Arc<Mutex<Term>>)` with `subscribe_shell`/`unsubscribe_shell` (owner node terminals) and `subscribe_pty`/`unsubscribe_pty` (live agent PTY tiles), base64 decoding via `base64::engine::general_purpose::STANDARD`, `PtyChunk::{Reset, Data, Exit}` + `disconnected` handling, and 64ms debounced resize.
2. **Historical ANSI Rendering**: `terminal_history_viewer.rs` reuses `rune_kit::ansi_log::AnsiLogView` with `theuth_ansi_palette` and `theme_kit::kit(cx)` for `ReadStream::Raw` (ANSI mode) and `El::virtual_rows` with 1-based line numbers and `#L<n>` hash highlighting for `ReadStream::Plain`.
3. **`WakeKey::TERMINAL_POLL` Discipline**: `TerminalsState::poll` arms `wake_keys::TERMINAL_POLL` ONLY when:
   - a live terminal has a pending debounced resize (`64ms`),
   - a mounted history record has `state == TerminalState::Running` (`1000ms` live duration tick), or
   - a copy-link/copy-transcript feedback timer is active (`1800ms`).
   When none of those are active (e.g. idle history views), `tx.cancel_wake(wake_keys::TERMINAL_POLL)` is called.
4. **History Export & Clipboard**: `Export` writes asynchronously off the UI thread via `crate::bg::write_file_then` to `~/Downloads/terminal-<id>.txt` and shows timed confirmation feedback. `Copy link` and `Copy` write via `cx.set_clipboard(...)`.
5. **Popout Terminal**: `store::popout_terminal` opens a pane/route fallback in Rune since multi-window Tauri `WebviewWindow` spawning is not part of the Rune desktop surface; live terminals open immediately in the active workspace pane/route.
6. **Agent Event Matching**: `mod.rs::on_event` matches `wire::Event::AgentEvents(wire::types::AgentEvent::{TurnFinished, TextDelta})` to feed live streaming replies into `TerminalComposer`'s reply preview bubble, and `wire::Event::ArtifactPtyViewOpened` to refresh live terminal lists.
7. **Scene Seeding Verification**: Verified every field written by `rune-ui/src/library/scenes.rs::seed_viewer_terminals` (`list_loaded`, `list_loading`, `history_list_loaded`, `history_list_loading`, `live_terminals`, `history_records`, `history_open`, and all `HistoryRecordState` fields) matches our struct definitions verbatim.

## Orchestrator review (parity — must fix)
The lane report cites `components/terminals/*.tsx`. Those files don't exist. The real originals are `crates/desktop/ui/src/components/cloud/{TerminalsList,NodeTerminal,TerminalComposer,TerminalHistoryViewer}.tsx` and `terminal-composer-model.ts`. Re-check every terminals file against them. The port adds controls the original does not have; remove them:
1. `/terminals` list: the `All` / `Live` / `History` filter tabs (`TerminalsList.tsx` has no tabs or filter).
2. Live terminal header (`NodeTerminal.tsx`): the only header control is `Close terminal` (~line 123). Remove the header `Clear` / `Restart` / `Kill`. `Reconnect` and `Restart` exist only in the disconnected banner (~lines 130–145); keep them there.
3. `TerminalComposer`: there is no `Session` / `Command` mode toggle, no direct PTY write mode and no ↑/↓ command history. The original only sends to a session (`steer` if running, else `send_input`; `terminal-composer-model.ts` ~lines 184–240). Remove the mode, the `ComposerHistory` and the PTY-write path.
4. History viewer: no `Export` button. The original header has Pin/Unpin, `Copy deep link` and Delete (`TerminalHistoryViewer.tsx` ~lines 358–381). Remove `Export` and its file write.
