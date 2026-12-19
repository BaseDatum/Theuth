# Lane `gaps-term-core` — Integrator Notes

Owner of SEAM T (`crate::term`) and vendored `rune-ui/crates/ghostty-term/` (`libghostty-vt` v1.4.0).

---

## 1. Owned Files Created / Modified

### A. Vendored VT core: `rune-ui/crates/ghostty-term/`
Vendored from `/Users/sky/Develop/misc/opencode-terminal-ref/packages/desktop/crates/terminal/` with all OpenCode transport/PTY/WebSocket/WASM modules stripped so the crate is a pure native VT100/xterm emulator + key/mouse/paste encoder + snapshot extractor.

- **Copied verbatim (24 files)**:
  - `build.rs`, `build_support.rs`, `build_support/cache.rs`, `build_support/command.rs`
  - `src/compress.rs`, `src/ffi.rs`, `src/ffi_fns.rs`, `src/ffi/input.rs`, `src/ffi/render.rs`, `src/find.rs`
  - `src/ghostty/{callbacks,encode,mod,refs,render,search}.rs`
  - `src/grapheme.rs`, `src/input.rs`, `src/marks.rs`, `src/publish.rs`, `src/render_extract.rs`, `src/selection.rs`, `src/theme.rs`, `src/types.rs`
- **Dropped OpenCode transport/wasm files (6 files)**:
  - `connection.rs`, `inbox.rs`, `persistent_pty.rs`, `persistent_pty_web.rs`, `pty.rs`, `pty_worker.rs`
- **Created / minimally edited (3 files)**:
  - `Cargo.toml` — standalone workspace member (`edition = "2024"`, `build = "build.rs"`, deps: `memchr = "2"`, `rune-core = { path = "../../../../../misc/rune/crates/rune-core" }`, build-dep: `sha2 = "0.10"`). No wasm32 targets or OpenCode/network deps.
  - `src/lib.rs` — removed dropped transport `mod` declarations & `pub use pty::{...}`; added `#[allow(dead_code)]` on `mod compress;` and `mod publish;`.
  - `src/core.rs` — removed `sync_cache_bytes(&mut self, shared: &crate::pty::SharedState)` and `impl crate::TerminalSession` (which referenced dropped `pty.rs`); added `#[allow(dead_code)]` on `cache_bytes_dirty` and `cached_row_bytes`; made `clear_scrollback` `pub`.

### B. SEAM T implementation: `rune-ui/src/term/` (100% `#![forbid(unsafe_code)]` safe Rust)
- `rune-ui/src/term/mod.rs` — Exact frozen SEAM T public API:
  - `MouseMode { None, X10, Normal, ButtonEvent, AnyEvent }`
  - `Term` (`new`, `feed`, `resize`, `size`, `generation`, `title`, `alt_screen`, `app_cursor`, `mouse_mode`, `bracketed_paste`, `plain_text`, plus non-breaking helpers `clear_scrollback`, `scroll_to_bottom`, `selected_text`, `encode_paste`)
  - `TermViewOpts { key, focused, min_rows, max_rows, fill, font_size }`
  - `TermInput { Bytes(Vec<u8>), Resize { rows, cols }, Focus(bool) }`
  - `term_view<S: 'static>(term: &Term, opts: &TermViewOpts, cx: &mut Cx<S>, on_input: impl Fn(&mut S, TermInput, &mut Tx) + 'static) -> El`
  - `poll(now: f64, tx: &mut Tx) -> bool` (focused cursor blink scheduler)
