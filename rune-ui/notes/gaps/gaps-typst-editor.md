# Lane `gaps-typst-editor` — Integrator Notes

Owner of `rune-ui/src/typst_doc/editor.rs` (3,055 lines) and this notes file.

Implements Gap 5 (Typst live source editor + diagnostic error bar) with exact parity to the React implementation in:
- `crates/desktop/ui/src/components/typst/TypstEditor.tsx`
- `crates/desktop/ui/src/components/typst/TypstDocPane.tsx` (`ErrorBar`)
- `crates/desktop/ui/src/components/typst/typst-lang.ts`
- `crates/desktop/ui/src/lib/codemirror-theme.ts`

---

## 1. Files Written

| File | Lines | Purpose |
|---|---:|---|
| `rune-ui/src/typst_doc/editor.rs` | 3,055 | Live Typst source editor (`typst_editor`, `typst_editor_with_state`), `TypstEditorState`, `EditorOpts`, `EditorAction`, `JumpTarget`, `typst_error_bar`, `typst_syntax_theme`, `compute_minimal_edit`, Find bar, completion popup, diagnostic wavy squiggles + gutter markers + hover card, bottom status strip, unit tests |
| `rune-ui/notes/gaps/gaps-typst-editor.md` | this file | Integrator wiring instructions, seam notes, design decisions |

---

## 2. Exact Integrator Edits Outside Owned Files

### 2.1 `rune-ui/Cargo.toml`
**No changes required.** `editor.rs` uses only dependencies and features already declared in `rune-ui/Cargo.toml` (`rune`, `rune-kit` with `code-editor` and `syntax`, and `crate::typst_doc` / `crate::theme` / `crate::theme_kit` / `crate::icons`).

### 2.2 `rune-ui/src/typst_doc/mod.rs`
`pub mod editor;` is **already present** in `rune-ui/src/typst_doc/mod.rs` (written by `gaps-typst-session`).

Optionally add the following re-exports at the bottom of `rune-ui/src/typst_doc/mod.rs` so callers can import directly from `crate::typst_doc::*`:

```rust
pub use editor::{
    DEFAULT_FONT_SIZE, DEFAULT_LINE_HEIGHT, EditorAction, EditorOpts, JumpTarget,
    TypstEditorState, compute_minimal_edit, remove_local_editor_state, typst_editor,
    typst_editor_with_state, typst_error_bar, typst_syntax_theme,
};
```

### 2.3 `rune-ui/src/typst_doc/preview.rs` (Wiring the real Typst editor into `view_live_typst_pane`)
`gaps-typst-preview` left a placeholder `build_live_editor_view` helper inside `rune-ui/src/typst_doc/preview.rs` (around line 3071) specifically noting:
> *"When `crate::typst_doc::editor` lands with its dedicated completion/gutter widget, this helper can delegate directly to it."*

Replace `build_live_editor_view` in `rune-ui/src/typst_doc/preview.rs` to delegate directly to `crate::typst_doc::editor::typst_editor` (or `typst_editor_with_state` — see §2.4):

1. Add import at top of `rune-ui/src/typst_doc/preview.rs`:
```rust
use crate::typst_doc::editor::{
    EditorAction, EditorOpts, JumpTarget, remove_local_editor_state, typst_editor, typst_error_bar,
};
```

2. Add a small monotonic jump sequence counter to `LiveDocEntry` (next to `pending_caret_jump: Option<usize>` around line 2694):
```rust
    /// Monotonic counter incremented each time a preview click or error-bar click
    /// requests an editor jump (consumed once by `EditorOpts::jump_to`).
    jump_seq: u64,
    pending_jump_target: Option<JumpTarget>,
```
Initialize `jump_seq: 0, pending_jump_target: None` wherever `LiveDocEntry` is constructed, and whenever a jump is requested (in `poll_live_docs` when `doc.take_pending_jump()` returns `Some(byte)`, or on `DocPaneAction::JumpToByte(byte)`):
```rust
entry.jump_seq = entry.jump_seq.wrapping_add(1);
entry.pending_jump_target = Some(JumpTarget::at_byte(byte, entry.jump_seq));
```

