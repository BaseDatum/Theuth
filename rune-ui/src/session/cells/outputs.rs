//! Cell outputs router (`ResultCard`, `Outputs`, `ansi-output` via `rune_kit::ansi_log`,
//! `image-output`, `json-output`, `traceback-output`, `InputLine`).
//! Lane: `session-cells`.
//! React sources: `crates/desktop/ui/src/components/cells/{Outputs,ResultCard}.tsx` and
//! `crates/desktop/ui/src/components/cells/vendor/nteract/outputs/*`.

#![allow(dead_code, unused_variables)]

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Bound;
use std::sync::{Arc, Mutex, OnceLock};

use rune::{
    Cursor, Cx, El, Key, KeyEvent, LoopSpec, SurfaceFit, TextStyle, Tx, col, el, row, spacer, text,
};
use rune_kit::{AnsiLog, AnsiLogView, AnsiPalette, Markdown};

use crate::app::State;
use crate::icons;
use crate::session::cells::store::{self, OutputFileCache};
use crate::session::surface::parse::{hash_json_value, str_hash};
use crate::session::{CardCtx, Entry, EntryKind};
use crate::theme::{font, radius, text_px, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit::kit;
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, InputProps, button_with, input_with};
use crate::web::{WebEvent, WebHeight, WebSandbox, WebSource, WebSpec, web_view};
use crate::wire::types::{CellOutput, InputPrompt, KernelSpec};

/// Default MIME type priority order (`mime-priority.ts`).
pub const DEFAULT_PRIORITY: &[&str] = &[
    "text/html",
    "image/svg+xml",
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/bmp",
    "text/markdown",
    "application/json",
    "text/plain",
];

const STREAM_PREVIEW_LINE_LIMIT: usize = 160;
const STREAM_PREVIEW_CHAR_LIMIT: usize = 24_000;
const STREAM_PREVIEW_HEAD_LINES: usize = 7;
const STREAM_PREVIEW_TAIL_LINES: usize = 20;

const DEFAULT_OUTPUT_MAX_H: f32 = 280.0;
const EXPANDED_OUTPUT_MAX_H: f32 = 560.0;

// Thread-safe decode cache for inline base64/SVG images so `view_outputs(&State, ...)` never
// re-decodes raster/SVG pixels on every frame.
static INLINE_IMAGE_CACHE: OnceLock<Mutex<BTreeMap<u64, OutputFileCache>>> = OnceLock::new();

fn inline_image_cached(mime: &str, payload: &str) -> OutputFileCache {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    mime.hash(&mut hasher);
    payload.hash(&mut hasher);
    let key = hasher.finish();

    let map = INLINE_IMAGE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Ok(guard) = map.lock() {
        if let Some(hit) = guard.get(&key) {
            return hit.clone();
        }
    }
    let decoded = store::decode_image_from_b64(payload, mime);
    if let Ok(mut guard) = map.lock() {
        if guard.len() > 64 {
            guard.clear();
        }
        guard.insert(key, decoded.clone());
    }
    decoded
}

/// Check whether a MIME type is preview-only (`text/llm+plain` is agent-only).
pub fn is_preview_only_mime(mime: &str) -> bool {
    mime == "text/llm+plain"
}

/// Security allowlist matching `safe-mime-types.ts`.
pub fn is_safe_for_main_dom(mime: &str) -> bool {
    matches!(
        mime,
        "text/plain"
            | "image/png"
            | "image/jpeg"
            | "image/gif"
            | "image/webp"
            | "image/bmp"
            | "application/json"
            | "application/vnd.nteract.traceback+json"
    )
}

/// Select the highest-priority renderable MIME key from a Jupyter/nbformat bundle.
pub fn select_mime_type(data: &BTreeMap<String, serde_json::Value>) -> Option<String> {
    if data.contains_key("application/vnd.nteract.traceback+json")
        && !data["application/vnd.nteract.traceback+json"].is_null()
    {
        return Some("application/vnd.nteract.traceback+json".to_string());
    }
    for &mime in DEFAULT_PRIORITY {
        if let Some(v) = data.get(mime) {
            if !is_preview_only_mime(mime) && !v.is_null() {
                return Some(mime.to_string());
            }
        }
    }
    data.iter()
        .find(|(k, v)| !is_preview_only_mime(k) && !v.is_null())
        .map(|(k, _)| k.clone())
}

/// Build an `AnsiPalette` mapped directly to theuth's `--ansi-*` tokens (`theme.rs`).
pub fn theuth_ansi_palette(cx: &Cx<State>, is_stderr: bool) -> AnsiPalette {
    let t = tok(cx);
    let k = kit(cx);
    let colors = [
        t.ansi_black,
        t.ansi_red,
        t.ansi_green,
        t.ansi_yellow,
        t.ansi_blue,
        t.ansi_magenta,
        t.ansi_cyan,
        t.ansi_white,
        t.ansi_bright_black,
        t.ansi_bright_red,
        t.ansi_bright_green,
        t.ansi_bright_yellow,
        t.ansi_bright_blue,
        t.ansi_bright_magenta,
        t.ansi_bright_cyan,
        t.ansi_bright_white,
    ];
    let default_fg = if is_stderr {
        t.destructive
    } else {
        t.fg_primary
    };
    AnsiPalette::from_kit(&k)
        .with_colors(colors)
        .with_default_fg(default_fg)
        .with_default_bg(rune::Color::TRANSPARENT)
}

// ============================================================================
// Frozen Seam 1: ResultCard (`ResultCard.tsx`)
// ============================================================================

/// Render a `CellResult` transcript entry (`theuth read · <lang/title> · <status> · <secs>`),
/// plus an expandable output preview if structured outputs are attached to the entry.
pub fn view_result_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = tok(cx);
    let (run_id, lang, status, outputs, duration_ms) = match &entry.kind {
        EntryKind::CellResult {
            run_id,
            lang,
            status,
            outputs,
            duration_ms,
        } => (
            run_id.as_str(),
            lang.as_str(),
            status.as_str(),
            outputs.as_slice(),
            *duration_ms,
        ),
        _ => ("", "", "", &[][..], None),
    };

    let mut parts: Vec<String> = Vec::new();
    if !lang.is_empty() {
        parts.push(store::short_label(lang));
    }
    if !status.is_empty() {
        parts.push(status.to_string());
    }
    if let Some(ms) = duration_ms {
        parts.push(store::duration(ms as f64 / 1000.0));
    }

    let detail = parts.join(" · ");
    let toggle_key = format!("result-card:{}:{}", ctx.session_id, entry.id);
    let has_outputs = !outputs.is_empty()
        || s.session
            .cells
            .run_outputs
            .get(run_id)
            .is_some_and(|c| c.data.as_ref().is_some_and(|d| !d.outputs.is_empty()));
    let expanded = s.session.cells.disclosed(&toggle_key, false);

    let mut header = row()
        .key(format!("rc-hdr-{}", entry.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .py(2.0)
        .child(icons::eye(12.0, t.fg_tertiary))
        .child(
            text("theuth read")
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        );

    if !detail.is_empty() {
        header = header
            .child(
                text("·")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary.alpha(0.6))
                    .shrink_by(0.0),
            )
            .child(
                text(detail)
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .truncate()
                    .min_w(0.0),
            );
    }

    if has_outputs {
        let tk = toggle_key.clone();
        let rid = run_id.to_string();
        header = header.child(spacer()).child(
            row()
                .key(format!("rc-tog-{}", entry.id))
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2.alpha(0.5))
                .child(
                    text(if expanded { "Hide" } else { "Output" })
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                )
                .child(if expanded {
                    icons::chevron_down(12.0, t.fg_tertiary)
                } else {
                    icons::chevron_right(12.0, t.fg_tertiary)
                })
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    let now_open = s.session.cells.toggle_disclosure(tk.clone(), false);
                    if now_open && !rid.is_empty() && !s.session.cells.run_outputs.contains_key(&rid) {
                        store::fetch_run_output(s, rid.clone());
                    }
                }),
        );
    }

    let mut root = col()
        .key(format!("result-card-{}", entry.id))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(header);

    if expanded && has_outputs {
        let body = if !outputs.is_empty() {
            view_outputs(s, cx, &format!("rc-out-{}", entry.id), outputs)
        } else if let Some(cache) = s.session.cells.run_outputs.get(run_id) {
            if let Some(got) = &cache.data {
                view_cell_outputs(
                    s,
                    cx,
                    &format!("rc-out-{}", entry.id),
                    run_id,
                    &got.outputs,
                    got.total_lines,
                    got.truncated,
                )
            } else {
                el()
            }
        } else {
            el()
        };
        root = root.child(
            col()
                .w_full()
                .min_w(0.0)
                .radius(radius::MD)
                .border(1.0, t.border_subtle)
                .fill(t.bg_layer_1)
                .padding(8.0)
                .child(body),
        );
    }

    root
}

