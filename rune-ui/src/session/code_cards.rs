//! Code and diff transcript cards (`DiffView`, `DiffViewCard`, `FileViewCard`, `DiffBody`, `FileView`).
//!
//! Lane: `session-tools-core`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/DiffView.tsx`
//! - `crates/desktop/ui/src/components/chat/DiffViewCard.tsx`
//! - `crates/desktop/ui/src/components/chat/FileViewCard.tsx`
//! - `crates/desktop/ui/src/components/code/DiffBody.tsx`
//! - `crates/desktop/ui/src/components/code/FileView.tsx`
//! - `crates/desktop/ui/src/lib/editDiff.ts`

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Mutex, OnceLock};

use rune::{
    Color, Cursor, Cx, El, Span, TextStyle, Tx, col, el, rich, rich_shared, row, spacer, text,
};
use rune_kit::Spinner;
use rune_kit::diff::{FileDiff, Hunk, Line, LineKind, SplitRow, pair_lines, parse};
use rune_kit::syntax::{Highlighter, SyntaxTheme, lang_for_path};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::panes::tiles::open::open_surface_tile;
use crate::panes::{PopoutTarget, TileKind, popout_button};
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{self, Tok, text_px, text_xs, text_xs_mono, weight};
use crate::theme_kit;
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::methods::{DiffViewRead, FileViewRead};
use crate::wire::types::{ArtifactDiffSpecInput, DiffMode};

#[derive(Default)]
struct CodeFetchCache {
    diffs: BTreeMap<String, Vec<FileDiff>>,
    files: BTreeMap<String, String>,
    inflight: BTreeMap<String, bool>,
}

fn code_fetch_cache() -> &'static Mutex<CodeFetchCache> {
    static CACHE: OnceLock<Mutex<CodeFetchCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(CodeFetchCache::default()))
}

fn cached_diff_files(key: &str) -> Option<Vec<FileDiff>> {
    code_fetch_cache().lock().ok()?.diffs.get(key).cloned()
}

fn cached_file_text(key: &str) -> Option<String> {
    code_fetch_cache().lock().ok()?.files.get(key).cloned()
}

fn build_diff_spec(input: &Value, meta: &Value) -> ArtifactDiffSpecInput {
    let mode_str = json_str(input, &["mode"])
        .or_else(|| json_str(meta, &["mode"]))
        .unwrap_or("worktree");
    let mode = match mode_str {
        "staged" => DiffMode::Staged,
        "commit" => DiffMode::Commit,
        "range" => DiffMode::Range,
        "files" => DiffMode::Files,
        _ => DiffMode::Worktree,
    };
    let a = json_str(input, &["a", "base", "from", "commit"])
        .or_else(|| json_str(meta, &["a"]))
        .map(str::to_owned);
    let b = json_str(input, &["b", "head", "to"])
        .or_else(|| json_str(meta, &["b"]))
        .map(str::to_owned);
    let root = json_str(input, &["root", "cwd", "repo"])
        .or_else(|| json_str(meta, &["root"]))
        .map(str::to_owned);
    let paths = input
        .get("paths")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .or_else(|| json_str(input, &["path"]).map(|p| vec![p.to_owned()]));
    let three_dot = input.get("three_dot").and_then(Value::as_bool);
    ArtifactDiffSpecInput {
        a,
        b,
        mode,
        paths,
        root,
        three_dot,
    }
}

fn fetch_diff_on_demand(
    s: &mut State,
    key: String,
    session_id: String,
    spec: ArtifactDiffSpecInput,
) {
    if s.conn != crate::rpc::ConnState::Open {
        return;
    }
    if let Ok(mut g) = code_fetch_cache().lock() {
        if g.inflight.get(&key).copied().unwrap_or(false) {
            return;
        }
        g.inflight.insert(key.clone(), true);
    }
    let k_cb = key.clone();
    s.rpc
        .call::<DiffViewRead>((session_id, spec), move |_s, res, tx| {
            if let Ok(mut g) = code_fetch_cache().lock() {
                g.inflight.remove(&k_cb);
                if let Ok(diff_res) = res {
                    let parsed = parse(&diff_res.text);
                    g.diffs.insert(k_cb, parsed);
                }
            }
            tx.instant();
        });
}

fn fetch_file_on_demand(s: &mut State, key: String, session_id: String, path: String) {
    if path.is_empty() || s.conn != crate::rpc::ConnState::Open {
        return;
    }
    if let Ok(mut g) = code_fetch_cache().lock() {
        if g.inflight.get(&key).copied().unwrap_or(false) {
            return;
        }
        g.inflight.insert(key.clone(), true);
    }
    let k_cb = key.clone();
    s.rpc
        .call::<FileViewRead>((session_id, path, None), move |_s, res, tx| {
            if let Ok(mut g) = code_fetch_cache().lock() {
                g.inflight.remove(&k_cb);
                if let Ok(file_res) = res {
                    g.files.insert(k_cb, file_res.text);
                }
            }
            tx.instant();
        });
}

/// Default line cap for inline diff previews inside chat cards (mirrors `DiffView.tsx` `MAX_ROWS`).
const INLINE_DIFF_ROW_CAP: usize = 400;
/// Line cap for full diff cards before requiring an explicit "Show all" expansion.
const CARD_DIFF_ROW_CAP: usize = 1200;

/// Extracted edit/patch diff attached to a file-editing tool call (`lib/editDiff.ts`).
#[derive(Clone, Debug)]
pub(crate) struct ToolDiff {
    pub path: String,
    pub files: Vec<FileDiff>,
    pub added: usize,
    pub removed: usize,
}

// ---------------------------------------------------------------------------
// Frozen public seams
// ---------------------------------------------------------------------------

