# Lane `gaps-term-cells` — Integrator Notes

Owner of `rune-ui/src/session/cells/**` (live interactive PTY terminals for shell cells + inline `text/html` cell outputs).

## 1. Owned Files Written / Modified

- **Created** `rune-ui/src/session/cells/live_terminal.rs`:
  - Full port of React `Cell.tsx` (`LiveTerminal`), `TerminalViewer.tsx` (`kind: 'cell'`, `CELL_KEYS`), and `cell-size.ts` (`CELL_ROWS = 30`, `CELL_COLS = 100`, `CELL_MIN_ROWS = 12`, `REFIT_MS = 64`, `estimate_cell_cols`, `live_rows`).
  - Consumes SEAM T (`crate::term::{Term, TermInput, TermViewOpts, term_view}`).
  - Wraps `crate::term::Term` in `TermCell(Arc<Mutex<Term>>)` with manual `Clone` (O(1) `Arc::clone`) and `Debug` so `CellsState` preserves `#[derive(Clone, Debug, Default)]` without requiring `Term: Clone + Debug` and without cloning scrollback buffers.
  - Subscribes on mount via `s.rpc.subscribe_stream("cell_attach", json!([run_id, rows, cols]), "cell_detach", ...)` (re-using existing `topics.rs` subscription plumbing) and detaches via `s.rpc.unsubscribe_stream` on unmount, finish (`PtyChunk::Exit` / `CellEvent::RunFinished`), hide/fold, or re-run.
  - Streams `PtyChunk::Reset` (replaces `Term` cleanly to avoid duplicate text on reconnect), `PtyChunk::Data`, and `PtyChunk::Exit` directly on RPC arrival with zero polling.
  - Sends raw interactive keystrokes/paste/quick-keys via `store::send_pty_bytes` (`CellInput`, base64-encoded raw bytes, never appending `\n`).
  - Debounces `TermInput::Resize` by `REFIT_MS = 64` ms via `Tx::wake_after` + `poll_resizes`, clamped to engine bounds (`rows: 2..=200, cols: 10..=400`).
  - Dark soot canvas via `crate::theme::dark()` (`bg_page`, `fg_primary`, `fg_secondary`, `fg_tertiary`, `border_subtle`, `bg_layer_1`, `bg_layer_2`) — zero hardcoded color literals.
  - Focus ring (`t.fg_accent`), auto-focus on mount (`tx.focus(term_key, false)`), `$ <first non-blank line>` header, OSC title display, `TUI` alt-screen badge, toggleable `CELL_KEYS` quick-key strip (`↑`, `↓`, `⏎`, `Esc`, `Tab`, `^C`, adapting arrow sequences to `term.app_cursor()`), Expand/Compact full-height toggle (`<=60vh` inline growing `12..=30` rows vs `72vh` `fill: true` for `vim`/`htop`/`less`), hint line (`"the terminal is live — type or use arrows"` / `"live output on <host>"`), and status line (`[label, "{cols}×{rows}", exit_text].join(" · ")`).
- **Modified** `rune-ui/src/session/cells/mod.rs`:
  - Exported `pub mod live_terminal;`.
  - Added `pub live_terms: BTreeMap<String, live_terminal::LiveCellTerm>` and `pub html_errors: BTreeMap<String, Vec<String>>` to `CellsState` (all frozen fields `runs`, `kernels`, `confirm_line` untouched).
  - Updated `cells::poll` to flush debounced PTY resizes via `live_terminal::poll_resizes(s, now_ms, tx)` without spinning idle frames (`poll_resizes` returns `false`; `cells::poll` returns `true` only when visible state changed).