// ============================================================================
// Frozen Seam 2: Untyped JSON outputs router (`view_outputs`)
// ============================================================================

const OUTPUTS_PARSE_CACHE_CAP: usize = 128;

struct OutputsParseEntry {
    hash: u64,
    len: usize,
    raw: Vec<serde_json::Value>,
    parsed: Arc<Vec<CellOutput>>,
}

thread_local! {
    static OUTPUTS_PARSE_CACHE: RefCell<VecDeque<OutputsParseEntry>> = const { RefCell::new(VecDeque::new()) };
}

fn outputs_slice_hash(outputs: &[serde_json::Value]) -> u64 {
    let mut h = DefaultHasher::new();
    outputs.len().hash(&mut h);
    for v in outputs {
        hash_json_value(v, &mut h);
    }
    h.finish()
}

fn parse_untyped_outputs(outputs: &[serde_json::Value]) -> Vec<CellOutput> {
    let mut parsed: Vec<CellOutput> = Vec::with_capacity(outputs.len());
    for val in outputs {
        if let Ok(typed) = serde_json::from_value::<CellOutput>(val.clone()) {
            parsed.push(typed);
        } else if let Some(obj) = val.as_object() {
            // Friendly fallback for lightweight fixture JSON shapes (e.g. s3-scenes fixtures).
            if let Some(t) = obj.get("text").and_then(|v| v.as_str()) {
                let name = obj
                    .get("name")
                    .or_else(|| obj.get("stream"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("stdout")
                    .to_string();
                parsed.push(CellOutput::Stream {
                    name,
                    text: t.to_string(),
                });
            } else if let Some(data_obj) = obj.get("data").and_then(|v| v.as_object()) {
                let map: BTreeMap<String, serde_json::Value> = data_obj
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                parsed.push(CellOutput::DisplayData {
                    data: map,
                    metadata: obj
                        .get("metadata")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                });
            } else if let Some(ename) = obj.get("ename").and_then(|v| v.as_str()) {
                let evalue = obj
                    .get("evalue")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let traceback = obj
                    .get("traceback")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                parsed.push(CellOutput::Error {
                    ename: ename.to_string(),
                    evalue,
                    traceback,
                });
            } else if let Some(mime) = obj.get("mime").and_then(|v| v.as_str()) {
                let mut map = BTreeMap::new();
                if let Some(d) = obj.get("value").or_else(|| obj.get("content")) {
                    map.insert(mime.to_string(), d.clone());
                }
                parsed.push(CellOutput::DisplayData {
                    data: map,
                    metadata: serde_json::Value::Null,
                });
            } else {
                let mut map = BTreeMap::new();
                map.insert("application/json".to_string(), val.clone());
                parsed.push(CellOutput::DisplayData {
                    data: map,
                    metadata: serde_json::Value::Null,
                });
            }
        } else if let Some(str_val) = val.as_str() {
            parsed.push(CellOutput::Stream {
                name: "stdout".to_string(),
                text: str_val.to_string(),
            });
        }
    }
    parsed
}

fn parse_untyped_outputs_cached(outputs: &[serde_json::Value]) -> Arc<Vec<CellOutput>> {
    let hash = outputs_slice_hash(outputs);
    let len = outputs.len();
    OUTPUTS_PARSE_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(pos) = cache
            .iter()
            .position(|e| e.hash == hash && e.len == len && e.raw.as_slice() == outputs)
        {
            let entry = cache.remove(pos).expect("valid cache index");
            let parsed = entry.parsed.clone();
            cache.push_back(entry);
            return parsed;
        }
        let parsed = Arc::new(parse_untyped_outputs(outputs));
        if cache.len() >= OUTPUTS_PARSE_CACHE_CAP {
            cache.pop_front();
        }
        cache.push_back(OutputsParseEntry {
            hash,
            len,
            raw: outputs.to_vec(),
            parsed: parsed.clone(),
        });
        parsed
    })
}

fn cell_output_hash(out: &CellOutput) -> u64 {
    let mut h = DefaultHasher::new();
    match out {
        CellOutput::Stream { name, text } => {
            0u8.hash(&mut h);
            name.hash(&mut h);
            text.hash(&mut h);
        }
        CellOutput::DisplayData { data, metadata } => {
            1u8.hash(&mut h);
            data.len().hash(&mut h);
            for (k, v) in data {
                k.hash(&mut h);
                hash_json_value(v, &mut h);
            }
            hash_json_value(metadata, &mut h);
        }
        CellOutput::ExecuteResult {
            data,
            execution_count,
            metadata,
        } => {
            2u8.hash(&mut h);
            execution_count.hash(&mut h);
            data.len().hash(&mut h);
            for (k, v) in data {
                k.hash(&mut h);
                hash_json_value(v, &mut h);
            }
            hash_json_value(metadata, &mut h);
        }
        CellOutput::Error {
            ename,
            evalue,
            traceback,
        } => {
            3u8.hash(&mut h);
            ename.hash(&mut h);
            evalue.hash(&mut h);
            traceback.hash(&mut h);
        }
    }
    h.finish()
}

fn disclosures_hash_for_prefix(map: &BTreeMap<String, bool>, prefix: &str) -> u64 {
    let mut h = DefaultHasher::new();
    for (k, v) in map.range::<str, _>((Bound::Included(prefix), Bound::Unbounded)) {
        if !k.starts_with(prefix) {
            break;
        }
        k.hash(&mut h);
        v.hash(&mut h);
    }
    h.finish()
}

fn output_file_state_hash(s: &State, run_id: &str, out: &CellOutput) -> u64 {
    let data = match out {
        CellOutput::DisplayData { data, .. } | CellOutput::ExecuteResult { data, .. } => data,
        _ => return 0,
    };
    let Some(mime) = select_mime_type(data) else {
        return 0;
    };
    if !matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp" | "image/svg+xml"
    ) {
        return 0;
    }
    let Some(val) = data.get(&mime) else {
        return 0;
    };
    let filename = if let Some(raw) = val.as_str() {
        extract_cell_file_ref(raw)
    } else {
        extract_cell_file_ref(&value_as_text(val))
    };
    let Some(filename) = filename else {
        return 0;
    };
    let cache_key = format!("{run_id}/{filename}");
    let mut h = DefaultHasher::new();
    match s.session.cells.output_files.get(&cache_key) {
        None => 0u8.hash(&mut h),
        Some(OutputFileCache::Loading) => 1u8.hash(&mut h),
        Some(OutputFileCache::Ready { width, height, .. }) => {
            2u8.hash(&mut h);
            width.hash(&mut h);
            height.hash(&mut h);
        }
        Some(OutputFileCache::Failed(err)) => {
            3u8.hash(&mut h);
            err.hash(&mut h);
        }
    }
    h.finish()
}

/// Route an untyped slice of nbformat `serde_json::Value` outputs through the MIME router.
pub fn view_outputs(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    outputs: &[serde_json::Value],
) -> El {
    if outputs.is_empty() {
        return el().key(format!("{key}-empty"));
    }
    let parsed = parse_untyped_outputs_cached(outputs);
    view_cell_outputs(s, cx, key, "", &parsed, None, false)
}