3. Replace `build_live_editor_view` in `rune-ui/src/typst_doc/preview.rs` (lines ~3071–3160):
```rust
fn build_live_editor_view(
    _s: &State,
    doc: &TypstDoc,
    pane: &DocPaneState,
    key: &str,
    pending_jump: Option<JumpTarget>,
    cx: &mut Cx<State>,
) -> El {
    let mut opts = EditorOpts::new(format!("{key}/editor"))
        .read_only(doc.is_opening())
        .wrap(false)
        .show_status_bar(true)
        .placeholder("Write Typst markup…");
    if let Some(jump) = pending_jump {
        opts = opts.jump_to(jump);
    }

    let k_act = key.to_owned();
    let prev_prefix = format!("{key}/prev");
    let ed_el = typst_editor(doc, &opts, cx, move |_st: &mut State, action: EditorAction, tx: &mut Tx| {
        match action {
            EditorAction::Edit { range, text } => {
                update_live_entry(&k_act, |e| {
                    e.doc.apply_edit(range, &text);
                    e.pane.dirty = e.doc.is_dirty();
                });
            }
            EditorAction::Save => {
                update_live_entry(&k_act, |e| {
                    e.pane.saving = true;
                    e.pane.status_banner = None;
                    e.doc.save();
                });
            }
            EditorAction::Cursor(byte) => {
                update_live_entry(&k_act, |e| {
                    e.pane.cursor_byte = byte;
                    if let Some((page, x_pt, y_pt)) = e.doc.jump_from_cursor(byte) {
                        e.pane.cursor_sync = Some(CursorSyncMark { page, x_pt, y_pt });
                        e.pane.active_page = page;
                    }
                });
            }
            EditorAction::PreviewSync { page, x_pt, y_pt } => {
                update_live_entry(&k_act, |e| {
                    e.pane.cursor_sync = Some(CursorSyncMark { page, x_pt, y_pt });
                    e.pane.active_page = page;
                });
                let scroll_key = format!("{prev_prefix}/scroll");
                let page_key = format!("{prev_prefix}/page-{page}");
                tx.scroll_into_view(&scroll_key, &page_key);
            }
            EditorAction::Complete(_item) => {
                // Edit was already emitted via `EditorAction::Edit`; nothing extra required.
            }
        }
    });

    // Stack the collapsible Typst diagnostic ErrorBar below the editor (matching TypstDocPane.tsx).
    let k_err = key.to_owned();
    let err_bar = typst_error_bar(
        doc,
        &format!("{key}/err-bar"),
        cx,
        move |_st: &mut State, byte: usize, _tx: &mut Tx| {
            update_live_entry(&k_err, |e| {
                e.pane.cursor_byte = byte;
                e.jump_seq = e.jump_seq.wrapping_add(1);
                e.pending_jump_target = Some(JumpTarget::at_byte(byte, e.jump_seq));
                e.pane.mode = PaneMode::Edit;
                e.pane.show_editor_wide = true;
            });
        },
    );

    col()
        .key(format!("{key}/editor-wrap"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(ed_el)
        .child(err_bar)
}
```
4. When a live Typst doc entry is closed/evicted from `live_docs()`, also call:
```rust
remove_local_editor_state(&format!("{key}/editor"));
```
so thread-local editor buffers are freed.