- **Modified** `rune-ui/src/session/cells/store.rs`:
  - Added `run_cell_with_size` (preserving `run_cell`'s exact signature, which delegates with `30×100`), detaching prior live terminals on re-run, revealing hidden output, and clearing stale optimistic output.
  - Added `send_pty_bytes(s, run_id, bytes)` for raw PTY `CellInput` (base64, FIFO fire-and-forget, no extra newline).
  - Added `fetch_run_output_force` so `CellEvent::RunFinished` / `PtyChunk::Exit` always fetch the finalized transcript and retire finished `live_terms` via `live_terminal::cleanup_finished` once final outputs arrive.
  - Clamped `rows`/`cols` to `2..=200` / `10..=400` in `attach_cell` and `resize_cell`.
- **Modified** `rune-ui/src/session/cells/cell_fence.rs`:
  - Wired `El::on_mount` (`store::register_and_refresh`) on both folded and expanded cells so mounted cells hydrate `cell_state` from the engine.
  - Wired `El::on_key_preview` for `Mod+.` Stop/Kill while running (`Cell.tsx` lines 761–767).
  - Measured laid-out card width via `cx.layout_size(&format!("{key}-cell-card"))` to pass `live_terminal::estimate_cell_cols` into `store::run_cell_with_size`.
  - Routed running shell cells (`active_run.state == Running && matches!(kernel.spec, KernelSpec::Shell { .. })`) to `live_terminal::view_live_terminal`, holding the live terminal on screen during the brief `Exit` -> `CellRunGet` handoff so there is no blank flicker before static transcript outputs render.
  - Added `"waiting for the kernel…"` / `"running…"` notice lines for queued/non-shell running cells (`Cell.tsx` line 716).
  - Extended `collect_plain_output` to fall back to `Term::plain_text()` so Copy Output works during live PTY runs.
- **Modified** `rune-ui/src/session/cells/outputs.rs`:
  - Replaced `"text/html"` stripped-text fallback with SEAM W `crate::web::web_view` (`WebSpec { key, source: WebSource::Html { html, base_url: None }, height: WebHeight::Content { min: 80.0, max: Some(2000.0) }, themed: true, sandbox: WebSandbox::Artifact, transparent: true }`).
  - Wired `WebEvent::Console` error collection (capped at 20 lines in `CellsState::html_errors`, cleared on unmount) with collapsible `"1 page error"` / `"{n} page errors"` drawer matching `HtmlPage.tsx`.
  - Wired `WebEvent::LinkClicked` to open `http://`, `https://`, and `mailto:` links externally via `tx.open_url`.
  - Added `trim_blank_tail` (`Cell.tsx::trimBlankTail` parity, preserving trailing SGR sequences in forward order) applied only to finished shell stream outputs so print-only commands look identical without trailing blank PTY rows.

## 2. Exact Integrator Edits Outside This Lane

No new `Cargo.toml` dependencies or wire types are required by this lane beyond SEAM T (`crate::term`) and SEAM W (`crate::web`).

### A. Module declarations (coordinated with `gaps-term-core` and `gaps-web-host`)
Ensure `rune-ui/src/lib.rs` / `rune-ui/src/main.rs` declare both consumed seam modules:
```rust
pub mod term;
pub mod web;
```
(`rune-ui/src/session/mod.rs` already calls `cells::start(s)`, `cells::on_event(s, ev, tx)`, and `cells::poll(s, now, tx)` — no changes needed there.)

### B. Optional RPC enhancement for `-32014 RunsElsewhere` on `cell_attach`
`cell_fence.rs` proactively reads `CellState.host` to display `"live output on <host>"` for remote-hosted cells without attempting a local `cell_attach`. However, if a remote run is attached before `cell_state` has refreshed `host`, the engine responds to `cell_attach` with JSON-RPC error code `-32014` (`RunsElsewhere`, `data.engine`). Currently `rune-ui/src/rpc/client.rs` (around line 1669 in `finish_pending_err`) discards `PendingKind::Subscribe` errors silently.

If desired during integration, add an optional error callback variant in `rune-ui/src/rpc/client.rs`:
- In `PendingKind::Subscribe`, store `on_err: Option<Box<dyn FnOnce(&mut State, RpcError, &mut Tx) + Send + 'static>>`.
- In `finish_pending_err` (`rune-ui/src/rpc/client.rs:1669`), invoke `on_err` on the UI thread via `handle.update` when `PendingKind::Subscribe` fails.
- In `live_terminal.rs::attach`, pass an `on_err` that checks `err.code == -32014`, extracts `err.data["engine"]`, and sets `live.elsewhere = Some(engine)` + `live.sub_handle = None`.

## 3. Seam Alignment & Decisions

- **SEAM T (`crate::term`)**: Consumed exact frozen signatures (`Term::new`, `feed`, `resize`, `size`, `generation`, `title`, `alt_screen`, `app_cursor`, `plain_text`, `TermViewOpts`, `TermInput`, `term_view`). Verified against `rune-ui/src/term/mod.rs` (landed by `gaps-term-core`). Zero deviations.
- **SEAM W (`crate::web`)**: Consumed exact frozen signatures (`WebSpec`, `WebSource::Html`, `WebHeight::Content`, `WebSandbox::Artifact`, `WebEvent::{Console, LinkClicked}`, `web_view`). Verified against `rune-ui/src/web/mod.rs` (landed by `gaps-web-host`). Zero deviations.
- **No premature `cell_attach`**: `is_live_shell` only triggers when `active_run` is a confirmed engine `CellRun` with `state == CellsRunState::Running` and `KernelSpec::Shell`. During the brief optimistic window before `CellRun` returns, the cell shows `"running…"` instead of racing `cell_attach` against an uncreated run ID.
- **Decoupling invariant**: Confirmed zero imports of `trellis` or `crate::panes` anywhere under `rune-ui/src/session/cells/`.