// ============================================================================
// Typed Outputs Router (`Outputs.tsx` + `OutputArea.tsx` + `media-router.tsx`)
// ============================================================================

/// Render typed nbformat `CellOutput`s with truncation pagination, ANSI stream folding,
/// images, interactive JSON trees, and structured Python/JS tracebacks.
pub fn view_cell_outputs(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    run_id: &str,
    outputs: &[CellOutput],
    total_lines: Option<u64>,
    truncated: bool,
) -> El {
    let t = tok(cx);
    if outputs.is_empty() {
        return el().key(format!("{key}-empty"));
    }

    let dark = cx.system_dark();
    let expand_h_key = format!("{key}:expand-h");
    let expanded_h = s.session.cells.disclosed(&expand_h_key, false);
    let max_h = if expanded_h {
        EXPANDED_OUTPUT_MAX_H
    } else {
        DEFAULT_OUTPUT_MAX_H
    };

    let show_all_key = format!("{key}:show-all");
    let showing_all = s.session.cells.disclosed(&show_all_key, false);
    let run_cache = if !run_id.is_empty() {
        s.session.cells.run_outputs.get(run_id)
    } else {
        None
    };

    let mut stack = col()
        .key(format!("{key}-outputs"))
        .w_full()
        .min_w(0.0)
        .gap(6.0);

    // Stream-only tail truncation banner (`Outputs.tsx`: "Showing last N of M lines — Show all").
    let stream_only = outputs
        .iter()
        .all(|o| matches!(o, CellOutput::Stream { .. }));
    if truncated && stream_only && !run_id.is_empty() {
        let shown_lines: usize = outputs
            .iter()
            .filter_map(|o| match o {
                CellOutput::Stream { text, .. } => Some(text.lines().count()),
                _ => None,
            })
            .sum();
        let total_str = total_lines
            .map(|n| n.to_string())
            .unwrap_or_else(|| "more".to_string());
        let loading_more = run_cache.is_some_and(|c| c.loading_more);
        let has_next = run_cache.is_some_and(|c| c.full_next_offset.is_some());
        let next_offset = run_cache.and_then(|c| c.full_next_offset).unwrap_or(0);

        let mut banner = row()
            .key(format!("{key}-trunc-banner"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(8.0)
            .py(4.0)
            .radius(radius::SM)
            .fill(t.bg_layer_2.alpha(0.45))
            .child(
                text(if showing_all {
                    format!("Showing full output ({total_str} lines)")
                } else {
                    format!("Showing last {shown_lines} of {total_str} lines")
                })
                .font(text_px(11.0, 15.0, weight::NORMAL))
                .color(t.fg_secondary)
                .truncate()
                .min_w(0.0),
            )
            .child(spacer());

        let sa_key = show_all_key.clone();
        let rid = run_id.to_string();
        banner = banner.child(
            button_with(
                cx,
                if loading_more {
                    "Loading…"
                } else if showing_all {
                    "Show tail"
                } else {
                    "Show all"
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-show-all-btn"))
                    .disabled(loading_more),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let now_all = s.session.cells.toggle_disclosure(sa_key.clone(), false);
                if now_all {
                    let already_loaded = s
                        .session
                        .cells
                        .run_outputs
                        .get(&rid)
                        .and_then(|c| c.full_text.as_ref())
                        .is_some();
                    if !already_loaded {
                        store::fetch_full_output(s, rid.clone(), 0);
                    }
                }
            }),
        );

        if showing_all && has_next {
            let rid2 = run_id.to_string();
            banner = banner.child(
                button_with(
                    cx,
                    "Load more",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("{key}-load-more-btn"))
                        .disabled(loading_more),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    store::fetch_full_output(s, rid2.clone(), next_offset);
                }),
            );
        }

        let eh_key = expand_h_key.clone();
        banner = banner.child(
            button_with(
                cx,
                if expanded_h { "Compact" } else { "Expand" },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-expand-h-btn")),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.session.cells.toggle_disclosure(eh_key.clone(), false);
            }),
        );

        stack = stack.child(banner);

        if showing_all {
            if let Some(full) = run_cache.and_then(|c| c.full_text.as_deref()) {
                let full_el = rune::memo(
                    format!("{key}-full-ansi:memo"),
                    (str_hash(full), full.len(), max_h.to_bits(), dark),
                    || {
                        col().w_full().min_w(0.0).child(view_ansi_block(
                            cx,
                            &format!("{key}-full-ansi"),
                            full,
                            false,
                            Some(max_h),
                        ))
                    },
                );
                stack = stack.child(full_el);
                return stack;
            }
        }
    }

    let is_shell_run = run_cache
        .and_then(|c| c.data.as_ref())
        .is_some_and(|d| matches!(d.run.kernel.spec, KernelSpec::Shell { .. }));

    for (idx, out) in outputs.iter().enumerate() {
        let item_key = format!("{key}:out:{idx}");
        let has_html_mime = match out {
            CellOutput::DisplayData { data, .. } | CellOutput::ExecuteResult { data, .. } => {
                data.contains_key("text/html")
            }
            _ => false,
        };
        let item = if has_html_mime {
            // `text/html` mounts a live `WKWebView` via `crate::web::web_view` whose measured
            // height, loading state, and console errors update asynchronously; build directly
            // without a static memo wrapper so height/error updates always take effect.
            match out {
                CellOutput::DisplayData { data, .. } => {
                    view_mime_bundle(s, cx, &item_key, run_id, data, Some(max_h))
                }
                CellOutput::ExecuteResult {
                    data,
                    execution_count,
                    ..
                } => col()
                    .key(format!("{item_key}-exec"))
                    .w_full()
                    .min_w(0.0)
                    .gap(4.0)
                    .child(
                        text(format!("Out[{execution_count}]:"))
                            .font(text_px(11.0, 14.0, weight::MEDIUM).family(font::MONO))
                            .color(t.fg_tertiary),
                    )
                    .child(view_mime_bundle(s, cx, &item_key, run_id, data, Some(max_h))),
                _ => unreachable!(),
            }
        } else {
            let disc_prefix = format!("{item_key}:");
            let version = (
                dark,
                is_shell_run,
                max_h.to_bits(),
                str_hash(run_id),
                cell_output_hash(out),
                disclosures_hash_for_prefix(&s.session.cells.disclosures, &disc_prefix),
                s.session.cells.selected_tb_frame.get(&item_key).copied(),
                s.session.cells.is_copied(&format!("{item_key}:tb-copy")),
                output_file_state_hash(s, run_id, out),
            );
            rune::memo(format!("{item_key}:memo"), version, || {
                let t = tok(cx);
                let child = match out {
                    CellOutput::Stream { name, text: body } => {
                        let is_stderr = name == "stderr";
                        if is_shell_run {
                            let trimmed = trim_blank_tail(body);
                            view_ansi_stream(s, cx, &item_key, &trimmed, is_stderr, Some(max_h))
                        } else {
                            view_ansi_stream(s, cx, &item_key, body, is_stderr, Some(max_h))
                        }
                    }
                    CellOutput::DisplayData { data, .. } => {
                        view_mime_bundle(s, cx, &item_key, run_id, data, Some(max_h))
                    }
                    CellOutput::ExecuteResult {
                        data,
                        execution_count,
                        ..
                    } => col()
                        .key(format!("{item_key}-exec"))
                        .w_full()
                        .min_w(0.0)
                        .gap(4.0)
                        .child(
                            text(format!("Out[{execution_count}]:"))
                                .font(text_px(11.0, 14.0, weight::MEDIUM).family(font::MONO))
                                .color(t.fg_tertiary),
                        )
                        .child(view_mime_bundle(s, cx, &item_key, run_id, data, Some(max_h))),
                    CellOutput::Error {
                        ename,
                        evalue,
                        traceback,
                    } => {
                        let payload = classic_traceback_to_payload(ename, evalue, traceback);
                        view_traceback(s, cx, &item_key, &payload)
                    }
                };
                col().w_full().min_w(0.0).child(child)
            })
        };
        stack = stack.child(item);
    }

    stack
}

