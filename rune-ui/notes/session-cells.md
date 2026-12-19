# Lane `session-cells` Notes

## Owned Files

- `rune-ui/src/session/cells/mod.rs`
- `rune-ui/src/session/cells/store.rs`
- `rune-ui/src/session/cells/cell_fence.rs`
- `rune-ui/src/session/cells/outputs.rs`
- `rune-ui/src/session/cells/kernel_strip.rs`
- `rune-ui/src/session/cells/runbook.rs`

## Crate Dependencies Needed

**None.** Zero extra crates are required beyond what `rune-ui/Cargo.toml` already includes (`rune`, `rune-kit`, `serde`, `serde_json`).

- SHA-256 (`digest`), Crockford Base32 ULID (`mint_id`), and Base64 (`base64_encode` / `base64_decode`) are implemented in pure Rust inside `rune-ui/src/session/cells/store.rs`.
- Raster image decoding (`image/png`, `image/jpeg`, `image/gif`, `image/webp`, `image/bmp`) and SVG rasterization (`image/svg+xml`) use Rune's built-in `rune::raster_rgba_contain`, `rune::svg_rgba_with_options`, `ImageLimits`, `SvgRasterOptions`, and `Pixels::from_rgba` rendered via `El::pixels_fit(..., SurfaceFit::Fit)`.

## Frozen Seams & Fixture Compatibility

All frozen signatures in `CONTRACT.md` and the skeleton files are preserved verbatim:

- `CellsState` keeps its frozen `pub runs: BTreeMap<String, CellRunState>`, `pub kernels: BTreeMap<String, String>`, and `pub confirm_line: Option<String>` fields, plus `Default`-initialized live store/UI fields (`scopes`, `run_outputs`, `output_files`, `interpreters`, `editors`, `editor_baselines`, `input_edits`, `edited_code`, `picked_run`, `stopped_at_ms`, `line_marks`, `line_gate_warning`, `active_ask`, `skip_line_confirm`, `advisory_confirm`, `disclosures`, `selected_tb_frame`, `copied_until_ms`, `asked_runs`, `reply_notes`, `runbook_error`, `cell_errors`, `promoting`, `interpreter_override`, `live_tick_sec`, `armed_kill_count`).
- `CellRunState` keeps all 6 frozen `pub` fields (`run_id`, `lang`, `status`, `ansi_output`, `outputs`, `duration_ms`).
- `cells::start`, `cells::on_event`, `cells::poll`, `cells::view_fence`, `cells::cell_fence::view`, `cells::outputs::view_result_card`, `cells::outputs::view_outputs`, `cells::kernel_strip::view`, and `cells::runbook::view` keep their exact frozen signatures.
- **Fixture fallback (`s3-scenes`)**: When live `ScopeSlice` RPC state has not been populated yet, `cell_fence::view`, `outputs::view_outputs`, `kernel_strip::view`, and `runbook::view` fall back cleanly to the frozen `s.session.cells.{runs, kernels, confirm_line}` fields so screenshot/fixture scenes render full cards, outputs, confirmation strips, kernel strips, and runbook bars without requiring a live daemon.

## Assumptions About Other Lanes

1. **`session-transcript` (`message_assistant.rs` / `transcript.rs` / `session/mod.rs`)**:
   - Calls `cells::view_fence(s, cx, key, lang, code, session_id)` for markdown code fences inside assistant messages, `cells::outputs::view_result_card(s, cx, ctx, entry)` for `EntryKind::CellResult` rows, `cells::runbook::view(s, cx, session_id)` (or `cells::runbook::view_for_steps`) for multi-cell runbooks, and `cells::kernel_strip::view(s, cx, key, lang, session_id)` when rendering a standalone kernel strip.
   - `session::start`, `session::on_event`, and `session::poll` already forward to `cells::start`, `cells::on_event`, and `cells::poll` in `rune-ui/src/session/mod.rs`.
2. **State & Theme & UI Primitives (Surfaces 1 & 2)**:
   - Uses `s.rpc.call::<M>` / `s.rpc.fire::<M>` for all 21 `Cell*` RPCs + `DocCreate`.
   - Uses `s.new_chat.status_notice` for toast-style status feedback (copy confirmation, ask sent, promote outcome, note creation, RPC errors).
   - Uses `s.ui` (`is_open`, `toggle`) for dropdown menus (`dropdown_menu_with`, `dropdown_menu_item`), `button_with`, `input_with`, `crate::icons::*`, `crate::theme::tok(cx)`, `crate::theme_kit::kit(cx)`, and `crate::composer_meta::money::now_ms()`.
3. **Decoupling Invariant (`open_as_note` / `RunbookBar`)**:
   - Nothing under `rune-ui/src/session/cells/` imports `trellis` or `crate::panes`.
   - `store::open_as_note` executes `CellReplyNoteGet` -> `DocCreate` -> `CellReplyNoteSet`, stores the resulting `DocId` in `s.session.cells.reply_notes`, and announces it via `s.new_chat.status_notice`. If the integrator later wants clicking `"Promote to note"` / `"Open note"` to open a document pane in the tile workspace, `app.rs` (above `session/` and `panes/`) can observe `s.session.cells.reply_notes` or pass a callback.

## Design Decisions & Platform Differences

- **Layout containment**: Both `rune_kit::CodeEditor` (in `cell_fence.rs`) and `rune_kit::AnsiLogView` (in `outputs.rs`) are wrapped in `col().w_full().min_w(0.0)` with `.wrap(false)` so long lines scroll horizontally inside the cell card rather than widening the transcript column.
- **`text/html` MIME outputs**: Rune does not host an embedded WebView iframe inside transcript rows. `outputs.rs` renders an HTML badge and safe text preview (preferring `text/plain` when paired in the MIME bundle, else stripped text from `text/html`).
- **Live PTY terminal**: `CellAttach`, `CellDetach`, and `CellResize` RPC helpers are wired in `store.rs`, while live and finished stream output renders through bounded `AnsiLogView` with theuth's `--ansi-*` 16-color palette and carriage-return/backspace sanitization. Full interactive xterm.js-style VT100 terminal emulation inside a running cell is deferred to the terminal pane (`panes/tiles/kinds/terminal.rs`).
- **CodeMirror-specific keybindings**: `CellEditor` uses `rune_kit::CodeEditor` with syntax highlighting (`language`), line numbers, selection-aware `"Run selection"` pill, and per-line command-unit run chips (`L1`, `L3–5`, etc.) powered by the ported `units.ts` parser and `line-run.ts` safety guard. `Shift+Enter` / submit runs the cell (or opens the `after:` advisory confirm strip when disarmed).
- **Poll discipline**: `cells::poll` returns `true` only when visible state changes: 1s elapsed timer tick while a run is `Running`/`Queued`, 5s `Stop` -> `Kill` arming transitions, and expiry of 1.5s line marks, 2s copy checkmarks, or 5s gate warnings.