/// `DiffViewCard`: transcript card for `show_diff` tool calls.
pub fn view_diff_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);

    let EntryKind::Tool {
        call_id,
        input,
        output,
        status,
        meta,
        ..
    } = &entry.kind
    else {
        return el().key(format!("diff-card-empty:{}", entry.id));
    };

    let receipt = output_as_text(output.as_ref());
    let parsed = parse_diff_receipt(&receipt);
    let running = *status == ToolStatus::Running;
    let is_error = *status == ToolStatus::Error;
    let is_interrupted = *status == ToolStatus::Interrupted;

    let title = parsed
        .title
        .clone()
        .or_else(|| json_str(input, &["title"]).map(str::to_owned))
        .or_else(|| json_str(input, &["path"]).map(|p| basename(p).to_owned()))
        .unwrap_or_else(|| "Diff".to_owned());

    let tile_id = parsed
        .tile_id
        .clone()
        .or_else(|| json_str(meta, &["tileId", "tile_id"]).map(str::to_owned));

    let tile_open = tile_id
        .as_deref()
        .is_some_and(|id| is_tile_open(s, TileKind::Diff, id));

    let card_key = format!("diff-card:{}:{}", ctx.session_id, entry.id);
    let preview_key = format!("diff-preview:{}:{}", ctx.session_id, call_id);
    let split_key = format!("diff-split:{}:{}", ctx.session_id, call_id);

    let mut inline_files = extract_card_diff_files(input, output.as_ref(), meta, &parsed);
    if inline_files.is_empty() {
        if let Some(fetched) = cached_diff_files(&card_key) {
            inline_files = fetched;
        }
    }
    let (added, removed) = if let (Some(a), Some(r)) = (parsed.added, parsed.removed) {
        (a, r)
    } else {
        sum_diff_stats(&inline_files)
    };
    let file_count = parsed.file_count.unwrap_or(inline_files.len());

    // Inline preview defaults open when compact/embedded or toggled open by the user.
    let has_inline = !inline_files.is_empty();
    let default_open = has_inline && (ctx.compact || tile_id.is_none());
    let toggled = s.ui.is_open(&preview_key);
    let show_inline = has_inline && (default_open ^ toggled);
    let split = s.ui.is_open(&split_key);

    // Subtitle: file count + +/- stats or path.
    let mut meta_row = row().items_center().gap(6.0).min_w(0.0).flex_wrap();
    if file_count > 0 {
        meta_row = meta_row.child(
            text(if file_count == 1 {
                "1 file".to_owned()
            } else {
                format!("{file_count} files")
            })
            .font(text_px(11.0, 14.0, weight::NORMAL))
            .color(t.fg_tertiary),
        );
    } else if let Some(path) = json_str(input, &["path"]) {
        meta_row = meta_row.child(
            text(path.to_owned())
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate(),
        );
    }
    if added > 0 || removed > 0 {
        meta_row = meta_row.child(diff_stats_view(cx, added, removed));
    }

    // Header actions
    let mut actions = row().items_center().gap(4.0).shrink_by(0.0);

    if running {
        actions = actions.child(
            Spinner::new()
                .size(13.0)
                .color(t.fg_secondary)
                .essential(true)
                .build(&k),
        );
    }

    if has_inline {
        let pk = preview_key.clone();
        let preview_label = if show_inline { "Hide" } else { "Preview" };
        let preview_btn = button_with(
            cx,
            vec![
                icons::eye(12.0, t.fg_secondary),
                text(preview_label)
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{card_key}:preview"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(pk.clone());
        });
        actions = actions.child(preview_btn);
    } else if !running && !is_error {
        let ck = card_key.clone();
        let sid = ctx.session_id.to_owned();
        let spec = build_diff_spec(input, meta);
        let pk = preview_key.clone();
        let load_btn = button_with(
            cx,
            vec![
                icons::eye(12.0, t.fg_secondary),
                text("Load diff")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{card_key}:load-diff"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            fetch_diff_on_demand(s, ck.clone(), sid.clone(), spec.clone());
            s.ui.set_open(pk.clone(), true);
            tx.instant();
        });
        actions = actions.child(load_btn);
    }

    if !running && !is_error {
        let open_label = if tile_open {
            "Focus"
        } else if tile_id.is_some() {
            "Reopen"
        } else {
            "Open"
        };
        let open_icon = if tile_open {
            icons::eye(12.0, t.fg_primary)
        } else if tile_id.is_some() {
            icons::rotate_ccw(12.0, t.fg_primary)
        } else {
            icons::panel_right(12.0, t.fg_primary)
        };
        let sid = ctx.session_id.to_owned();
        let tile_key = tile_id.clone().unwrap_or_else(|| call_id.clone());
        let title_for_open = title.clone();
        let props = build_diff_tile_props(input, &parsed, &title);
        let open_btn = button_with(
            cx,
            vec![
                open_icon,
                text(open_label)
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_primary),
            ],
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{card_key}:open"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            open_surface_tile(
                s,
                TileKind::Diff,
                &sid,
                Some(&tile_key),
                &title_for_open,
                props.clone(),
                None,
                tx,
            );
        });
        actions = actions.child(open_btn);
    }

    if !ctx.compact && !running && !is_error {
        if let Some(id) = tile_id.as_ref() {
            actions = actions.child(popout_button::view(s, cx, PopoutTarget::Tile(id.clone())));
        }
    }

    let header = row()
        .items_center()
        .gap(8.0)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .child(icons::file_diff(14.0, t.fg_tertiary).shrink_by(0.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(title.clone())
                        .font(text_xs(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(meta_row),
        )
        .child(actions);

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .radius(t.radius_lg)
        .clip_rounded(t.radius_lg)
        .child(header);

    if is_error {
        let msg = first_non_empty_line(&receipt).unwrap_or("Failed to load diff");
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .pb(8.0)
                .child(
                    text(msg.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                ),
        );
    } else if is_interrupted {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .pb(8.0)
                .child(
                    text("Interrupted")
                        .font(text_xs(weight::NORMAL))
                        .color(t.warning),
                ),
        );
    }

    if show_inline {
        let toolbar = row()
            .items_center()
            .justify_between()
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(5.0)
            .fill(t.bg_layer_1)
            .border_sides([1.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(
                text(if file_count == 1 {
                    inline_files
                        .first()
                        .map(|f| f.path().to_owned())
                        .unwrap_or_else(|| title.clone())
                } else {
                    format!("{file_count} changed files")
                })
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .truncate(),
            )
            .child(diff_layout_toggle(s, cx, &split_key, split));

        card = card.child(toolbar).child(render_diff_files(
            s,
            cx,
            &format!("{card_key}:body"),
            &inline_files,
            split,
            CARD_DIFF_ROW_CAP,
            380.0,
        ));
    }

    card
}

/// `FileViewCard`: transcript card for `show_file` tool calls.
pub fn view_file_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);

    let EntryKind::Tool {
        call_id,
        input,
        output,
        status,
        meta,
        ..
    } = &entry.kind
    else {
        return el().key(format!("file-card-empty:{}", entry.id));
    };

    let receipt = output_as_text(output.as_ref());
    let parsed = parse_file_receipt(&receipt);
    let running = *status == ToolStatus::Running;
    let is_error = *status == ToolStatus::Error;
    let is_interrupted = *status == ToolStatus::Interrupted;

    let path = parsed
        .path
        .clone()
        .or_else(|| json_str(input, &["path", "file_path", "file"]).map(str::to_owned))
        .unwrap_or_default();

    let title = parsed
        .title
        .clone()
        .or_else(|| json_str(input, &["title"]).map(str::to_owned))
        .or_else(|| {
            if path.is_empty() {
                None
            } else {
                Some(basename(&path).to_owned())
            }
        })
        .unwrap_or_else(|| "File".to_owned());

    let line = parsed.line.or_else(|| json_usize(input, &["line", "start_line", "startLine"]));
    let end_line = parsed
        .end_line
        .or_else(|| json_usize(input, &["end_line", "endLine"]));

    let highlight_lines = line.map(|start| {
        let end = end_line.unwrap_or(start).max(start);
        (start, end)
    });

    let tile_id = parsed
        .tile_id
        .clone()
        .or_else(|| json_str(meta, &["tileId", "tile_id"]).map(str::to_owned));
    let tile_open = tile_id
        .as_deref()
        .is_some_and(|id| is_tile_open(s, TileKind::File, id));

    let card_key = format!("file-card:{}:{}", ctx.session_id, entry.id);
    let preview_key = format!("file-preview:{}:{}", ctx.session_id, call_id);

    let content = json_str(meta, &["content", "text"])
        .or_else(|| json_str(input, &["content", "text"]))
        .or_else(|| {
            output
                .as_ref()
                .and_then(|v| json_str(v, &["content", "text"]))
        })
        .map(str::to_owned)
        .or_else(|| cached_file_text(&card_key));

    let lang = json_str(input, &["lang", "language"])
        .or_else(|| json_str(meta, &["lang", "language"]))
        .or_else(|| lang_from_path(&path));

    let has_inline = content.as_deref().is_some_and(|c| !c.is_empty());
    let default_open = has_inline && (ctx.compact || tile_id.is_none());
    let show_inline = has_inline && (default_open ^ s.ui.is_open(&preview_key));

    let path_label = format_path_range(&path, line, end_line);

    let mut actions = row().items_center().gap(4.0).shrink_by(0.0);

    if running {
        actions = actions.child(
            Spinner::new()
                .size(13.0)
                .color(t.fg_secondary)
                .essential(true)
                .build(&k),
        );
    }

    if has_inline {
        let pk = preview_key.clone();
        let preview_label = if show_inline { "Hide" } else { "Preview" };
        let preview_btn = button_with(
            cx,
            vec![
                icons::eye(12.0, t.fg_secondary),
                text(preview_label)
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{card_key}:preview"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(pk.clone());
        });
        actions = actions.child(preview_btn);
    } else if !running && !is_error && !path.is_empty() {
        let ck = card_key.clone();
        let sid = ctx.session_id.to_owned();
        let p_fetch = path.clone();
        let pk = preview_key.clone();
        let load_btn = button_with(
            cx,
            vec![
                icons::eye(12.0, t.fg_secondary),
                text("Load file")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ],
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("{card_key}:load-file"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            fetch_file_on_demand(s, ck.clone(), sid.clone(), p_fetch.clone());
            s.ui.set_open(pk.clone(), true);
            tx.instant();
        });
        actions = actions.child(load_btn);
    }

    if !running && !is_error && !path.is_empty() {
        let open_label = if tile_open {
            "Focus"
        } else if tile_id.is_some() {
            "Reopen"
        } else {
            "Open"
        };
        let open_icon = if tile_open {
            icons::eye(12.0, t.fg_primary)
        } else if tile_id.is_some() {
            icons::rotate_ccw(12.0, t.fg_primary)
        } else {
            icons::panel_right(12.0, t.fg_primary)
        };
        let sid = ctx.session_id.to_owned();
        let tile_key = tile_id.clone().unwrap_or_else(|| format!("file:{path}"));
        let title_for_open = title.clone();
        let props = json!({
            "path": path,
            "title": title,
            "line": line,
            "endLine": end_line,
            "lang": lang,
        });
        let open_btn = button_with(
            cx,
            vec![
                open_icon,
                text(open_label)
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_primary),
            ],
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("{card_key}:open"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            open_surface_tile(
                s,
                TileKind::File,
                &sid,
                Some(&tile_key),
                &title_for_open,
                props.clone(),
                None,
                tx,
            );
        });
        actions = actions.child(open_btn);
    }

    if !ctx.compact && !running && !is_error {
        if let Some(id) = tile_id.as_ref() {
            actions = actions.child(popout_button::view(s, cx, PopoutTarget::Tile(id.clone())));
        }
    }

    let mut title_col = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(title.clone())
            .font(text_xs(weight::MEDIUM))
            .color(t.fg_primary)
            .truncate(),
    );
    if !path_label.is_empty() {
        title_col = title_col.child(
            text(path_label)
                .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                .color(t.fg_tertiary)
                .truncate(),
        );
    }

    let header = row()
        .items_center()
        .gap(8.0)
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .child(icons::file_code(14.0, t.fg_tertiary).shrink_by(0.0))
        .child(title_col)
        .child(actions);

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .radius(t.radius_lg)
        .clip_rounded(t.radius_lg)
        .child(header);

    if is_error {
        let msg = first_non_empty_line(&receipt).unwrap_or("Failed to open file");
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .pb(8.0)
                .child(
                    text(msg.to_owned())
                        .font(text_xs(weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                ),
        );
    } else if is_interrupted {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .pb(8.0)
                .child(
                    text("Interrupted")
                        .font(text_xs(weight::NORMAL))
                        .color(t.warning),
                ),
        );
    }

    if show_inline {
        if let Some(body_text) = content.as_deref() {
            card = card.child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                    .child(view_file_body(
                        s,
                        cx,
                        &format!("{card_key}:body"),
                        &path,
                        body_text,
                        lang,
                        highlight_lines,
                    )),
            );
        }
    }

    card
}