// ============================================================================
// ANSI Stream & Bounded AnsiLogView (`ansi-output.tsx`)
// ============================================================================

/// Trim trailing blank lines (spaces/tabs and empty SGR sequences) from a finished shell stream,
/// preserving any trailing ANSI SGR sequences (`Cell.tsx::trimBlankTail`).
pub fn trim_blank_tail(text: &str) -> String {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let mut popped_sgr: Vec<String> = Vec::new();
    while lines.len() > 1 {
        let last = lines[lines.len() - 1];
        let last_no_cr = last.strip_suffix('\r').unwrap_or(last);
        if is_blank_or_sgr_only(last_no_cr) {
            let mut line_sgr = String::new();
            extract_sgr_sequences(last_no_cr, &mut line_sgr);
            if !line_sgr.is_empty() {
                popped_sgr.push(line_sgr);
            }
            lines.pop();
        } else {
            break;
        }
    }
    let mut out = lines.join("\n");
    for sgr in popped_sgr.into_iter().rev() {
        out.push_str(&sgr);
    }
    out
}

fn is_blank_or_sgr_only(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b' ' | b'\t' | b'\r' => i += 1,
            0x1b if i + 1 < bytes.len() && bytes[i + 1] == b'[' => {
                i += 2;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b';') {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'm' {
                    i += 1;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn extract_sgr_sequences(line: &str, dst: &mut String) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let start = i;
            i += 2;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b';') {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'm' {
                i += 1;
                dst.push_str(&line[start..i]);
                continue;
            }
        }
        i += 1;
    }
}

/// Strip backspace overwrite pairs (`X\x08`) and residual OSC sequences before passing to `AnsiLog`.
fn sanitize_ansi(input: &str) -> String {
    // Handle carriage return overwrites (`\r` not followed by `\n`) and `\x08` backspaces.
    let mut lines_out: Vec<String> = Vec::new();
    for raw_line in input.split('\n') {
        let trimmed_cr = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let effective = trimmed_cr.rsplit('\r').next().unwrap_or(trimmed_cr);
        let mut chars: Vec<char> = Vec::with_capacity(effective.len());
        for ch in effective.chars() {
            if ch == '\x08' {
                chars.pop();
            } else {
                chars.push(ch);
            }
        }
        lines_out.push(chars.into_iter().collect());
    }
    lines_out.join("\n")
}

/// Render ANSI text through `rune_kit::AnsiLogView` bounded strictly inside `w_full().min_w(0.0)`.
pub fn view_ansi_block(
    cx: &mut Cx<State>,
    key: &str,
    body: &str,
    is_stderr: bool,
    max_height: Option<f32>,
) -> El {
    if body.is_empty() {
        return el().key(format!("{key}-empty"));
    }
    let k = kit(cx);
    let palette = theuth_ansi_palette(cx, is_stderr);
    let cleaned = sanitize_ansi(body);
    let log = AnsiLog::parse(&cleaned);
    let style = TextStyle::new(12.5, weight::NORMAL)
        .lh(18.0)
        .family(font::MONO);

    let mut view = AnsiLogView::new(&log)
        .style(style)
        .palette(palette)
        .wrap(false)
        .selectable(true)
        .plain()
        .pad_x(8.0)
        .pad_y(4.0);
    if let Some(mh) = max_height {
        view = view.max_height(mh);
    }

    col()
        .key(format!("{key}-ansi-box"))
        .w_full()
        .min_w(0.0)
        .child(view.build(&k))
}

fn format_bytes(chars: usize) -> String {
    if chars < 1024 {
        format!("{chars} B")
    } else if chars < 1024 * 1024 {
        format!("{:.1} KB", chars as f64 / 1024.0)
    } else {
        format!("{:.1} MB", chars as f64 / (1024.0 * 1024.0))
    }
}

/// Port of `AnsiStreamOutput` (`ansi-output.tsx`): folds >160 lines / >24 KB into head 7 + tail 20.
fn view_ansi_stream(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    body: &str,
    is_stderr: bool,
    max_height: Option<f32>,
) -> El {
    let t = tok(cx);
    let lines: Vec<&str> = body.lines().collect();
    let line_count = lines.len();
    let can_fold = line_count > STREAM_PREVIEW_HEAD_LINES + STREAM_PREVIEW_TAIL_LINES;
    let is_long =
        can_fold && (line_count > STREAM_PREVIEW_LINE_LIMIT || body.len() > STREAM_PREVIEW_CHAR_LIMIT);

    if !is_long {
        return view_ansi_block(cx, key, body, is_stderr, max_height);
    }

    let disc_key = format!("{key}:stream-expanded");
    let expanded = s.session.cells.disclosed(&disc_key, false);
    let tone_text = if is_stderr {
        t.danger.alpha(0.85)
    } else {
        t.fg_tertiary
    };
    let rule_color = if is_stderr {
        t.danger.alpha(0.20)
    } else {
        t.border_subtle
    };

    let dk = disc_key.clone();
    let boundary = row()
        .key(format!("{key}-boundary"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(2.0)
        .child(
            text(if is_stderr { "stderr" } else { "stdout" })
                .font(text_px(11.0, 14.0, weight::SEMIBOLD).family(font::MONO))
                .color(tone_text)
                .shrink_by(0.0),
        )
        .child(
            text("/")
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary.alpha(0.4))
                .shrink_by(0.0),
        )
        .child(
            text(format!("{line_count} lines"))
                .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        )
        .child(el().h(1.0).grow(1.0).min_w(16.0).fill(rule_color))
        .child(
            text(format_bytes(body.len()))
                .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                .color(t.fg_tertiary.alpha(0.7))
                .shrink_by(0.0),
        )
        .child(
            button_with(
                cx,
                if expanded { "Collapse" } else { "Reveal full" },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-reveal-btn")),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                s.session.cells.toggle_disclosure(dk.clone(), false);
            }),
        );

    let mut container = col()
        .key(format!("{key}-stream"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(boundary);

    if !expanded {
        let head = lines[..STREAM_PREVIEW_HEAD_LINES].join("\n");
        let tail = lines[line_count - STREAM_PREVIEW_TAIL_LINES..].join("\n");
        let omitted = line_count.saturating_sub(STREAM_PREVIEW_HEAD_LINES + STREAM_PREVIEW_TAIL_LINES);
        container = container
            .child(view_ansi_block(
                cx,
                &format!("{key}-head"),
                &head,
                is_stderr,
                None,
            ))
            .child(
                row()
                    .key(format!("{key}-fold-div"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(8.0)
                    .px(8.0)
                    .py(2.0)
                    .child(el().h(1.0).grow(1.0).fill(rule_color))
                    .child(
                        text(format!("{omitted} lines folded"))
                            .font(text_px(11.0, 14.0, weight::NORMAL).family(font::MONO))
                            .color(tone_text.alpha(0.75))
                            .shrink_by(0.0),
                    )
                    .child(el().h(1.0).grow(1.0).fill(rule_color)),
            )
            .child(view_ansi_block(
                cx,
                &format!("{key}-tail"),
                &tail,
                is_stderr,
                None,
            ));
    } else {
        container = container.child(view_ansi_block(cx, key, body, is_stderr, max_height));
    }

    container
}

// ============================================================================
// MIME Bundle Router (`media-router.tsx`)
// ============================================================================

fn value_as_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str())
            .collect::<Vec<_>>()
            .join(""),
        other => other.to_string(),
    }
}

fn view_mime_bundle(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    run_id: &str,
    data: &BTreeMap<String, serde_json::Value>,
    max_height: Option<f32>,
) -> El {
    let t = tok(cx);
    let Some(mime) = select_mime_type(data) else {
        return el().key(format!("{key}-nomime"));
    };
    let val = &data[&mime];

    match mime.as_str() {
        "application/vnd.nteract.traceback+json" => {
            if let Some(payload) = parse_traceback_payload(val) {
                view_traceback(s, cx, key, &payload)
            } else {
                view_raw_traceback_fallback(cx, key, val)
            }
        }
        "image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp" | "image/svg+xml" => {
            let raw = value_as_text(val);
            view_image_output(s, cx, key, run_id, &mime, &raw)
        }
        "application/json" => {
            let parsed = if let Some(str_json) = val.as_str() {
                serde_json::from_str::<serde_json::Value>(str_json)
                    .unwrap_or_else(|_| val.clone())
            } else {
                val.clone()
            };
            view_json_output(s, cx, key, &parsed)
        }
        "text/markdown" => {
            let md = value_as_text(val);
            let k = kit(cx);
            col()
                .key(format!("{key}-md"))
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(4.0)
                .child(Markdown::new(md).selectable(true).build(&k))
        }
        "text/html" => {
            let html = value_as_text(val);
            view_html_output(s, cx, key, html)
        }
        _ => {
            let txt = value_as_text(val);
            view_ansi_block(cx, &format!("{key}-plain"), &txt, false, max_height)
        }
    }
}

const MAX_HTML_ERRORS: usize = 20;

fn is_safe_external_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("mailto:")
}