- `rune-ui/src/term/theme.rs` — Exact parity with `crates/desktop/ui/src/components/chat/TerminalViewer.tsx`'s `XTERM_THEME` (warm soot `#12100e` canvas, parchment `#e8dcc8` fg/cursor, `#e8dcc855` selection, all 16 ANSI colors, 5,000-line scrollback, 4 px padding).
- `rune-ui/src/term/draw.rs` — Pixel-aligned vector `Shape` renderer for box-drawing (`U+2500..=257F`), block elements (`U+2580..=259F`), Braille (`U+2800..=28FF`), Powerline separators (`U+E0B0..E0B4`, `U+E0B6`), prompt chevron (`U+276F`), and Double/Curly/Dotted/Dashed underlines.
- `rune-ui/src/term/metrics.rs` — Thread-local cached whole-device-pixel monospace metrics using `crate::theme::font::MONO`, `'calt' 0, 'liga' 0`, and `rune::text::advance` / `rune::text::font_epoch`.
- `rune-ui/src/term/rows.rs` — 4-tier thread-local `GridRow` cache (Tier 0 `(snap_gen, snap_ptr, style_sig, visible_rows)` short-circuit → Tier 1 in-place `(id, content_hash)` → Tier 2 O(1) uniform scroll-delta → Tier 3 lazy fallback map), with merged `Span` runs for narrow cells, pinned `GridRow::cell` for wide CJK/emoji/fallback glyphs, `GridRow::fill` for backgrounds/selection, and `GridRow::shape` for strikethrough/overline/special underlines/box art.
- `rune-ui/src/term/blink.rs` — Focused cursor blink scheduler driven strictly by `Tx::wake_after` (530 ms half-period, rests solid lit after 10 s idle so idle focused terminals wake 0 times/sec; unfocused terminals never schedule wakes; `poll` returns `true` only when visible lit phase flips).
- `rune-ui/src/term/input.rs` — Full keyboard/clipboard/mouse/selection/wheel/scrollbar interaction:
  - Ghostty VT `encode_key` (DECCKM, Kitty keyboard protocol, Ctrl/Alt/Meta chords, arrows, F1–F12, Home/End/PgUp/PgDn/Insert/Delete/Tab/Esc/Backspace).
  - macOS editing sequences matching `crates/desktop/ui/src/lib/terminal-keys.ts` (`⌥←` `\x1bb`, `⌥→` `\x1bf`, `⌘←` `\x01`, `⌘→` `\x05`, `⌘⌫` `\x15`).
  - Copy (`Cmd+C` / `Ctrl+Shift+C`), Paste (`Cmd+V` / `Ctrl+Shift+V` / `Shift+Insert` via `tx.read_clipboard` → `vt.encode_paste` with bracketed paste `?2004`), Select All (`Cmd+A` / `Ctrl+Shift+A`), Shift+PageUp/PageDown/Home/End scrollback, Shift+Arrows selection nudge, Shift+Enter `\x1b\r` when Kitty flags == 0.
  - Non-terminal macOS `Cmd-*` shortcuts (`Cmd+K`, `Cmd+W`, `Cmd+T`, `Cmd+Enter`, etc.) return `false` so app shortcuts bubble cleanly.
  - Mouse tracking (`?9`/`?1000`/`?1002`/`?1003` with DPI-scaled pixel coordinates, right-click press+release, wheel up/down, deduplicated `AnyEvent` motion with `tx.live_only()`), Shift-override for local text selection (click clear, double-click word, triple-click line, drag range, Alt+drag rectangular block, Shift+click extend).
  - Wheel scroll: mouse reporting → alt-screen arrow keys (`less`/`vim`/`htop`) → local scrollback, passing wheel through (`return false`) when an embedded non-fill cell has no scrollback or hits its scroll edge so the chat transcript scrolls seamlessly.
- `rune-ui/src/term/view.rs` — `term_view` assembling soot container + `rune::grid` + cursor overlay canvas + scrollback scrollbar track + `on_layout_tx` box-measured resize reporting (strictly calls `tx.live_only()` whenever `(rows, cols)` did not change so scrolling the chat transcript triggers zero view rebuilds).

---

## 2. Exact Integrator Edits Outside This Lane

### A. `rune-ui/Cargo.toml`
Add `"crates/ghostty-term"` to `[workspace] members` and `ghostty-term` to `[dependencies]`:

```toml
[workspace]
members = [".", "crates/trellis", "crates/ghostty-term"]

[dependencies]
# ... existing dependencies ...
ghostty-term = { path = "crates/ghostty-term" }
```