/// `DiffBody`: unified or split diff body with syntax + word-change highlighting inside a bounded
/// horizontal+vertical scroll container (`w_full().min_w(0.0)` + `scroll_xy()`).
pub fn view_diff_body(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    before: &str,
    after: &str,
    path: &str,
    split: bool,
) -> El {
    let mut file = FileDiff::from_texts(path, before, after);
    pair_lines(&mut file.hunks);
    render_diff_files(s, cx, key, &[file], split, CARD_DIFF_ROW_CAP, 420.0)
}

/// `FileView`: syntax-highlighted source file with line numbers, optional `line..=end_line`
/// highlight band, copy action, and bounded horizontal+vertical scroll container.
pub fn view_file_body(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    path: &str,
    content: &str,
    lang: Option<&str>,
    highlight_lines: Option<(usize, usize)>,
) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);
    let syn_theme = SyntaxTheme::from_kit(&k);
    let highlighter = Highlighter::builtin();
    let effective_lang = lang.or_else(|| lang_from_path(path));

    let lines: Vec<&str> = if content.is_empty() {
        Vec::new()
    } else {
        content.split('\n').collect()
    };
    let line_count = lines.len();
    let digits = line_count.max(1).to_string().len();
    let gutter_w = (digits as f32 * 7.5 + 16.0).max(36.0);

    let copied_key = format!("file-copied:{key}");
    let copied = s.ui.is_open(&copied_key);
    let content_for_copy = content.to_owned();
    let ck = copied_key.clone();

    let copy_btn = button_with(
        cx,
        vec![
            if copied {
                icons::check(12.0, t.success)
            } else {
                icons::copy(12.0, t.fg_secondary)
            },
            text(if copied { "Copied" } else { "Copy" })
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(if copied { t.success } else { t.fg_secondary }),
        ],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("{key}:copy"))
            .has_svg(true),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        tx.copy(content_for_copy.clone());
        s.ui.open(ck.clone());
    });

    let mut header = row()
        .items_center()
        .gap(6.0)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(5.0)
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            text(if path.is_empty() {
                "Source".to_owned()
            } else {
                path.to_owned()
            })
            .font(text_xs_mono(weight::NORMAL))
            .color(t.fg_secondary)
            .truncate(),
        );

    if let Some(l) = effective_lang {
        header = header.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.bg_layer_2)
                .shrink_by(0.0)
                .child(
                    text(l)
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        );
    }

    header = header
        .child(spacer())
        .child(
            text(format!(
                "{line_count} {}",
                if line_count == 1 { "line" } else { "lines" }
            ))
            .font(text_px(11.0, 14.0, weight::NORMAL))
            .color(t.fg_tertiary)
            .shrink_by(0.0),
        )
        .child(copy_btn.shrink_by(0.0));

    let mono = text_px(12.0, 18.0, weight::NORMAL).family(t.font_mono);
    let gutter_style = text_px(11.0, 18.0, weight::NORMAL).family(t.font_mono);

    let mut body_rows = col().min_w(0.0).py(4.0);
    for (idx, line_str) in lines.iter().enumerate() {
        let lineno = idx + 1;
        let highlighted = highlight_lines.is_some_and(|(s_ln, e_ln)| lineno >= s_ln && lineno <= e_ln);

        let spans = highlighter.shared_spans(effective_lang, line_str, &syn_theme, 0);
        let code_el = if line_str.is_empty() {
            text(" ").font(mono).color(t.fg_primary)
        } else if spans.is_empty() {
            text(*line_str).font(mono).color(t.fg_primary).selectable(true)
        } else {
            rich_shared(*line_str, spans)
                .font(mono)
                .color(t.fg_primary)
                .selectable(true)
        };

        let mut gutter = row()
            .w(gutter_w)
            .shrink_by(0.0)
            .pr(8.0)
            .pl(if highlighted { 6.0 } else { 8.0 })
            .justify_end()
            .border_sides(
                [0.0, 1.0, 0.0, if highlighted { 2.0 } else { 0.0 }],
                if highlighted {
                    t.fg_accent
                } else {
                    t.border_subtle
                },
            )
            .child(
                text(lineno.to_string())
                    .font(gutter_style)
                    .color(if highlighted {
                        t.fg_accent
                    } else {
                        t.fg_tertiary
                    }),
            );

        if highlighted {
            gutter = gutter.fill(t.fg_accent.alpha(0.08));
        }

        let mut line_row = row()
            .key(format!("{key}:ln:{lineno}"))
            .items_start()
            .w_full()
            .min_w(0.0)
            .child(gutter)
            .child(el().pl(10.0).pr(12.0).child(code_el));

        if highlighted {
            line_row = line_row.fill(t.fg_accent.alpha(0.10));
        }

        body_rows = body_rows.child(line_row);
    }

    let scroller = col()
        .key(format!("{key}:scroll"))
        .w_full()
        .min_w(0.0)
        .max_h(360.0)
        .scroll_xy()
        .fill(t.background)
        .child(body_rows);

    col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .child(header)
        .child(scroller)
}