/// Render an inline `text/html` MIME output via SEAM W (`crate::web::web_view`), matching
/// React `HtmlPage.tsx` (sandboxed artifact view, app theme CSS variables, auto content height,
/// external link opening, and collapsible console error drawer).
fn view_html_output(s: &State, cx: &mut Cx<State>, key: &str, html: String) -> El {
    let t = tok(cx);
    let err_key = format!("cell-html:{key}");
    let spec = WebSpec {
        key: err_key.clone(),
        source: WebSource::Html {
            html,
            base_url: None,
        },
        height: WebHeight::Content {
            min: 80.0,
            max: Some(2000.0),
        },
        themed: true,
        sandbox: WebSandbox::Artifact,
        transparent: true,
    };

    let ek_ev = err_key.clone();
    let frame = web_view(&spec, cx, move |s: &mut State, ev: WebEvent, tx: &mut Tx| {
        match ev {
            WebEvent::Console { level, text } => {
                if level.eq_ignore_ascii_case("error") {
                    let msg = text.trim();
                    if !msg.is_empty() {
                        let list = s.session.cells.html_errors.entry(ek_ev.clone()).or_default();
                        if list.len() < MAX_HTML_ERRORS {
                            list.push(msg.to_string());
                        }
                    }
                }
            }
            WebEvent::LinkClicked(url) => {
                if is_safe_external_url(&url) {
                    let _ = tx.open_url(&url);
                }
            }
            _ => {}
        }
    });

    let ek_unmount = err_key.clone();
    let mut wrap = col()
        .key(format!("{key}-html"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .on_unmount(move |s: &mut State, _tx: &mut Tx| {
            s.session.cells.html_errors.remove(&ek_unmount);
        })
        .child(
            col()
                .key(format!("{key}-html-frame"))
                .w_full()
                .min_w(0.0)
                .radius(radius::MD)
                .clip_rounded(radius::MD)
                .child(frame),
        );

    if let Some(errors) = s.session.cells.html_errors.get(&err_key) {
        if !errors.is_empty() {
            let err_disc_key = format!("{err_key}:errs-open");
            let open = s.session.cells.disclosed(&err_disc_key, false);
            let dk = err_disc_key.clone();
            let count = errors.len();
            let summary = if count == 1 {
                "1 page error".to_string()
            } else {
                format!("{count} page errors")
            };

            wrap = wrap.child(
                row()
                    .key(format!("{key}-html-err-bar"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(6.0)
                    .px(8.0)
                    .py(3.0)
                    .radius(radius::SM)
                    .fill(t.danger_bg.alpha(0.35))
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.danger_bg.alpha(0.5))
                    .child(icons::alert_triangle(11.5, t.danger))
                    .child(
                        text(summary)
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.danger),
                    )
                    .child(spacer())
                    .child(if open {
                        icons::chevron_down(12.0, t.danger)
                    } else {
                        icons::chevron_right(12.0, t.danger)
                    })
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.session.cells.toggle_disclosure(dk.clone(), false);
                    }),
            );

            if open {
                let mut err_list = col()
                    .key(format!("{key}-html-err-list"))
                    .w_full()
                    .min_w(0.0)
                    .gap(2.0)
                    .px(8.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .border(1.0, t.danger_border.alpha(0.35))
                    .fill(t.danger_bg.alpha(0.25));
                for (i, line) in errors.iter().enumerate() {
                    err_list = err_list.child(
                        text(line.clone())
                            .key(format!("{key}-html-err-{i}"))
                            .font(text_px(11.0, 15.0, weight::NORMAL).family(font::MONO))
                            .color(t.danger)
                            .wrap()
                            .min_w(0.0),
                    );
                }
                wrap = wrap.child(err_list);
            }
        }
    }

    wrap
}

// ============================================================================
// Image Output (`image-output.tsx` + `CellOutputFile`)
// ============================================================================

fn extract_cell_file_ref(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("theuth-cell-file://") {
        let name = rest.rsplit('/').next().unwrap_or(rest);
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    if trimmed.starts_with("img-")
        && (trimmed.ends_with(".png")
            || trimmed.ends_with(".jpg")
            || trimmed.ends_with(".jpeg")
            || trimmed.ends_with(".svg")
            || trimmed.ends_with(".webp")
            || trimmed.ends_with(".gif"))
    {
        return Some(trimmed.to_string());
    }
    None
}

fn strip_data_uri(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("data:") {
        if let Some((_, payload)) = rest.split_once(',') {
            return payload;
        }
    }
    trimmed
}

fn view_image_output(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    run_id: &str,
    mime: &str,
    raw: &str,
) -> El {
    let t = tok(cx);

    // Case 1: Externalized file reference (`img-N.png` fetched via `CellOutputFile`).
    if let Some(filename) = extract_cell_file_ref(raw) {
        let cache_key = format!("{run_id}/{filename}");
        if let Some(entry) = s.session.cells.output_files.get(&cache_key) {
            return render_decoded_image(cx, key, mime, entry);
        }
        let rid = run_id.to_string();
        let fname = filename.clone();
        let mime_owned = mime.to_string();
        return row()
            .key(format!("{key}-img-load"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(10.0)
            .py(8.0)
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.bg_layer_1)
            .child(
                el()
                    .w(10.0)
                    .h(10.0)
                    .radius(radius::FULL)
                    .fill(t.fg_accent.alpha(0.5))
                    .looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0)),
            )
            .child(
                text(format!("Image output: {filename}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .truncate()
                    .min_w(0.0),
            )
            .child(spacer())
            .child(
                button_with(
                    cx,
                    "Load image",
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("{key}-fetch-img-btn")),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    store::fetch_output_file(s, rid.clone(), fname.clone(), mime_owned.clone());
                }),
            );
    }

    // Case 2: Inline base64 / data URI / raw SVG XML.
    let payload = strip_data_uri(raw);
    let decoded = inline_image_cached(mime, payload);
    render_decoded_image(cx, key, mime, &decoded)
}

fn render_decoded_image(
    cx: &mut Cx<State>,
    key: &str,
    mime: &str,
    entry: &OutputFileCache,
) -> El {
    let t = tok(cx);
    match entry {
        OutputFileCache::Loading => el()
            .key(format!("{key}-img-skel"))
            .w(240.0)
            .h(140.0)
            .radius(radius::MD)
            .fill(t.bg_layer_2.alpha(0.5))
            .looping(LoopSpec::opacity(1.6, 0.0, 0.4, 1.0)),
        OutputFileCache::Ready {
            width,
            height,
            pixels,
        } => {
            let max_h = 360.0f32;
            let max_w = 560.0f32;
            let (mut w, mut h) = (*width as f32, *height as f32);
            if w <= 0.0 || h <= 0.0 {
                w = 320.0;
                h = 200.0;
            }
            let scale = (max_w / w).min(max_h / h).min(1.0);
            let disp_w = (w * scale).max(24.0);
            let disp_h = (h * scale).max(24.0);

            col()
                .key(format!("{key}-img-wrap"))
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(4.0)
                .child(
                    el()
                        .key(format!("{key}-img"))
                        .w(disp_w)
                        .h(disp_h)
                        .max_w(max_w)
                        .radius(radius::SM)
                        .border(1.0, t.border_subtle)
                        .fill(t.card)
                        .pixels_fit(pixels, SurfaceFit::Fit),
                )
        }
        OutputFileCache::Failed(err) => row()
            .key(format!("{key}-img-err"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .px(10.0)
            .py(6.0)
            .radius(radius::SM)
            .border(1.0, t.danger_border.alpha(0.35))
            .fill(t.danger_bg.alpha(0.35))
            .child(icons::alert_triangle(13.0, t.danger))
            .child(
                text(format!("Could not render {mime}: {err}"))
                    .font(text_xs(weight::NORMAL))
                    .color(t.danger)
                    .wrap(),
            ),
    }
}

// ============================================================================
// Collapsible JSON Tree Viewer (`json-output.tsx`)
// ============================================================================

fn view_json_output(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    value: &serde_json::Value,
) -> El {
    let t = tok(cx);
    col()
        .key(format!("{key}-json"))
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(4.0)
        .scroll_x()
        .child(view_json_node(s, cx, key, "root", None, value, 0))
}

fn view_json_node(
    s: &State,
    cx: &mut Cx<State>,
    base_key: &str,
    path: &str,
    label: Option<&str>,
    value: &serde_json::Value,
    depth: usize,
) -> El {
    let t = tok(cx);
    let mono = text_px(12.0, 18.0, weight::NORMAL).family(font::MONO);
    let indent = (depth as f32) * 14.0;

    match value {
        serde_json::Value::Object(map) => {
            let node_key = format!("{base_key}:json:{path}");
            let default_open = depth < 1;
            let open = s.session.cells.disclosed(&node_key, default_open);
            let count = map.len();
            let nk = node_key.clone();

            let mut hdr = row()
                .key(format!("{node_key}-hdr"))
                .items_center()
                .gap(4.0)
                .pl(indent)
                .py(1.0)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2.alpha(0.35))
                .radius(radius::SM)
                .child(if open {
                    icons::chevron_down(12.0, t.fg_tertiary)
                } else {
                    icons::chevron_right(12.0, t.fg_tertiary)
                });
            if let Some(k) = label {
                hdr = hdr
                    .child(text(format!("\"{k}\"")).font(mono).color(t.fg_primary))
                    .child(text(": ").font(mono).color(t.fg_tertiary));
            }
            hdr = hdr.child(
                text(if open {
                    format!("{{ ({count}) ")
                } else if count == 1 {
                    "{ 1 key }".to_string()
                } else {
                    format!("{{ {count} keys }}")
                })
                .font(mono)
                .color(t.fg_tertiary),
            );
            hdr = hdr.on_press(move |s: &mut State, _tx: &mut Tx| {
                s.session.cells.toggle_disclosure(nk.clone(), default_open);
            });

            let mut node = col().key(node_key.clone()).w_full().min_w(0.0).child(hdr);
            if open {
                for (k, v) in map {
                    let child_path = format!("{path}.{k}");
                    node = node.child(view_json_node(
                        s,
                        cx,
                        base_key,
                        &child_path,
                        Some(k),
                        v,
                        depth + 1,
                    ));
                }
                node = node.child(
                    text("}")
                        .font(mono)
                        .color(t.fg_tertiary)
                        .pl(indent + 16.0),
                );
            }
            node
        }
        serde_json::Value::Array(arr) => {
            let node_key = format!("{base_key}:json:{path}");
            let default_open = depth < 1;
            let open = s.session.cells.disclosed(&node_key, default_open);
            let count = arr.len();
            let nk = node_key.clone();

            let mut hdr = row()
                .key(format!("{node_key}-hdr"))
                .items_center()
                .gap(4.0)
                .pl(indent)
                .py(1.0)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2.alpha(0.35))
                .radius(radius::SM)
                .child(if open {
                    icons::chevron_down(12.0, t.fg_tertiary)
                } else {
                    icons::chevron_right(12.0, t.fg_tertiary)
                });
            if let Some(k) = label {
                hdr = hdr
                    .child(text(format!("\"{k}\"")).font(mono).color(t.fg_primary))
                    .child(text(": ").font(mono).color(t.fg_tertiary));
            }
            hdr = hdr.child(
                text(if open {
                    format!("[ ({count})")
                } else if count == 1 {
                    "[ 1 item ]".to_string()
                } else {
                    format!("[ {count} items ]")
                })
                .font(mono)
                .color(t.fg_tertiary),
            );
            hdr = hdr.on_press(move |s: &mut State, _tx: &mut Tx| {
                s.session.cells.toggle_disclosure(nk.clone(), default_open);
            });

            let mut node = col().key(node_key.clone()).w_full().min_w(0.0).child(hdr);
            if open {
                for (i, v) in arr.iter().enumerate() {
                    let child_path = format!("{path}[{i}]");
                    let idx_label = i.to_string();
                    node = node.child(view_json_node(
                        s,
                        cx,
                        base_key,
                        &child_path,
                        Some(&idx_label),
                        v,
                        depth + 1,
                    ));
                }
                node = node.child(
                    text("]")
                        .font(mono)
                        .color(t.fg_tertiary)
                        .pl(indent + 16.0),
                );
            }
            node
        }
        primitive => {
            let (val_text, val_color) = match primitive {
                serde_json::Value::String(s_val) => (format!("\"{s_val}\""), t.chart_4),
                serde_json::Value::Number(n) => (n.to_string(), t.chart_3),
                serde_json::Value::Bool(b) => (b.to_string(), t.chart_5),
                serde_json::Value::Null => ("null".to_string(), t.fg_tertiary),
                _ => (primitive.to_string(), t.fg_secondary),
            };
            let mut r = row()
                .key(format!("{base_key}:leaf:{path}"))
                .items_center()
                .pl(indent + 16.0)
                .py(1.0);
            if let Some(k) = label {
                r = r
                    .child(text(format!("\"{k}\"")).font(mono).color(t.fg_primary))
                    .child(text(": ").font(mono).color(t.fg_tertiary));
            }
            r.child(text(val_text).font(mono).color(val_color).selectable(true))
        }
    }
}

// ============================================================================
// Structured Traceback Viewer (`traceback-output.tsx`)
// ============================================================================

#[derive(Clone, Debug)]
struct TbLine {
    lineno: u64,
    source: String,
    highlight: bool,
}

#[derive(Clone, Debug)]
struct TbFrame {
    filename: String,
    lineno: u64,
    name: String,
    lines: Vec<TbLine>,
}

#[derive(Clone, Debug)]
struct TbSyntax {
    filename: String,
    lineno: u64,
    offset: usize,
    end_offset: Option<usize>,
    text: String,
    msg: String,
}

#[derive(Clone, Debug)]
struct TracebackPayload {
    ename: String,
    evalue: String,
    frames: Vec<TbFrame>,
    syntax: Option<TbSyntax>,
    raw_text: String,
}

fn parse_traceback_payload(val: &serde_json::Value) -> Option<TracebackPayload> {
    let owned;
    let obj = if let Some(s) = val.as_str() {
        owned = serde_json::from_str::<serde_json::Value>(s).ok()?;
        owned.as_object()?
    } else {
        val.as_object()?
    };

    let ename = obj.get("ename")?.as_str()?.to_string();
    let evalue = obj.get("evalue")?.as_str()?.to_string();

    let mut frames = Vec::new();
    if let Some(arr) = obj.get("frames").and_then(|v| v.as_array()) {
        for f in arr {
            if let Some(fo) = f.as_object() {
                let filename = fo
                    .get("filename")
                    .and_then(|v| v.as_str())
                    .unwrap_or("<unknown>")
                    .to_string();
                let lineno = fo.get("lineno").and_then(|v| v.as_u64()).unwrap_or(0);
                let name = fo
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("<module>")
                    .to_string();
                let mut lines = Vec::new();
                if let Some(larr) = fo.get("lines").and_then(|v| v.as_array()) {
                    for l in larr {
                        if let Some(lo) = l.as_object() {
                            lines.push(TbLine {
                                lineno: lo.get("lineno").and_then(|v| v.as_u64()).unwrap_or(lineno),
                                source: lo
                                    .get("source")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                highlight: lo
                                    .get("highlight")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false),
                            });
                        }
                    }
                }
                frames.push(TbFrame {
                    filename,
                    lineno,
                    name,
                    lines,
                });
            }
        }
    }

    let syntax = obj
        .get("syntax")
        .and_then(|v| v.as_object())
        .and_then(|so| {
            Some(TbSyntax {
                filename: so.get("filename")?.as_str()?.to_string(),
                lineno: so.get("lineno")?.as_u64()?,
                offset: so.get("offset")?.as_u64()? as usize,
                end_offset: so.get("end_offset").and_then(|v| v.as_u64()).map(|n| n as usize),
                text: so.get("text")?.as_str()?.to_string(),
                msg: so.get("msg")?.as_str()?.to_string(),
            })
        });

    let raw_text = obj
        .get("text")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            obj.get("raw").and_then(|v| v.as_array()).map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
        })
        .unwrap_or_else(|| format!("{ename}: {evalue}"));

    Some(TracebackPayload {
        ename,
        evalue,
        frames,
        syntax,
        raw_text,
    })
}

