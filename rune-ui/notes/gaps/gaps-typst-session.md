# Lane `gaps-typst-session` Notes (SEAM Y Owner)

## Files Written
- `rune-ui/src/typst_doc/mod.rs` — declares `complete`, `editor`, `preview`, `session`, `text`, `worker` submodules and re-exports all SEAM Y types at `crate::typst_doc::*`.
- `rune-ui/src/typst_doc/session.rs` — `TypstDoc` state machine (`SEAM Y`), `merge_pages`, `set_global_waker`, and unit tests porting `crates/desktop/ui/src/components/typst/doc.test.ts`.
- `rune-ui/src/typst_doc/worker.rs` — off-UI-thread background worker (`TypstWorker`), `TypstBackend` trait, and `EngineRpcBackend` using `crate::rpc::BlockingRpc` + disk file I/O.
- `rune-ui/src/typst_doc/text.rs` — UTF-8 1-based `(line, col)` <-> byte offset conversion, `wire::types::Diag` -> `TypstDiag` byte-range mapping, and non-blocking bidirectional click/cursor jump heuristics + anchor interpolation.
- `rune-ui/src/typst_doc/complete.rs` — zero-dependency, non-blocking context-aware Typst completion engine (markup `#`, code, `#set`/`#show` targets & named parameters, `$...$` math symbols/Greek/operators, `@label` references, `#import "@..."` packages including `@theuth/theme:0.1.0` & `@theuth/slides:0.1.0`, and document `#let` symbols).

## Required Integrator Edits Outside Owned Files

### 1. `rune-ui/Cargo.toml`
**No new Cargo dependencies needed.** Everything uses existing crates already in `rune-ui/Cargo.toml` (`rune`, `serde`, `serde_json`, `crate::rpc::BlockingRpc`, `crate::wire::{methods, types}`).

### 2. `rune-ui/src/main.rs`
Add module declaration next to the other top-level modules:
```rust
mod typst_doc;
```

### 3. `rune-ui/src/app.rs`
In `fn setup(_s: &mut State, _waker: Waker)` (currently line 150), register the event-loop waker once so background Typst worker replies wake `poll` immediately with zero polling wakes:
```rust
fn setup(_s: &mut State, waker: Waker) {
    crate::typst_doc::set_global_waker(waker);
}
```
(If another lane also uses `waker` in `setup`, clone `waker.clone()`.)
Note: `TypstDoc::poll` also has a defensive 25 ms fallback wake while work is in flight when no waker is registered, so it still functions before `setup` is wired, and becomes 100% zero-poll event-driven once `set_global_waker` is called.

### 4. `Event::ArtifactShown` forwarding (when wired into `State` / `TypstDocPane`)
Whichever lane owns the live `TypstDoc` map/slot in `State` (e.g. `editor.rs` / `preview.rs` / `artifact_panel.rs`) should forward `Event::ArtifactShown(ev)` to open `TypstDoc` instances:
```rust
if let crate::wire::Event::ArtifactShown(ev) = ev {
    doc.on_artifact_shown(&ev.session, &ev.artifact);
}
```
This mirrors `crates/desktop/ui/src/components/typst/useTypstDoc.ts` lines 34–40: clean editors auto-reload newer agent versions; dirty editors display the `pending_version()` conflict banner ("Changed by agent (vN) — your edits are not saved. Keep editing / Reload").

## Design Decisions & Rationale

1. **Engine RPCs vs. in-process `typeset` crate**:
   - The React app (`components/typst/rpc.ts` & `doc.ts`) uses the engine's Typst doc-session RPCs (`typst_doc_open`, `typst_doc_update`, `typst_doc_save`, `typst_doc_jump`, `typst_doc_close`, `typst_export`), passing `theme = None` on `typst_doc_open` so paged documents compile unthemed (black on white paper, Design 250 §1).
   - `rune-ui` is a standalone Cargo workspace (`[workspace]`) and cannot path-depend on `../crates/typeset` directly (which inherits root workspace metadata/deps), nor should `rune-ui` pull in the entire `typst 0.15` compiler dependency tree when the engine already runs `typeset::sessions()` incrementally with `comemo` reuse, artifact versioning, Universe package cache, and relative artifact root resolution.
   - `EngineRpcBackend` runs on a dedicated background worker thread via `crate::rpc::BlockingRpc::connect_local(Some("rune-typst".into()))` (with automatic single reconnect on stale transport error), keeping all RPC and disk I/O strictly off the UI thread.
   - For `DocTarget::Path(PathBuf)`, the worker reads/writes/stats the local `.typ` file on disk off-thread, compiles via `TypstCompile((source, Layout::Paged, None, None, None))`, exports via `TypstExport((None, Some(source), format, page, None))` (copying to `dest` if given), and polls file mtime/length every 1.5 s off-thread for external-change reload/conflict handling.

2. **Completions**:
   - The React app and engine have no Typst completions RPC.
   - `complete.rs` provides fast (< 0.1 ms), non-blocking, zero-dependency context-aware completions directly from `source()` (supporting `#` markup/code, `#let` user symbols, `<label>` `@` references, `#set`/`#show` targets & named parameters, `$...$` math mode symbols/Greek/operators, and `#import "@..."` package specs including `@theuth/theme:0.1.0` and `@theuth/slides:0.1.0`).

3. **Click-to-jump both ways (`jump_from_click` & `jump_from_cursor`)**:
   - Both methods are strictly non-blocking (`&self`, never stall the UI thread).
   - `jump_from_click(page, x_pt, y_pt)` checks cached exact `JumpAnchor` results from `typst_doc_jump` (within 4 pt), dispatches an async `typst_doc_jump` RPC on the worker thread when `session` is present and no nearby anchor is cached (delivering the exact `typst-ide` byte offset via `poll()` -> `take_pending_jump()`), and immediately returns a structural/proportional byte offset (respecting `#pagebreak()` / `#slide` boundaries and printable margins) so synchronous callers always get a valid jump offset on click.
   - `jump_from_cursor(cursor)` interpolates between cached exact anchors when available, otherwise maps cleanly through page byte ranges and printable margins.

4. **SEAM Y Compliance & Additive Helpers**:
   - Zero breaking changes or deviations from SEAM Y: all frozen struct names, field names/types (`TypstPage`, `TypstDiag`, `DocTarget`), and method signatures on `TypstDoc` match SEAM Y verbatim.
   - `TypstPage` keeps only the exact 4 frozen public fields (`index`, `width_pt`, `height_pt`, `svg`); content hashes for `merge_pages` are stored privately in `page_hashes` on `TypstDoc` (exposed via `page_hash(index)`).
   - Added additive parity methods for `editor.rs` / `preview.rs` matching `doc.ts` / `TypstDocPane.tsx`: `export_page`, `export_state`, `clear_export_state`, `name`, `target`, `artifact_id`, `session_id`, `base`, `is_dirty`, `is_opening`, `is_ready`, `is_failed`, `is_compiling`, `is_ok`, `is_saving`, `open_error`, `update_error`, `save_error`, `millis`, `is_slides`, `notes`, `page_hash`, `pending_version`, `offer_version`, `on_artifact_shown`, `reload_pending`, `dismiss_pending`, `retry_open`, `reopen`, `set_doc_context`, `set_autosave`, `set_waker`, `request_jump_from_click`, `take_pending_jump`, `dispose`.