// ---------------------------------------------------------------------------
// Crate-internal helpers shared with `message_tool.rs` & `job_card.rs`
// ---------------------------------------------------------------------------

/// Port of `lib/editDiff.ts`: extract a structured diff from file-editing tools (`edit`, `write`,
/// `apply_patch`, etc.) for inline display in `PlainTool`.
pub(crate) fn tool_diff(name: &str, input: &Value) -> Option<ToolDiff> {
    let lower = name.to_ascii_lowercase();
    let short = lower.rsplit(':').next().unwrap_or(&lower);
    let short = short.rsplit('.').next().unwrap_or(short);

    match short {
        "edit" | "edit_file" | "replace_in_file" | "str_replace" | "str_replace_editor" => {
            let path = json_str(input, &["path", "file_path", "file", "target_file"])?.to_owned();
            let old = json_str(
                input,
                &["old_string", "old_str", "old", "oldText", "search", "before"],
            );
            let new = json_str(
                input,
                &[
                    "new_string",
                    "new_str",
                    "new",
                    "newText",
                    "replace",
                    "replacement",
                    "after",
                ],
            );
            if let (Some(before), Some(after)) = (old, new) {
                let mut f = FileDiff::from_texts(path.clone(), before, after);
                pair_lines(&mut f.hunks);
                let added = f.additions();
                let removed = f.deletions();
                return Some(ToolDiff {
                    path,
                    files: vec![f],
                    added,
                    removed,
                });
            }
            // Multi-edit arrays (`edits: [{ old_string, new_string }]`)
            if let Some(edits) = input.get("edits").and_then(Value::as_array) {
                let mut files = Vec::new();
                for edit in edits {
                    let b = json_str(edit, &["old_string", "old_str", "old", "before"])
                        .unwrap_or("");
                    let a = json_str(edit, &["new_string", "new_str", "new", "after"])
                        .unwrap_or("");
                    if !b.is_empty() || !a.is_empty() {
                        let mut f = FileDiff::from_texts(path.clone(), b, a);
                        pair_lines(&mut f.hunks);
                        files.push(f);
                    }
                }
                if !files.is_empty() {
                    let (added, removed) = sum_diff_stats(&files);
                    return Some(ToolDiff {
                        path,
                        files,
                        added,
                        removed,
                    });
                }
            }
            None
        }
        "write" | "write_file" | "create_file" => {
            let path = json_str(input, &["path", "file_path", "file", "target_file"])?.to_owned();
            let content = json_str(input, &["content", "contents", "text", "code"])?;
            let mut f = FileDiff::between(None, Some(path.clone()), "", content);
            pair_lines(&mut f.hunks);
            let added = f.additions();
            let removed = f.deletions();
            Some(ToolDiff {
                path,
                files: vec![f],
                added,
                removed,
            })
        }
        "apply_patch" | "patch" | "git_apply" => {
            let patch_text = json_str(input, &["patch", "diff", "input", "content"])?;
            let mut files = parse(patch_text);
            for f in &mut files {
                pair_lines(&mut f.hunks);
            }
            if files.is_empty() {
                return None;
            }
            let path = files
                .first()
                .map(|f| f.path().to_owned())
                .unwrap_or_default();
            let (added, removed) = sum_diff_stats(&files);
            Some(ToolDiff {
                path,
                files,
                added,
                removed,
            })
        }
        _ => None,
    }
}