fn strip_ansi_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            while let Some(nc) = chars.next() {
                if ('@'..='~').contains(&nc) {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Convert classic Python / JS `CellOutput::Error` traceback lines into a structured `TracebackPayload`.
fn classic_traceback_to_payload(
    ename: &str,
    evalue: &str,
    traceback: &[String],
) -> TracebackPayload {
    let joined = traceback.join("\n");
    let plain_lines: Vec<String> = joined.lines().map(strip_ansi_simple).collect();
    let mut frames = Vec::new();

    let mut i = 0usize;
    while i < plain_lines.len() {
        let line = plain_lines[i].trim();
        // Python: File "...", line 12, in foo
        if let Some(rest) = line.strip_prefix("File \"") {
            if let Some((file, after_file)) = rest.split_once("\", line ") {
                let (lineno_str, fn_part) = after_file
                    .split_once(", in ")
                    .unwrap_or((after_file, "<module>"));
                if let Ok(lineno) = lineno_str.trim().parse::<u64>() {
                    let mut src_lines = Vec::new();
                    if let Some(next) = plain_lines.get(i + 1) {
                        let trimmed = next.trim();
                        if !trimmed.is_empty() && !trimmed.starts_with("File \"") {
                            src_lines.push(TbLine {
                                lineno,
                                source: trimmed.to_string(),
                                highlight: true,
                            });
                            i += 1;
                        }
                    }
                    frames.push(TbFrame {
                        filename: file.to_string(),
                        lineno,
                        name: fn_part.trim().to_string(),
                        lines: src_lines,
                    });
                }
            }
        } else if let Some(rest) = line.strip_prefix("Line ") {
            // Notebook classic format: `Line 4 in Cell 1, in foo`
            if let Some((ln_str, after)) = rest.split_once(" in ") {
                if let Ok(lineno) = ln_str.trim().parse::<u64>() {
                    let (file, name) = after.split_once(", in ").unwrap_or((after, "<module>"));
                    let mut src_lines = Vec::new();
                    if let Some(next) = plain_lines.get(i + 1) {
                        let trimmed = next.trim();
                        if !trimmed.is_empty() && !trimmed.starts_with("Line ") {
                            src_lines.push(TbLine {
                                lineno,
                                source: trimmed.to_string(),
                                highlight: true,
                            });
                            i += 1;
                        }
                    }
                    frames.push(TbFrame {
                        filename: file.trim().to_string(),
                        lineno,
                        name: name.trim().to_string(),
                        lines: src_lines,
                    });
                }
            }
        } else if let Some(rest) = line.strip_prefix("at ") {
            // JS/TS stack frame: `at fnName (file.js:12:5)`
            if let Some((before_paren, inside)) = rest.split_once('(') {
                let loc = inside.trim_end_matches(')');
                let mut parts = loc.rsplitn(3, ':');
                let _col = parts.next();
                let ln = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                let file = parts.next().unwrap_or(loc);
                frames.push(TbFrame {
                    filename: file.to_string(),
                    lineno: ln,
                    name: before_paren.trim().to_string(),
                    lines: Vec::new(),
                });
            }
        }
        i += 1;
    }

    let raw_text = if joined.is_empty() {
        format!("{ename}: {evalue}")
    } else {
        joined
    };

    TracebackPayload {
        ename: if ename.is_empty() {
            "Error".to_string()
        } else {
            ename.to_string()
        },
        evalue: evalue.to_string(),
        frames,
        syntax: None,
        raw_text,
    }
}

fn view_traceback(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    payload: &TracebackPayload,
) -> El {
    let t = tok(cx);
    let headline = if payload.evalue.is_empty() {
        payload.ename.clone()
    } else {
        format!("{}: {}", payload.ename, payload.evalue)
    };
    let copy_key = format!("{key}:tb-copy");
    let copied = s.session.cells.is_copied(&copy_key);
    let raw_copy = payload.raw_text.clone();
    let ck = copy_key.clone();

    let header = row()
        .key(format!("{key}-tb-hdr"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(4.0)
        .py(4.0)
        .child(icons::x(14.0, t.destructive))
        .child(
            text(headline)
                .font(text_px(13.0, 18.0, weight::SEMIBOLD).family(font::MONO))
                .color(t.destructive)
                .truncate()
                .min_w(0.0)
                .selectable(true),
        )
        .child(el().h(1.0).grow(1.0).min_w(16.0).fill(t.destructive.alpha(0.15)))
        .child(
            button_with(
                cx,
                if copied { "Copied" } else { "Copy" },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("{key}-tb-copy-btn")),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.copy(raw_copy.clone());
                s.session.cells.mark_copied(ck.clone());
            }),
        );

    let mut card = col()
        .key(format!("{key}-tb-card"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .padding(8.0)
        .radius(radius::MD)
        .border(1.0, t.danger_border.alpha(0.30))
        .fill(t.danger_bg.alpha(0.40))
        .child(header);

    // SyntaxError source line + caret (`^`) underline.
    if let Some(syn) = &payload.syntax {
        let start_col = syn.offset.max(1).min(syn.text.len() + 1);
        let end_col = syn
            .end_offset
            .filter(|&e| e > start_col)
            .map(|e| e.min(syn.text.len() + 1))
            .unwrap_or(start_col + 1);
        let caret = format!(
            "{}{}",
            " ".repeat(start_col.saturating_sub(1)),
            "^".repeat(end_col.saturating_sub(start_col).max(1))
        );
        card = card.child(
            col()
                .key(format!("{key}-tb-syn"))
                .w_full()
                .min_w(0.0)
                .gap(2.0)
                .px(8.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.background.alpha(0.6))
                .border_sides([0.0, 0.0, 0.0, 2.0], t.destructive)
                .scroll_x()
                .child(
                    text(format!("{} : line {}", syn.filename, syn.lineno))
                        .font(text_px(11.0, 15.0, weight::MEDIUM).family(font::MONO))
                        .color(t.fg_secondary),
                )
                .child(
                    text(syn.text.clone())
                        .font(text_px(12.5, 18.0, weight::NORMAL).family(font::MONO))
                        .color(t.fg_primary)
                        .selectable(true),
                )
                .child(
                    text(caret)
                        .font(text_px(12.5, 18.0, weight::BOLD).family(font::MONO))
                        .color(t.destructive),
                ),
        );
    }

    // Interactive frame list + selected frame SourceBlock.
    if !payload.frames.is_empty() {
        let default_sel = payload.frames.len().saturating_sub(1);
        let selected = s
            .session
            .cells
            .selected_tb_frame
            .get(key)
            .copied()
            .unwrap_or(default_sel)
            .min(payload.frames.len().saturating_sub(1));

        // Collapse consecutive identical frames with `×N` badge.
        let mut frame_list = col()
            .key(format!("{key}-tb-frames"))
            .w_full()
            .min_w(0.0)
            .gap(2.0);
        let mut idx = 0usize;
        while idx < payload.frames.len() {
            let f = &payload.frames[idx];
            let mut repeat = 1usize;
            while idx + repeat < payload.frames.len()
                && payload.frames[idx + repeat].filename == f.filename
                && payload.frames[idx + repeat].lineno == f.lineno
                && payload.frames[idx + repeat].name == f.name
            {
                repeat += 1;
            }
            let is_sel = selected >= idx && selected < idx + repeat;
            let tk = key.to_string();
            let target_idx = idx;
            let short_file = f
                .filename
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&f.filename);

            let mut frow = row()
                .key(format!("{key}-frame-{idx}"))
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .px(8.0)
                .py(3.0)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .fill(if is_sel {
                    t.destructive.alpha(0.14)
                } else {
                    rune::Color::TRANSPARENT
                })
                .hover_fill(t.destructive.alpha(0.10))
                .child(
                    text(format!("{short_file}:{}", f.lineno))
                        .font(text_px(12.0, 16.0, if is_sel { weight::SEMIBOLD } else { weight::NORMAL }).family(font::MONO))
                        .color(if is_sel { t.destructive } else { t.fg_primary })
                        .shrink_by(0.0),
                )
                .child(
                    text(format!("in {}", f.name))
                        .font(text_px(12.0, 16.0, weight::NORMAL).family(font::MONO))
                        .color(t.fg_secondary)
                        .truncate()
                        .min_w(0.0),
                );
            if repeat > 1 {
                frow = frow.child(
                    text(format!("×{repeat}"))
                        .font(text_px(10.0, 14.0, weight::SEMIBOLD).family(font::MONO))
                        .color(t.destructive)
                        .px(4.0)
                        .py(1.0)
                        .radius(radius::SM)
                        .fill(t.destructive.alpha(0.15))
                        .shrink_by(0.0),
                );
            }
            frow = frow.on_press(move |s: &mut State, _tx: &mut Tx| {
                s.session.cells.selected_tb_frame.insert(tk.clone(), target_idx);
            });
            frame_list = frame_list.child(frow);
            idx += repeat;
        }
        card = card.child(frame_list);

        if let Some(active) = payload.frames.get(selected) {
            if !active.lines.is_empty() {
                card = card.child(view_traceback_source(cx, key, &active.lines));
            }
        }
    } else if !payload.raw_text.is_empty() {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .radius(radius::SM)
                .fill(t.background.alpha(0.55))
                .child(view_ansi_block(
                    cx,
                    &format!("{key}-tb-raw"),
                    &payload.raw_text,
                    true,
                    Some(220.0),
                )),
        );
    }

    card
}

fn view_traceback_source(cx: &mut Cx<State>, key: &str, lines: &[TbLine]) -> El {
    let t = tok(cx);
    let max_ln = lines.iter().map(|l| l.lineno).max().unwrap_or(1);
    let digits = max_ln.to_string().len().max(2);
    let mono = text_px(12.5, 19.0, weight::NORMAL).family(font::MONO);

    let mut box_el = col()
        .key(format!("{key}-tb-src"))
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(6.0)
        .radius(radius::SM)
        .fill(t.background.alpha(0.6))
        .border_sides([0.0, 0.0, 0.0, 2.0], t.destructive.alpha(0.3))
        .scroll_x();

    for (i, line) in lines.iter().enumerate() {
        let marker = if line.highlight { "▸" } else { " " };
        let ln_str = format!("{marker}{:>width$}", line.lineno, width = digits);
        let mut r = row()
            .key(format!("{key}-tb-src-{i}"))
            .w_full()
            .items_center()
            .gap(10.0)
            .px(4.0)
            .py(1.0);
        if line.highlight {
            r = r
                .fill(t.destructive.alpha(0.10))
                .border_sides([0.0, 0.0, 0.0, 2.0], t.destructive);
        }
        r = r
            .child(
                text(ln_str)
                    .font(if line.highlight {
                        text_px(12.0, 19.0, weight::SEMIBOLD).family(font::MONO)
                    } else {
                        mono
                    })
                    .color(if line.highlight {
                        t.destructive
                    } else {
                        t.fg_tertiary.alpha(0.75)
                    })
                    .shrink_by(0.0),
            )
            .child(
                text(line.source.clone())
                    .font(mono)
                    .color(t.fg_primary)
                    .selectable(true),
            );
        box_el = box_el.child(r);
    }

    box_el
}

fn view_raw_traceback_fallback(cx: &mut Cx<State>, key: &str, val: &serde_json::Value) -> El {
    let t = tok(cx);
    let pretty = serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string());
    col()
        .key(format!("{key}-tb-fallback"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .padding(10.0)
        .radius(radius::MD)
        .border(1.0, t.status_warning_border.alpha(0.4))
        .fill(t.status_warning_bg)
        .child(
            text("Unparsed traceback payload")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.status_warning_fg),
        )
        .child(view_ansi_block(cx, &format!("{key}-tb-fb-txt"), &pretty, false, Some(200.0)))
}

// ============================================================================
// Live `input()` / `getpass()` Prompt Bar (`InputLine` in `Outputs.tsx`)
// ============================================================================

/// Render the inline `input()` / `getpass()` response input bar for a running cell.
pub fn view_input_line(
    s: &State,
    cx: &mut Cx<State>,
    run_id: &str,
    prompt: &InputPrompt,
) -> El {
    let t = tok(cx);
    let edit_snap = s
        .session
        .cells
        .input_edits
        .get(run_id)
        .cloned()
        .unwrap_or_default();

    let rid_edit = run_id.to_string();
    let rid_submit = run_id.to_string();
    let rid_btn = run_id.to_string();
    let placeholder = if prompt.prompt.is_empty() {
        if prompt.password {
            "Enter secret input…"
        } else {
            "Enter input…"
        }
    } else {
        prompt.prompt.as_str()
    };

    let field = input_with(
        cx,
        format!("cell-input-{run_id}"),
        &edit_snap,
        InputProps::default()
            .placeholder(placeholder)
            .secure(prompt.password)
            .a11y_label(placeholder),
    )
    .h(28.0)
    .grow(1.0)
    .min_w(0.0)
    .on_edit(move |s: &mut State| s.session.cells.input_edit_mut(&rid_edit))
    .on_key_preview(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
        if matches!(ev.key, Key::Enter) {
            let val = s
                .session
                .cells
                .input_edits
                .get(&rid_submit)
                .map(|e| e.text.clone())
                .unwrap_or_default();
            store::send_input(s, rid_submit.clone(), val);
            return true;
        }
        false
    });

    row()
        .key(format!("cell-input-row-{run_id}"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(10.0)
        .py(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .fill(t.bg_layer_1)
        .child(
            text(if prompt.prompt.is_empty() {
                "stdin"
            } else {
                prompt.prompt.as_str()
            })
            .font(text_px(11.0, 16.0, weight::MEDIUM).family(font::MONO))
            .color(t.fg_secondary)
            .shrink_by(0.0),
        )
        .child(field)
        .child(
            button_with(
                cx,
                "Send",
                ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
                    .key(format!("cell-input-send-{run_id}")),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let val = s
                    .session
                    .cells
                    .input_edits
                    .get(&rid_btn)
                    .map(|e| e.text.clone())
                    .unwrap_or_default();
                store::send_input(s, rid_btn.clone(), val);
            }),
        )
}