*(Note: `preview.rs` currently renders its own inline error strip or passes `editor_el` into `typst_doc_pane`. If `typst_doc_pane` already renders diagnostics in the pane footer, omit the `err_bar` child above or replace `preview.rs`'s error strip with `typst_error_bar` — both are standalone `El`s.)*

### 2.4 Optional Upgrade: Native OS IME + Drag-Selection via `typst_editor_with_state`
`typst_editor` satisfies the frozen 4-arg generic SEAM (`<S: 'static>`) using a thread-local `TypstEditorState` map, which supports full keyboard editing, undo/redo, clipboard copy/cut/paste, click/double-click/triple-click/Shift-click selection, find, completions, and gutter markers.

For **native OS IME composition (CJK/dead keys), native context menus, and drag-to-select** powered directly by Rune's `El::on_edit_opt` lens, add one field on `State` (e.g., `pub typst_editors: HashMap<String, crate::typst_doc::editor::TypstEditorState>` in `rune-ui/src/app.rs` or `State::session`) and call `typst_editor_with_state`:

```rust
let key_lens = opts.key.clone();
let init_src = doc.source().to_owned();
typst_editor_with_state(
    doc,
    &opts,
    cx,
    move |st: &mut State| {
        Some(
            st.typst_editors
                .entry(key_lens.clone())
                .or_insert_with(|| TypstEditorState::new(&init_src)),
        )
    },
    on_edit,
)
```
Everything else (`EditorOpts`, `EditorAction`, `JumpTarget`, diagnostics, completions, find bar, status strip, `typst_error_bar`) is identical between both entry points.

---

## 3. SEAM Compliance & Documented Additions

### Frozen SEAM Signatures (Exact Match)
- `pub struct EditorOpts` — has `pub key: String`, `pub read_only: bool`, `pub font_size: f32`, `pub wrap: bool`, `pub height: Option<f32>` (plus additional parity fields with `Default`: `line_height`, `tab_width`, `use_tabs`, `auto_close_pairs`, `show_status_bar`, `placeholder`, `jump_to`, and ergonomic builder methods).
- `pub enum EditorAction`:
  - `Edit { range: std::ops::Range<usize>, text: String }`
  - `Save`
  - `Cursor(usize)`
  - `Complete(Completion)`
  - **Addition**: `PreviewSync { page: usize, x_pt: f32, y_pt: f32 }` — emitted when the user clicks the `Page N` sync pill in the bottom status strip (or triggers cursor->preview sync via `TypstDoc::jump_from_cursor`) so the host pane can jump/highlight the preview page directly.
- `pub fn typst_editor<S: 'static>(doc: &TypstDoc, opts: &EditorOpts, cx: &mut Cx<S>, on_edit: impl Fn(&mut S, EditorAction, &mut Tx) + 'static) -> El`

### Seam Contract & Alignment Notes
1. **`EditorAction::Complete(Completion)` ordering**: Whenever the user accepts a completion (via `Enter`, `Tab`, or mouse click), `editor.rs` applies the replacement to the buffer and emits:
   1. `EditorAction::Edit { range, text }`
   2. `EditorAction::Complete(item)`
   3. `EditorAction::Cursor(new_caret)`
   This guarantees callers that only match `Edit | Save | Cursor` stay synchronized with `TypstDoc::source()` without double-applying edits.
2. **`DiagSeverity` alignment**: `gaps-typst-session` defines `DiagSeverity::{Error, Warning}` (no `Info` variant). All severity matches in `editor.rs` match `DiagSeverity::Error | DiagSeverity::Warning` exhaustively.
3. **Standalone `typst_error_bar`**: Exported as `pub fn typst_error_bar<S: 'static>(doc: &TypstDoc, key: &str, cx: &mut Cx<S>, on_jump: impl Fn(&mut S, usize, &mut Tx) + 'static) -> El` — returns an empty collapsed `el()` when `doc.diagnostics()` is empty (zero layout height), and renders a scrollable list of clickable diagnostic rows (severity icon, `line:col`, message, file tag for non-main files, hints) with exact parity to `ErrorBar` in `TypstDocPane.tsx`.

---

## 4. Key Design Decisions & Performance Guarantees

1. **Zero blocking work / zero per-frame recomputation**:
   - Typst syntax highlighting uses `rune-highlights`'s incremental `"typst"` grammar inside `CodeEditor` (cached per `TextEdit::content_revision()`).
   - Diagnostics (`TextDecoration` wavy underlines, `GutterMarker`s, `IndexedDiag` lookup table) are cached by `(doc_source_hash, diag_fingerprint)`.
   - Find matches and `TextHighlight` ranges are cached by `(edit.content_revision(), find_query.content_revision(), find_case_sensitive, find_active)` and capped (`MAX_FIND_MATCHES = 5_000`, `MAX_FIND_HIGHLIGHTS = 500`) so pathological queries like `"a"` on huge files stay smooth.
   - Completions are cached by `(doc.version(), edit.content_revision(), cursor)` and capped (`MAX_COMPLETION_ITEMS = 24`).
   - Cursor->preview `jump_from_cursor` badge is cached by `(doc.version(), edit.content_revision(), cursor)`.
   - Scroll offset and viewport tracking runs inside `El::on_scroll_offset` without triggering view rebuilds.
   - Diagnostic hover state mutates only when the pointer enters/leaves a diagnostic byte span (`hovered_diag_idx` changes).
   - All hover/press button states use `El::hover_fill` / `El::press_fill` rather than app state.
2. **Outer scroll viewport (`CodeEditor::internal_scroll(false)`)**:
   - `CodeEditor` is rendered with `.internal_scroll(false)` inside an explicit outer scroll container (`.scroll(ScrollSpec::default())` when wrapped, `.scroll_xy()` when unwrapped) synced to `CodeLayoutHandle::set_scroll_offset`. This guarantees reliable vertical + 2D scrolling in flex/grow panes, accurate floating completion/hover popup coordinates, and smooth `CodeLayoutHandle::glide_to_anchor` jumps.
3. **Custom docked Find bar**:
   - `rune-ui/Cargo.toml` does not enable `rune-kit`'s `extra-widgets` feature (so `rune_kit::search::SearchBar` is not compiled). `editor.rs` implements a lightweight docked Find bar matching CodeMirror's search panel (`Cmd/Ctrl+F`, `Cmd/Ctrl+G` / `F3`, `Shift+Cmd/Ctrl+G` / `Shift+F3`, `Enter` / `Shift+Enter`, `Escape`, `Aa` case toggle, Prev/Next buttons, `i / N` match counter, and active/inactive `TextHighlight` ranges).
4. **Re-entrancy safety (`PendingEmit`)**:
   - All callbacks in `editor.rs` mutate `TypstEditorState` inside a tight scope, extract a `PendingEmit` payload, release any `RefCell` / `Lens` borrow, and only then invoke `on_edit(s, action, tx)`. This eliminates any possibility of a `RefCell` borrow panic if `on_edit` mutates `S` or triggers re-entrant state reads.
5. **Theme purity & `#![forbid(unsafe_code)]`**:
   - Zero `unsafe` code, zero raw hex/RGB colour literals — every colour comes from `crate::theme::tok(cx)` and `crate::theme_kit::kit_for(t, dark)`.
   - Static audit verified: balanced delimiters, all `rune` / `rune_kit` / `Tok` / `icons` / `TypstDoc` APIs verified directly against `/Users/sky/Develop/misc/rune` and `rune-ui/src/`, zero `todo!()`/`unimplemented!()`, zero unused imports.