/// Compact `+added −removed` stats pill (`DiffBody.tsx` `DiffStats`).
pub(crate) fn diff_stats_view(cx: &Cx<State>, added: usize, removed: usize) -> El {
    let t = theme::tok(cx);
    let style = text_px(11.0, 14.0, weight::MEDIUM).family(t.font_mono);
    let mut r = row().items_center().gap(4.0).shrink_by(0.0);
    if added > 0 {
        r = r.child(text(format!("+{added}")).font(style).color(t.success));
    }
    if removed > 0 {
        r = r.child(text(format!("\u{2212}{removed}")).font(style).color(t.danger));
    }
    r
}

/// Inline diff block rendered inside an expanded `PlainTool` (`DiffView.tsx`).
pub(crate) fn view_inline_edit_diff(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    diff: &ToolDiff,
) -> El {
    let t = theme::tok(cx);
    let split_key = format!("edit-diff-split:{key}");
    let split = s.ui.is_open(&split_key);

    let header = row()
        .items_center()
        .justify_between()
        .gap(8.0)
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(4.0)
        .fill(t.bg_layer_1)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .min_w(0.0)
                .grow(1.0)
                .child(
                    text(diff.path.clone())
                        .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                        .color(t.fg_secondary)
                        .truncate(),
                )
                .child(diff_stats_view(cx, diff.added, diff.removed)),
        )
        .child(diff_layout_toggle(s, cx, &split_key, split));

    col()
        .key(format!("inline-diff:{key}"))
        .w_full()
        .min_w(0.0)
        .border(1.0, t.border_subtle)
        .radius(t.radius_md)
        .clip_rounded(t.radius_md)
        .fill(t.background)
        .child(header)
        .child(render_diff_files(
            s,
            cx,
            &format!("inline-diff-body:{key}"),
            &diff.files,
            split,
            INLINE_DIFF_ROW_CAP,
            320.0,
        ))
}

/// Unified | Split segmented pill toggle (`DiffBody.tsx` `DiffLayoutToggle`).
pub(crate) fn diff_layout_toggle(
    _s: &State,
    cx: &mut Cx<State>,
    split_key: &str,
    split: bool,
) -> El {
    let t = theme::tok(cx);
    let k1 = split_key.to_owned();
    let k2 = split_key.to_owned();

    let make_seg = |label: &str, active: bool, seg_key: String| -> El {
        let mut btn = el()
            .key(seg_key)
            .px(7.0)
            .py(2.0)
            .radius(5.0)
            .role("button")
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(
                text(label)
                    .font(text_px(11.0, 14.0, if active { weight::MEDIUM } else { weight::NORMAL }))
                    .color(if active {
                        t.fg_primary
                    } else {
                        t.fg_tertiary
                    }),
            );
        if active {
            btn = btn.fill(t.background).border(1.0, t.border_subtle);
        } else {
            btn = btn.hover_fill(t.bg_layer_2);
        }
        btn
    };

    let unified_btn = make_seg("Unified", !split, format!("{split_key}:unified")).on_press(
        move |s: &mut State, _tx: &mut Tx| {
            s.ui.close(&k1);
        },
    );
    let split_btn = make_seg("Split", split, format!("{split_key}:split")).on_press(
        move |s: &mut State, _tx: &mut Tx| {
            s.ui.open(k2.clone());
        },
    );

    row()
        .items_center()
        .gap(2.0)
        .padding(2.0)
        .radius(7.0)
        .fill(t.bg_layer_2)
        .shrink_by(0.0)
        .child(unified_btn)
        .child(split_btn)
}

/// Syntax-highlighted code block shared across `PlainTool` `Source`, `CellCode`, and `JobCard`.
pub(crate) fn highlight_code_block(
    cx: &Cx<State>,
    code: &str,
    lang: Option<&str>,
    path: Option<&str>,
    style: TextStyle,
) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);
    let syn_theme = SyntaxTheme::from_kit(&k);
    let highlighter = Highlighter::builtin();
    let resolved_lang = lang.or_else(|| path.and_then(lang_from_path));

    let spans = highlighter.shared_spans(resolved_lang, code, &syn_theme, 0);
    if spans.is_empty() {
        text(code.to_owned())
            .font(style)
            .color(t.fg_primary)
            .selectable(true)
    } else {
        rich_shared(code.to_owned(), spans)
            .font(style)
            .color(t.fg_primary)
            .selectable(true)
    }
}