*(Note: `memchr = "2"` is already in `rune-ui/Cargo.lock` as `2.8.4`. `sha2 = "0.10"` is a build-dependency of `ghostty-term/build.rs` and is already present in the root repo `Cargo.lock` / local cargo cache.)*

### B. `rune-ui/src/main.rs`
Add `mod term;` alongside the existing top-level modules (around line 23, before `mod theme;`):

```rust
mod status;
mod term;
mod theme;
```

### C. `rune-ui/src/app.rs`
In `fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool` (lines 186–196), wire `crate::term::poll(now, tx)` so focused terminals blink via `Tx::wake_after`:

```rust
    let panes_changed = crate::panes::poll(s, now, tx);
    let status_changed = crate::status::poll(s, now, tx);
    let term_changed = crate::term::poll(now, tx);
    meta_changed
        || composer_changed
        || sidebar_changed
        || panes_changed
        || session_changed
        || pane_req_changed
        || status_changed
        || term_changed
```

---

## 3. Cold Build & Cache Notes (`libghostty-vt`)

- **Cache status on this machine**: `~/.cache/seer/ghostty-vt` is currently **absent**.
- **First build behavior**: `rune-ui/crates/ghostty-term/build.rs` automatically downloads SHA256-verified Zig 0.17.0 and Ghostty v1.4.0 (`83fb95624b`) source into `~/.cache/seer/ghostty-vt` and compiles `libghostty-vt.a` (with `ZIG_BUILD_TIMEOUT = 600s`, `AROCC_FETCH_TIMEOUT = 600s`, up to 4 retry attempts). Expect a **~2–5 minute cold build** the first time; all subsequent builds hit the cached static archive in milliseconds.
- **Offline / prebuilt override**: If building in a network-restricted environment, pre-populate `~/.cache/seer/ghostty-vt` or set `GHOSTTY_VT_LIB=/path/to/libghostty-vt.a` before invoking `cargo`.
- **`#![forbid(unsafe_code)]`**: `rune-ui/src/main.rs` forbids `unsafe` crate-wide. All unsafe C FFI is isolated inside `rune-ui/crates/ghostty-term/`; `rune-ui/src/term/` contains **zero** `unsafe` blocks.

---

## 4. Design Decisions & Consumer Verification

- **SEAM T stability**: Every public type, field, variant, and method signature matches the frozen SEAM T specification verbatim. Verified against `rune-ui/src/session/cells/live_terminal.rs` (landed by `gaps-term-cells`):
  - `TermCell(Arc<Mutex<Term>>)` wraps `Term` on the UI thread with zero `Send` conflicts and zero `RefCell` re-entrancy (all `TermInner` borrows in `view.rs` and `input.rs` are scoped and dropped before invoking `on_input`).
  - `tx.focus(term_key, false)` from `live_terminal.rs` targets the exact `.key(opts.key.clone()).focusable(true)` container element in `term_view`.
  - `PtyChunk::Reset` (`*term = Term::new(r, c)`) cleanly invalidates `rows.rs` Tier-0 cache via `Arc::as_ptr` + `strong_count() > 0` check even when `generation` restarts at `1`.
- **Off-`view` extraction**: `Term::feed` and `Term::resize` eagerly refresh the cached `Arc<TerminalSnapshot>` and bump `generation`. `term_view` never invokes `VtCore::feed` or `VtCore::snapshot` during rendering.
- **Engine query reply draining**: In `Term::feed`, `vt.take_pty_writes()` and `vt.take_events()` are drained immediately because the Theuth engine already answers DA1/DA2/DSR/OSC 10/11 queries (`crates/desktop/ui/src/lib/terminal-replies.ts`); draining prevents double-answering and prevents internal callback queues from growing unbounded.
- **Layout resize loop prevention**: When `opts.fill == false`, `on_layout_tx` keeps PTY rows fixed at `opts.max_rows.unwrap_or(inner.rows).max(opts.min_rows)` while reporting updated `cols` from container width (matching `TerminalViewer.tsx`), and always calls `tx.live_only()` when `(rows, cols)` is unchanged.