/// Language resolver mirroring `FileView.tsx` `LANGS` table + `rune_kit::syntax::lang_for_path`.
pub(crate) fn lang_from_path(path: &str) -> Option<&'static str> {
    if let Some(l) = lang_for_path(path) {
        return Some(l);
    }
    let name = basename(path);
    match name.to_ascii_lowercase().as_str() {
        "dockerfile" => return Some("dockerfile"),
        "makefile" | "gnumakefile" => return Some("makefile"),
        "cargo.lock" => return Some("toml"),
        _ => {}
    }
    let ext = name.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "ts" | "mts" | "cts" => Some("typescript"),
        "tsx" => Some("tsx"),
        "js" | "mjs" | "cjs" => Some("javascript"),
        "jsx" => Some("jsx"),
        "rs" => Some("rust"),
        "py" | "pyi" => Some("python"),
        "go" => Some("go"),
        "sh" | "bash" | "zsh" => Some("bash"),
        "json" | "jsonc" => Some("json"),
        "toml" => Some("toml"),
        "yaml" | "yml" => Some("yaml"),
        "md" | "mdx" => Some("markdown"),
        "css" | "scss" => Some("css"),
        "html" | "htm" | "xml" | "svg" => Some("html"),
        "sql" => Some("sql"),
        "c" | "h" => Some("c"),
        "cc" | "cpp" | "cxx" | "hpp" => Some("cpp"),
        "java" => Some("java"),
        "rb" => Some("ruby"),
        "swift" => Some("swift"),
        "kt" | "kts" => Some("kotlin"),
        "zig" => Some("zig"),
        "lua" => Some("lua"),
        "diff" | "patch" => Some("diff"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Diff rendering internals (Unified + Split + Word-change spans + Syntax)
// ---------------------------------------------------------------------------

fn render_diff_files(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    files: &[FileDiff],
    split: bool,
    row_cap: usize,
    max_h: f32,
) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);
    let syn_theme = SyntaxTheme::from_kit(&k);
    let highlighter = Highlighter::builtin();

    if files.is_empty() {
        return col()
            .key(key.to_owned())
            .w_full()
            .min_w(0.0)
            .px(12.0)
            .py(10.0)
            .child(
                text("No changes")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    let show_all_key = format!("diff-all:{key}");
    let show_all = s.ui.is_open(&show_all_key);
    let multi_file = files.len() > 1;

    let mut total_rows = 0usize;
    let mut truncated_rows = 0usize;
    let mut inner = col().min_w(0.0).w_full();

    for (fi, file) in files.iter().enumerate() {
        let fkey = format!("{key}:f:{fi}");
        let collapsed_key = format!("diff-file-closed:{fkey}");
        let collapsed = multi_file && s.ui.is_open(&collapsed_key);

        if multi_file {
            let ck = collapsed_key.clone();
            let chevron = icons::chevron_right(12.0, t.fg_tertiary)
                .rotate(if collapsed {
                    0.0
                } else {
                    std::f32::consts::FRAC_PI_2
                })
                .shrink_by(0.0);

            let file_hdr = row()
                .key(format!("{fkey}:hdr"))
                .items_center()
                .gap(6.0)
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(5.0)
                .fill(t.bg_layer_1)
                .hover_fill(t.bg_layer_2)
                .border_sides([if fi > 0 { 1.0 } else { 0.0 }, 0.0, 1.0, 0.0], t.border_subtle)
                .role("button")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    s.ui.toggle(ck.clone());
                })
                .child(chevron)
                .child(
                    text(file.path().to_owned())
                        .font(text_px(11.0, 14.0, weight::MEDIUM).family(t.font_mono))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(spacer())
                .child(diff_stats_view(cx, file.additions(), file.deletions()));

            inner = inner.child(file_hdr);
        }

        if collapsed {
            continue;
        }

        if file.binary {
            inner = inner.child(
                col()
                    .key(format!("{fkey}:bin"))
                    .px(12.0)
                    .py(8.0)
                    .child(
                        text("Binary file changed")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            );
            continue;
        }

        let lang = lang_from_path(file.path());

        for (hi, hunk) in file.hunks.iter().enumerate() {
            if !show_all && total_rows >= row_cap {
                truncated_rows += hunk.lines.len();
                continue;
            }
            let hkey = format!("{fkey}:h:{hi}");

            // Hunk header (`@@ -a,b +c,d @@ section`)
            let hunk_header = row()
                .key(format!("{hkey}:hdr"))
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(3.0)
                .fill(t.bg_layer_2.alpha(0.7))
                .border_sides([if hi > 0 { 1.0 } else { 0.0 }, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    text(hunk.header())
                        .font(text_px(11.0, 15.0, weight::NORMAL).family(t.font_mono))
                        .color(t.fg_tertiary)
                        .truncate(),
                );
            inner = inner.child(hunk_header);

            if split {
                let rows: Vec<SplitRow> = hunk.split_rows().collect();
                for (ri, sr) in rows.into_iter().enumerate() {
                    if !show_all && total_rows >= row_cap {
                        truncated_rows += 1;
                        continue;
                    }
                    total_rows += 1;
                    inner = inner.child(render_split_row(
                        &t,
                        &highlighter,
                        &syn_theme,
                        lang,
                        hunk,
                        sr,
                        &format!("{hkey}:sr:{ri}"),
                    ));
                }
            } else {
                for (li, line) in hunk.lines.iter().enumerate() {
                    if !show_all && total_rows >= row_cap {
                        truncated_rows += 1;
                        continue;
                    }
                    total_rows += 1;
                    inner = inner.child(render_unified_line(
                        &t,
                        &highlighter,
                        &syn_theme,
                        lang,
                        line,
                        &format!("{hkey}:ln:{li}"),
                    ));
                }
            }
        }
    }

    let scroller = col()
        .key(format!("{key}:scroll"))
        .w_full()
        .min_w(0.0)
        .max_h(max_h)
        .scroll_xy()
        .fill(t.background)
        .child(inner);

    let mut out = col().key(key.to_owned()).w_full().min_w(0.0).child(scroller);

    if truncated_rows > 0 {
        let sak = show_all_key.clone();
        let total = total_rows + truncated_rows;
        let more_btn = row()
            .key(format!("{key}:more"))
            .items_center()
            .justify_center()
            .w_full()
            .py(6.0)
            .fill(t.bg_layer_1)
            .hover_fill(t.bg_layer_2)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
            .role("button")
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.ui.open(sak.clone());
            })
            .child(
                text(format!(
                    "Show all {total} lines ({truncated_rows} more)"
                ))
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_accent),
            );
        out = out.child(more_btn);
    }

    out
}

fn render_unified_line(
    t: &Tok,
    highlighter: &Highlighter,
    syn_theme: &SyntaxTheme,
    lang: Option<&str>,
    line: &Line,
    key: &str,
) -> El {
    let (row_bg, word_bg, sign, sign_color) = match line.kind {
        LineKind::Added => (
            Some(t.success_bg),
            Some(t.success.alpha(0.24)),
            "+",
            t.success,
        ),
        LineKind::Removed => (
            Some(t.danger_bg),
            Some(t.danger.alpha(0.24)),
            "\u{2212}",
            t.danger,
        ),
        LineKind::Context => (None, None, " ", t.fg_tertiary),
    };

    let num_style = text_px(11.0, 18.0, weight::NORMAL).family(t.font_mono);
    let code_style = text_px(12.0, 18.0, weight::NORMAL).family(t.font_mono);

    let old_no = line.old.map(|n| n.to_string()).unwrap_or_default();
    let new_no = line.new.map(|n| n.to_string()).unwrap_or_default();

    let code_el = render_diff_line_text(
        t,
        highlighter,
        syn_theme,
        lang,
        &line.text,
        &line.changes,
        word_bg,
        code_style,
    );

    let mut r = row()
        .key(key.to_owned())
        .items_start()
        .w_full()
        .min_w(0.0)
        .child(
            row()
                .w(36.0)
                .shrink_by(0.0)
                .pr(6.0)
                .justify_end()
                .child(text(old_no).font(num_style).color(t.fg_tertiary)),
        )
        .child(
            row()
                .w(36.0)
                .shrink_by(0.0)
                .pr(6.0)
                .justify_end()
                .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle)
                .child(text(new_no).font(num_style).color(t.fg_tertiary)),
        )
        .child(
            el().w(16.0)
                .shrink_by(0.0)
                .pl(5.0)
                .child(text(sign).font(code_style).color(sign_color)),
        )
        .child(el().pr(12.0).child(code_el));

    if let Some(bg) = row_bg {
        r = r.fill(bg);
    }
    r
}

fn render_split_row(
    t: &Tok,
    highlighter: &Highlighter,
    syn_theme: &SyntaxTheme,
    lang: Option<&str>,
    hunk: &Hunk,
    sr: SplitRow,
    key: &str,
) -> El {
    let (left, right): (Option<&Line>, Option<&Line>) = match sr {
        SplitRow::Pair { del, add } => (hunk.lines.get(del), hunk.lines.get(add)),
        SplitRow::Line(i) => match hunk.lines.get(i) {
            Some(l) if l.kind == LineKind::Removed => (Some(l), None),
            Some(l) if l.kind == LineKind::Added => (None, Some(l)),
            Some(l) => (Some(l), Some(l)),
            None => (None, None),
        },
    };

    row()
        .key(key.to_owned())
        .items_start()
        .w_full()
        .min_w(0.0)
        .child(render_split_cell(
            t,
            highlighter,
            syn_theme,
            lang,
            left,
            true,
            &format!("{key}:l"),
        ))
        .child(
            el().w(1.0)
                .h_full()
                .shrink_by(0.0)
                .fill(t.border_subtle),
        )
        .child(render_split_cell(
            t,
            highlighter,
            syn_theme,
            lang,
            right,
            false,
            &format!("{key}:r"),
        ))
}

fn render_split_cell(
    t: &Tok,
    highlighter: &Highlighter,
    syn_theme: &SyntaxTheme,
    lang: Option<&str>,
    line: Option<&Line>,
    is_left: bool,
    key: &str,
) -> El {
    let num_style = text_px(11.0, 18.0, weight::NORMAL).family(t.font_mono);
    let code_style = text_px(12.0, 18.0, weight::NORMAL).family(t.font_mono);

    let Some(line) = line else {
        return row()
            .key(key.to_owned())
            .grow(1.0)
            .min_w(0.0)
            .fill(t.bg_layer_1.alpha(0.45))
            .child(el().w(34.0).shrink_by(0.0))
            .child(text(" ").font(code_style));
    };

    let (row_bg, word_bg, sign, sign_color, lineno) = match line.kind {
        LineKind::Added => (
            Some(t.success_bg),
            Some(t.success.alpha(0.24)),
            "+",
            t.success,
            line.new,
        ),
        LineKind::Removed => (
            Some(t.danger_bg),
            Some(t.danger.alpha(0.24)),
            "\u{2212}",
            t.danger,
            line.old,
        ),
        LineKind::Context => (
            None,
            None,
            " ",
            t.fg_tertiary,
            if is_left { line.old } else { line.new },
        ),
    };

    let code_el = render_diff_line_text(
        t,
        highlighter,
        syn_theme,
        lang,
        &line.text,
        &line.changes,
        word_bg,
        code_style,
    );

    let mut cell = row()
        .key(key.to_owned())
        .grow(1.0)
        .min_w(0.0)
        .items_start()
        .child(
            row()
                .w(34.0)
                .shrink_by(0.0)
                .pr(5.0)
                .justify_end()
                .border_sides([0.0, 1.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text(lineno.map(|n| n.to_string()).unwrap_or_default())
                        .font(num_style)
                        .color(t.fg_tertiary),
                ),
        )
        .child(
            el().w(14.0)
                .shrink_by(0.0)
                .pl(4.0)
                .child(text(sign).font(code_style).color(sign_color)),
        )
        .child(el().pr(8.0).min_w(0.0).child(code_el));

    if let Some(bg) = row_bg {
        cell = cell.fill(bg);
    }
    cell
}

#[allow(clippy::too_many_arguments)]
fn render_diff_line_text(
    t: &Tok,
    highlighter: &Highlighter,
    syn_theme: &SyntaxTheme,
    lang: Option<&str>,
    line_text: &str,
    changes: &[Range<usize>],
    word_bg: Option<Color>,
    style: TextStyle,
) -> El {
    if line_text.is_empty() {
        return text(" ").font(style).color(t.fg_primary);
    }

    let syn_spans = highlighter.shared_spans(lang, line_text, syn_theme, 0);

    if changes.is_empty() || word_bg.is_none() {
        if syn_spans.is_empty() {
            return text(line_text.to_owned())
                .font(style)
                .color(t.fg_primary)
                .selectable(true);
        }
        return rich_shared(line_text.to_owned(), syn_spans)
            .font(style)
            .color(t.fg_primary)
            .selectable(true);
    }

    let bg = word_bg.unwrap();
    let mut merged: Vec<Span> = Vec::with_capacity(syn_spans.len() + changes.len());
    merged.extend(syn_spans.iter().cloned());
    for range in changes {
        if range.start < range.end && range.end <= line_text.len() {
            let mut sp = Span::new(range.start, range.end);
            sp.bg = Some(bg);
            sp.bg_pad = 1.0;
            merged.push(sp);
        }
    }

    rich(line_text.to_owned(), merged)
        .font(style)
        .color(t.fg_primary)
        .selectable(true)
}

// ---------------------------------------------------------------------------
// Receipt & input parsing helpers
// ---------------------------------------------------------------------------

#[derive(Default)]
struct DiffReceipt {
    title: Option<String>,
    tile_id: Option<String>,
    spec: Option<Value>,
    file_count: Option<usize>,
    added: Option<usize>,
    removed: Option<usize>,
}

fn parse_diff_receipt(receipt: &str) -> DiffReceipt {
    let mut out = DiffReceipt::default();
    for line in receipt.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("diff view opened")
            .or_else(|| trimmed.strip_prefix("diff view reused"))
        {
            for part in rest.split('\u{00b7}') {
                let p = part.trim();
                if p.is_empty() {
                    continue;
                }
                if let Some(tile) = p.strip_prefix("tile ") {
                    out.tile_id = Some(tile.trim().to_owned());
                } else if out.title.is_none() {
                    out.title = Some(p.to_owned());
                }
            }
        } else if let Some(spec_str) = trimmed.strip_prefix("spec:") {
            if let Ok(v) = serde_json::from_str::<Value>(spec_str.trim()) {
                out.spec = Some(v);
            }
        } else {
            // Optional summary line like `3 files · +42 -11`
            for part in trimmed.split('\u{00b7}') {
                let p = part.trim();
                if let Some(n) = p
                    .strip_suffix(" files")
                    .or_else(|| p.strip_suffix(" file"))
                    .and_then(|s| s.trim().parse::<usize>().ok())
                {
                    out.file_count = Some(n);
                }
                for tok in p.split_whitespace() {
                    if let Some(a) = tok.strip_prefix('+').and_then(|s| s.parse::<usize>().ok()) {
                        out.added = Some(a);
                    } else if let Some(r) = tok
                        .strip_prefix('-')
                        .or_else(|| tok.strip_prefix('\u{2212}'))
                        .and_then(|s| s.parse::<usize>().ok())
                    {
                        out.removed = Some(r);
                    }
                }
            }
        }
    }
    out
}

fn extract_card_diff_files(
    input: &Value,
    output: Option<&Value>,
    meta: &Value,
    receipt: &DiffReceipt,
) -> Vec<FileDiff> {
    // 1. Unified patch string in meta, output, or input
    let patch = json_str(meta, &["patch", "diff", "unified"])
        .or_else(|| output.and_then(|v| json_str(v, &["patch", "diff", "unified"])))
        .or_else(|| json_str(input, &["patch", "diff", "unified"]));
    if let Some(p) = patch {
        let mut files = parse(p);
        for f in &mut files {
            pair_lines(&mut f.hunks);
        }
        if !files.is_empty() {
            return files;
        }
    }

    // 2. Explicit before/after pair in input or spec
    let spec_or_in = receipt.spec.as_ref().unwrap_or(input);
    let before = json_str(spec_or_in, &["before", "old", "oldText", "old_content"])
        .or_else(|| json_str(input, &["before", "old", "oldText", "old_content"]));
    let after = json_str(spec_or_in, &["after", "new", "newText", "new_content"])
        .or_else(|| json_str(input, &["after", "new", "newText", "new_content"]));
    if let (Some(b), Some(a)) = (before, after) {
        let path = json_str(spec_or_in, &["path", "file", "filename", "title"])
            .or_else(|| json_str(input, &["path", "file", "filename", "title"]))
            .unwrap_or("diff");
        let mut f = FileDiff::from_texts(path, b, a);
        pair_lines(&mut f.hunks);
        return vec![f];
    }

    // 3. Array of file diffs (`files: [{ path, before, after }]` or `[{ path, patch }]`)
    if let Some(arr) = meta
        .get("files")
        .or_else(|| input.get("files"))
        .and_then(Value::as_array)
    {
        let mut out = Vec::new();
        for item in arr {
            if let Some(p) = json_str(item, &["patch", "diff"]) {
                let mut parsed = parse(p);
                for f in &mut parsed {
                    pair_lines(&mut f.hunks);
                }
                out.extend(parsed);
            } else {
                let path = json_str(item, &["path", "newPath", "oldPath"]).unwrap_or("file");
                let b = json_str(item, &["before", "old", "oldText"]).unwrap_or("");
                let a = json_str(item, &["after", "new", "newText"]).unwrap_or("");
                if !b.is_empty() || !a.is_empty() {
                    let mut f = FileDiff::from_texts(path, b, a);
                    pair_lines(&mut f.hunks);
                    out.push(f);
                }
            }
        }
        return out;
    }

    Vec::new()
}

fn build_diff_tile_props(input: &Value, parsed: &DiffReceipt, title: &str) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("title".to_owned(), Value::String(title.to_owned()));
    if let Some(spec) = &parsed.spec {
        map.insert("spec".to_owned(), spec.clone());
    } else if let Some(spec) = input.get("spec") {
        map.insert("spec".to_owned(), spec.clone());
    } else {
        map.insert("spec".to_owned(), input.clone());
    }
    Value::Object(map)
}

#[derive(Default)]
struct FileReceipt {
    title: Option<String>,
    tile_id: Option<String>,
    path: Option<String>,
    line: Option<usize>,
    end_line: Option<usize>,
}

fn parse_file_receipt(receipt: &str) -> FileReceipt {
    let mut out = FileReceipt::default();
    for line in receipt.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("file view opened")
            .or_else(|| trimmed.strip_prefix("file view reused"))
        {
            for part in rest.split('\u{00b7}') {
                let p = part.trim();
                if p.is_empty() {
                    continue;
                }
                if let Some(tile) = p.strip_prefix("tile ") {
                    out.tile_id = Some(tile.trim().to_owned());
                } else if out.title.is_none() {
                    out.title = Some(p.to_owned());
                }
            }
        } else if let Some(path_part) = trimmed.strip_prefix("path:") {
            let raw = path_part.trim();
            if let Some((p, frag)) = raw.split_once('#') {
                out.path = Some(p.to_owned());
                parse_line_fragment(frag, &mut out.line, &mut out.end_line);
            } else {
                out.path = Some(raw.to_owned());
            }
        }
    }
    out
}

fn parse_line_fragment(frag: &str, line: &mut Option<usize>, end_line: &mut Option<usize>) {
    if let Some((a, b)) = frag.split_once('-') {
        *line = a
            .trim_start_matches(['L', 'l'])
            .parse::<usize>()
            .ok();
        *end_line = b
            .trim_start_matches(['L', 'l'])
            .parse::<usize>()
            .ok();
    } else {
        *line = frag
            .trim_start_matches(['L', 'l'])
            .parse::<usize>()
            .ok();
    }
}

fn format_path_range(path: &str, line: Option<usize>, end_line: Option<usize>) -> String {
    if path.is_empty() {
        return String::new();
    }
    match (line, end_line) {
        (Some(s), Some(e)) if e > s => format!("{path}:{s}-{e}"),
        (Some(s), _) => format!("{path}:{s}"),
        _ => path.to_owned(),
    }
}

fn sum_diff_stats(files: &[FileDiff]) -> (usize, usize) {
    let mut added = 0usize;
    let mut removed = 0usize;
    for f in files {
        added += f.additions();
        removed += f.deletions();
    }
    (added, removed)
}

fn is_tile_open(s: &State, kind: TileKind, tile_id: &str) -> bool {
    if s.panes.tiles.contains_key(tile_id) {
        return true;
    }
    s.panes
        .tiles
        .values()
        .any(|rec| rec.kind == kind && (rec.id == tile_id || rec.key == tile_id))
}

pub(crate) fn output_as_text(output: Option<&Value>) -> String {
    match output {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(map)) => {
            if let Some(s) = map.get("text").and_then(Value::as_str) {
                s.to_owned()
            } else if let Some(s) = map.get("output").and_then(Value::as_str) {
                s.to_owned()
            } else if let Some(s) = map.get("error").and_then(Value::as_str) {
                s.to_owned()
            } else {
                serde_json::to_string_pretty(&Value::Object(map.clone())).unwrap_or_default()
            }
        }
        Some(other) => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

pub(crate) fn json_str<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    let obj = v.as_object()?;
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str) {
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn json_usize(v: &Value, keys: &[&str]) -> Option<usize> {
    let obj = v.as_object()?;
    for k in keys {
        if let Some(n) = obj.get(*k).and_then(Value::as_u64) {
            return usize::try_from(n).ok();
        }
    }
    None
}

fn first_non_empty_line(s: &str) -> Option<&str> {
    s.lines().map(str::trim).find(|l| !l.is_empty())
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}
