//! All 39 core + deck `json-render` UI components (Card..ResultBanner, Excerpt, Tag)
//! delegating all 25 diagram kinds to `surface::diagrams` and 3D cards to `model3d_card`.
//! Lane: `session-surface-core`. React source: `crates/desktop/ui/src/components/chat/surface/{registry,Excerpt,Tag,deck-context}.tsx`.

#![allow(dead_code, unused_variables)]

use std::collections::BTreeSet;
use std::f32::consts::PI;

use rune::{
    Color, Cursor, Cx, El, LineCap, Path, Shape, TextDecoration, TextStyle, Tx, canvas, col, el,
    hairline, rich, row, spacer, text,
};
use rune_kit::syntax::{Highlighter, SyntaxTheme};
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::session::model3d_card;
use crate::session::surface::catalog;
use crate::session::surface::diagrams;
use crate::session::surface::parse::{MAX_DEPTH, excerpt_lines, json_value_hash};
use crate::session::surface::{SurfaceElement, SurfaceSpec};
use crate::theme::{Tok, font, tok};
use crate::theme_kit::kit;
use crate::wire::methods::{DeckInteract, DeckRuntimeControl};
use crate::wire::types::RuntimeControlOp;

thread_local! {
    static BUILTIN_HIGHLIGHTER: Highlighter = Highlighter::builtin();
}

/// Borrow the per-thread cached [`Highlighter::builtin()`] without reconstructing it per frame.
pub(crate) fn with_builtin_highlighter<R>(f: impl FnOnce(&Highlighter) -> R) -> R {
    BUILTIN_HIGHLIGHTER.with(f)
}

/// Optional ambient deck context wired into `ActionButton`, `StreamControls`, and `ResultBanner`
/// (ports `deck-context.ts`).
#[derive(Clone, Debug, Default)]
pub struct DeckInteractCtx {
    pub deck_id: String,
    pub runtime_state: Option<String>,
    pub stale: bool,
    pub run_epoch: Option<u64>,
    pub script_rev: Option<u64>,
}

/// Frozen public seam: render `node_id` from `spec` with cycle guard and full component registry.
pub fn render_node(
    s: &State,
    cx: &mut Cx<State>,
    spec: &SurfaceSpec,
    node_id: &str,
    key_prefix: &str,
    session_id: &str,
) -> El {
    let mut visited = BTreeSet::new();
    render_node_inner(s, cx, spec, node_id, key_prefix, session_id, None, 0, &mut visited)
}

/// Render `node_id` with an optional ambient [`DeckInteractCtx`] for interactive deck controls.
pub fn render_node_with_deck(
    s: &State,
    cx: &mut Cx<State>,
    spec: &SurfaceSpec,
    node_id: &str,
    key_prefix: &str,
    session_id: &str,
    deck: Option<&DeckInteractCtx>,
) -> El {
    let mut visited = BTreeSet::new();
    render_node_inner(s, cx, spec, node_id, key_prefix, session_id, deck, 0, &mut visited)
}

#[allow(clippy::too_many_arguments)]
fn render_node_inner(
    s: &State,
    cx: &mut Cx<State>,
    spec: &SurfaceSpec,
    node_id: &str,
    key_prefix: &str,
    session_id: &str,
    deck: Option<&DeckInteractCtx>,
    depth: usize,
    visited: &mut BTreeSet<String>,
) -> El {
    if depth > MAX_DEPTH || !visited.insert(node_id.to_owned()) {
        return el().key(format!("{key_prefix}/cycle/{node_id}"));
    }

    let Some(node) = spec.elements.get(node_id) else {
        visited.remove(node_id);
        return el().key(format!("{key_prefix}/missing/{node_id}"));
    };

    let node_key = format!("{key_prefix}/{node_id}");

    // Delegate all 25 diagram kinds directly to `surface::diagrams::render_diagram`.
    if catalog::is_diagram_kind(&node.kind) {
        let out = diagrams::render_diagram(s, cx, &node.kind, &node.props, &node_key, session_id);
        visited.remove(node_id);
        return out.min_w(0.0);
    }

    let out = match node.kind.as_str() {
        "Card" => render_card(s, cx, spec, node, &node_key, session_id, deck, depth, visited),
        "Stack" => render_stack(s, cx, spec, node, &node_key, session_id, deck, depth, visited),
        "Grid" => render_grid(s, cx, spec, node, &node_key, session_id, deck, depth, visited),
        "Separator" => render_separator(cx, &node.props, &node_key),
        "Heading" => render_heading(cx, &node.props, &node_key),
        "Text" => render_text(cx, &node.props, &node_key),
        "Badge" => {
            let label = prop_str(&node.props, "text")
                .or_else(|| prop_str(&node.props, "label"))
                .unwrap_or("");
            let tone = prop_str(&node.props, "variant")
                .or_else(|| prop_str(&node.props, "tone"))
                .unwrap_or("neutral");
            render_tag(cx, label, tone).key(node_key)
        }
        "Alert" => render_alert(cx, &node.props, &node_key),
        "Table" => render_table(cx, &node.props, &node_key),
        "KeyValueList" => render_kv_list(cx, &node.props, &node_key),
        "Metric" => render_metric(cx, &node.props, &node_key),
        "MetricGrid" => render_metric_grid(cx, &node.props, &node_key),
        "Progress" => render_progress(cx, &node.props, &node_key),
        "Bars" => render_bars(cx, &node.props, &node_key),
        "Timeline" => {
            if prop_str(&node.props, "scale") == Some("time") {
                diagrams::render_diagram(s, cx, "TimelineAxis", &node.props, &node_key, session_id)
            } else {
                render_timeline(cx, &node.props, &node_key)
            }
        }
        "Checklist" => render_checklist(cx, &node.props, &node_key),
        "Tabs" => render_tabs(s, cx, spec, node, &node_key, session_id, deck, depth, visited),
        "Accordion" => {
            render_accordion(s, cx, spec, node, &node_key, session_id, deck, depth, visited)
        }
        "Steps" => render_steps(cx, &node.props, &node_key),
        "Callout" => render_callout(cx, &node.props, &node_key),
        "Code" => render_code(s, cx, &node.props, &node_key),
        "Diff" => render_diff(cx, &node.props, &node_key),
        "Excerpt" => render_excerpt(s, cx, &node.props, &node_key),
        "Tree" => {
            if prop_str(&node.props, "layout").is_some_and(|l| l != "list") {
                diagrams::render_diagram(s, cx, "TreeDiagram", &node.props, &node_key, session_id)
            } else {
                render_tree(s, cx, &node.props, &node_key)
            }
        }
        "Glossary" => render_glossary(cx, &node.props, &node_key),
        "Quote" => render_quote(cx, &node.props, &node_key),
        "Image" => render_image(s, cx, &node.props, &node_key),
        "LinkList" => render_link_list(cx, &node.props, &node_key),
        "Tags" => render_tags(cx, &node.props, &node_key),
        "Gauge" => render_gauge(cx, &node.props, &node_key),
        "Sparkline" => render_sparkline(cx, &node.props, &node_key),
        "Person" => render_person(cx, &node.props, &node_key),
        "FileList" => render_file_list(cx, &node.props, &node_key),
        "Calendar" => render_calendar(cx, &node.props, &node_key),
        "Model3D" => render_model3d(s, cx, &node.props, &node_key, session_id),
        "Scene3D" => render_scene3d(s, cx, &node.props, &node_key, session_id),
        "ActionButton" => render_action_button(s, cx, &node.props, &node_key, deck),
        "StreamControls" => render_stream_controls(s, cx, &node.props, &node_key, deck),
        "ResultBanner" => render_result_banner(s, cx, &node.props, &node_key, deck),
        other => render_unknown_chip(cx, other, &node_key),
    };

    visited.remove(node_id);
    out.min_w(0.0)
}

// ---------------------------------------------------------------------------
// Shared typography, tone, and prop helpers
// ---------------------------------------------------------------------------

#[inline]
fn sans(size: f32, lh: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh).family(font::SANS)
}

#[inline]
fn mono(size: f32, lh: f32, weight: f32) -> TextStyle {
    TextStyle::new(size, weight).lh(lh).mono()
}

#[inline]
fn tnum(style: TextStyle) -> TextStyle {
    style.features("'tnum' 1")
}

#[inline]
fn prop_str<'a>(props: &'a Value, key: &str) -> Option<&'a str> {
    props.get(key).and_then(Value::as_str)
}

#[inline]
fn prop_f64(props: &Value, key: &str) -> Option<f64> {
    props.get(key).and_then(Value::as_f64).filter(|v| v.is_finite())
}

#[inline]
fn prop_i64(props: &Value, key: &str) -> Option<i64> {
    props.get(key).and_then(Value::as_i64)
}

#[inline]
fn prop_bool(props: &Value, key: &str) -> Option<bool> {
    props.get(key).and_then(Value::as_bool)
}

fn value_to_display(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Semantic tone palette `(bg, border, fg)` matching `Tag.tsx` / `registry.tsx`.
pub fn tone_colors(t: &Tok, tone: &str) -> (Color, Color, Color) {
    match tone {
        "info" | "accent" | "active" => (t.status_info_bg, t.status_info_border, t.status_info_fg),
        "success" | "ok" | "done" | "added" | "up" => {
            (t.status_success_bg, t.status_success_border, t.status_success_fg)
        }
        "warning" | "warn" | "modified" | "stale" => {
            (t.status_warning_bg, t.status_warning_border, t.status_warning_fg)
        }
        "danger" | "error" | "deleted" | "down" => {
            (t.status_danger_bg, t.status_danger_border, t.status_danger_fg)
        }
        _ => (t.bg_layer_2, t.border_default, t.fg_secondary),
    }
}

/// Shared `Tag` / `Badge` pill component (ports `Tag.tsx`).
pub fn render_tag(cx: &Cx<State>, label: &str, tone: &str) -> El {
    let t = tok(cx);
    let (bg, border, fg) = tone_colors(t, tone);
    row()
        .w_fit()
        .items_center()
        .px(8.0)
        .py(2.0)
        .radius(9999.0)
        .fill(bg)
        .border(1.0, border.alpha(0.55))
        .child(text(label).font(sans(11.0, 15.0, 500.0)).color(fg))
}

fn gap_px(name: Option<&str>, default: f32) -> f32 {
    match name {
        Some("none") => 0.0,
        Some("xs") => 4.0,
        Some("sm") => 8.0,
        Some("md") => 12.0,
        Some("lg") => 16.0,
        _ => default,
    }
}

fn render_unknown_chip(cx: &Cx<State>, kind: &str, key: &str) -> El {
    let t = tok(cx);
    row()
        .key(key)
        .w_fit()
        .items_center()
        .gap(6.0)
        .px(8.0)
        .py(4.0)
        .radius(6.0)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .child(
            text(format!("Unsupported surface component: {kind}"))
                .font(mono(11.0, 15.0, 400.0))
                .color(t.fg_tertiary),
        )
}

// ---------------------------------------------------------------------------
// Containers: Card, Stack, Grid, Tabs, Accordion
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn render_card(
    s: &State,
    cx: &mut Cx<State>,
    spec: &SurfaceSpec,
    node: &SurfaceElement,
    key: &str,
    session_id: &str,
    deck: Option<&DeckInteractCtx>,
    depth: usize,
    visited: &mut BTreeSet<String>,
) -> El {
    let t = tok(cx);
    let tone = prop_str(&node.props, "tone").unwrap_or("default");
    let (bg, border) = match tone {
        "muted" => (t.bg_layer_2.alpha(0.6), t.border_subtle),
        "accent" => (t.status_info_bg, t.status_info_border.alpha(0.65)),
        _ => (t.bg_layer_1, t.border_default),
    };
    let pad = match prop_str(&node.props, "padding") {
        Some("none") => 0.0,
        Some("sm") => 10.0,
        _ => 14.0,
    };

    let mut card = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .radius(10.0)
        .clip_rounded(10.0)
        .fill(bg)
        .border(1.0, border);

    let title = prop_str(&node.props, "title").filter(|v| !v.is_empty());
    let subtitle = prop_str(&node.props, "subtitle").filter(|v| !v.is_empty());
    if title.is_some() || subtitle.is_some() {
        let mut hdr = col()
            .w_full()
            .min_w(0.0)
            .px(14.0)
            .py(10.0)
            .gap(2.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
        if let Some(title) = title {
            hdr = hdr.child(
                text(title)
                    .font(sans(13.0, 18.0, 600.0))
                    .color(t.fg_primary)
                    .wrap(),
            );
        }
        if let Some(sub) = subtitle {
            hdr = hdr.child(
                text(sub)
                    .font(sans(11.5, 16.0, 400.0))
                    .color(t.fg_secondary)
                    .wrap(),
            );
        }
        card = card.child(hdr);
    }

    if !node.children.is_empty() {
        let mut body = col().w_full().min_w(0.0).padding(pad).gap(10.0);
        for cid in &node.children {
            let child_el = render_node_inner(s, cx, spec, cid, key, session_id, deck, depth + 1, visited);
            body = body.child(child_el.min_w(0.0));
        }
        card = card.child(body);
    }

    if let Some(footer) = prop_str(&node.props, "footer").filter(|v| !v.is_empty()) {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .px(14.0)
                .py(8.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text(footer)
                        .font(sans(11.0, 15.0, 400.0))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    }

    card
}

#[allow(clippy::too_many_arguments)]
fn render_stack(
    s: &State,
    cx: &mut Cx<State>,
    spec: &SurfaceSpec,
    node: &SurfaceElement,
    key: &str,
    session_id: &str,
    deck: Option<&DeckInteractCtx>,
    depth: usize,
    visited: &mut BTreeSet<String>,
) -> El {
    let horizontal = prop_str(&node.props, "direction") == Some("horizontal");
    let gap = gap_px(prop_str(&node.props, "gap"), 10.0);
    let align = prop_str(&node.props, "align").unwrap_or("stretch");
    let justify = prop_str(&node.props, "justify").unwrap_or("start");
    let should_wrap = prop_bool(&node.props, "wrap").unwrap_or(horizontal);

    let mut container = if horizontal {
        let r = row().key(key).w_full().min_w(0.0).gap(gap);
        if should_wrap { r.flex_wrap() } else { r }
    } else {
        col().key(key).w_full().min_w(0.0).gap(gap)
    };

    container = match align {
        "start" => container.items_start(),
        "center" => container.items_center(),
        "end" => container.items_end(),
        _ => container.items_stretch(),
    };
    container = match justify {
        "center" => container.justify_center(),
        "end" => container.justify_end(),
        "between" => container.justify_between(),
        _ => container.justify_start(),
    };

    for cid in &node.children {
        let child = render_node_inner(s, cx, spec, cid, key, session_id, deck, depth + 1, visited);
        container = container.child(child.min_w(0.0));
    }

    container
}

#[allow(clippy::too_many_arguments)]
fn render_grid(
    s: &State,
    cx: &mut Cx<State>,
    spec: &SurfaceSpec,
    node: &SurfaceElement,
    key: &str,
    session_id: &str,
    deck: Option<&DeckInteractCtx>,
    depth: usize,
    visited: &mut BTreeSet<String>,
) -> El {
    let cols = prop_i64(&node.props, "columns").unwrap_or(2).clamp(1, 6) as usize;
    let gap = gap_px(prop_str(&node.props, "gap"), 10.0);

    let mut rendered: Vec<El> = Vec::with_capacity(node.children.len());
    for cid in &node.children {
        rendered.push(render_node_inner(
            s,
            cx,
            spec,
            cid,
            key,
            session_id,
            deck,
            depth + 1,
            visited,
        ));
    }

    let mut outer = col().key(key).w_full().min_w(0.0).gap(gap);
    let mut iter = rendered.into_iter();
    let mut row_idx = 0usize;
    loop {
        let mut row_cells: Vec<El> = Vec::with_capacity(cols);
        for _ in 0..cols {
            if let Some(cell) = iter.next() {
                row_cells.push(col().grow(1.0).min_w(0.0).child(cell.min_w(0.0)));
            } else {
                break;
            }
        }
        if row_cells.is_empty() {
            break;
        }
        while row_cells.len() < cols {
            row_cells.push(el().grow(1.0).min_w(0.0));
        }
        outer = outer.child(
            row()
                .key(format!("{key}/r{row_idx}"))
                .w_full()
                .min_w(0.0)
                .gap(gap)
                .items_stretch()
                .children(row_cells),
        );
        row_idx += 1;
    }

    outer
}

#[allow(clippy::too_many_arguments)]
fn render_tabs(
    s: &State,
    cx: &mut Cx<State>,
    spec: &SurfaceSpec,
    node: &SurfaceElement,
    key: &str,
    session_id: &str,
    deck: Option<&DeckInteractCtx>,
    depth: usize,
    visited: &mut BTreeSet<String>,
) -> El {
    let t = tok(cx);
    let labels: Vec<String> = node
        .props
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(value_to_display).collect())
        .unwrap_or_default();
    if labels.is_empty() {
        return el().key(key);
    }

    let state_key = format!("{key}/tab");
    let default_idx = prop_i64(&node.props, "defaultIndex")
        .unwrap_or(0)
        .clamp(0, labels.len().saturating_sub(1) as i64) as usize;
    let active = if s.ui.is_open(&state_key) {
        s.ui.highlighted_index(&state_key).min(labels.len() - 1)
    } else {
        default_idx
    };

    let mut bar = row()
        .w_full()
        .min_w(0.0)
        .gap(2.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .scroll_x();

    for (idx, label) in labels.iter().enumerate() {
        let is_active = idx == active;
        let tab_state_key = state_key.clone();
        let mut btn = row()
            .key(format!("{key}/tab/{idx}"))
            .items_center()
            .px(10.0)
            .py(7.0)
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_2.alpha(0.55))
            .press_on_return()
            .label(label.clone())
            .on_press(move |s: &mut State| {
                s.ui.open(tab_state_key.clone());
                s.ui.set_highlighted_index(tab_state_key.clone(), idx);
            })
            .child(
                text(label.clone())
                    .font(sans(12.0, 16.0, if is_active { 600.0 } else { 400.0 }))
                    .color(if is_active { t.fg_primary } else { t.fg_secondary }),
            );
        if is_active {
            btn = btn.border_sides([0.0, 0.0, 2.0, 0.0], t.fg_accent);
        }
        bar = bar.child(btn);
    }

    let mut container = col().key(key).w_full().min_w(0.0).gap(10.0).child(bar);
    if let Some(cid) = node.children.get(active) {
        let panel = render_node_inner(s, cx, spec, cid, key, session_id, deck, depth + 1, visited);
        container = container.child(panel.min_w(0.0));
    }
    container
}

#[allow(clippy::too_many_arguments)]
fn render_accordion(
    s: &State,
    cx: &mut Cx<State>,
    spec: &SurfaceSpec,
    node: &SurfaceElement,
    key: &str,
    session_id: &str,
    deck: Option<&DeckInteractCtx>,
    depth: usize,
    visited: &mut BTreeSet<String>,
) -> El {
    let t = tok(cx);
    let titles: Vec<String> = node
        .props
        .get("titles")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(value_to_display).collect())
        .unwrap_or_default();
    let default_open = prop_bool(&node.props, "defaultOpen").unwrap_or(false);

    let mut list = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .radius(8.0)
        .clip_rounded(8.0)
        .border(1.0, t.border_subtle)
        .fill(t.bg_layer_1);

    for (idx, title) in titles.iter().enumerate() {
        let item_key = format!("{key}/acc/{idx}");
        let toggled = s.ui.is_open(&item_key);
        let is_open = if default_open { !toggled } else { toggled };
        let toggle_key = item_key.clone();

        let chevron = if is_open {
            icons::chevron_down(14.0, t.fg_secondary)
        } else {
            icons::chevron_right(14.0, t.fg_secondary)
        };

        let mut header = row()
            .key(format!("{item_key}/hdr"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(12.0)
            .py(9.0)
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_2.alpha(0.5))
            .press_on_return()
            .label(title.clone())
            .on_press(move |s: &mut State| {
                s.ui.toggle(toggle_key.clone());
            })
            .child(
                text(title.clone())
                    .font(sans(12.5, 18.0, 500.0))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            )
            .child(chevron);

        if idx > 0 {
            header = header.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        }

        list = list.child(header);

        if is_open {
            if let Some(cid) = node.children.get(idx) {
                let body_el =
                    render_node_inner(s, cx, spec, cid, key, session_id, deck, depth + 1, visited);
                list = list.child(
                    col()
                        .key(format!("{item_key}/body"))
                        .w_full()
                        .min_w(0.0)
                        .px(12.0)
                        .py(10.0)
                        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                        .child(body_el.min_w(0.0)),
                );
            }
        }
    }

    list
}

// ---------------------------------------------------------------------------
// Typography, status, & feedback: Separator, Heading, Text, Alert, Callout, Quote
// ---------------------------------------------------------------------------

fn render_separator(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    if let Some(label) = prop_str(props, "label").filter(|s| !s.is_empty()) {
        row()
            .key(key)
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .py(4.0)
            .child(hairline(t.border_subtle).grow(1.0))
            .child(
                text(label.to_uppercase())
                    .font(sans(10.0, 14.0, 500.0).tracking(0.8))
                    .color(t.fg_tertiary),
            )
            .child(hairline(t.border_subtle).grow(1.0))
    } else {
        row()
            .key(key)
            .w_full()
            .py(4.0)
            .child(hairline(t.border_subtle).w_full())
    }
}

fn render_heading(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let content = prop_str(props, "text").unwrap_or("");
    let level = prop_i64(props, "level").unwrap_or(2).clamp(1, 4);
    let (style, color, display) = match level {
        1 => (sans(18.0, 24.0, 600.0), t.fg_primary, content.to_owned()),
        2 => (sans(15.0, 20.0, 600.0), t.fg_primary, content.to_owned()),
        3 => (sans(13.5, 18.0, 600.0), t.fg_primary, content.to_owned()),
        _ => (
            sans(11.5, 16.0, 600.0).tracking(0.5),
            t.fg_secondary,
            content.to_uppercase(),
        ),
    };
    text(display).key(key).font(style).color(color).wrap()
}

fn render_text(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let content = prop_str(props, "text")
        .or_else(|| prop_str(props, "content"))
        .unwrap_or("");
    let variant = prop_str(props, "variant").unwrap_or("body");
    let align = prop_str(props, "align").unwrap_or("left");

    let inner = match variant {
        "lead" => text(content)
            .font(sans(14.5, 22.0, 400.0))
            .color(t.fg_primary)
            .wrap(),
        "muted" => text(content)
            .font(sans(12.5, 19.0, 400.0))
            .color(t.fg_secondary)
            .wrap(),
        "caption" => text(content)
            .font(sans(11.0, 16.0, 400.0))
            .color(t.fg_tertiary)
            .wrap(),
        "code" => row()
            .w_fit()
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .fill(t.bg_layer_2)
            .child(
                text(content)
                    .font(mono(12.0, 18.0, 400.0))
                    .color(t.fg_primary)
                    .wrap(),
            ),
        _ => text(content)
            .font(sans(13.0, 20.0, 400.0))
            .color(t.fg_primary)
            .wrap(),
    };

    let mut wrapper = row().key(key).w_full().min_w(0.0);
    wrapper = match align {
        "center" => wrapper.justify_center(),
        "right" => wrapper.justify_end(),
        _ => wrapper.justify_start(),
    };
    wrapper.child(inner.min_w(0.0))
}

fn render_alert(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let title = prop_str(props, "title").unwrap_or("");
    let body = prop_str(props, "message")
        .or_else(|| prop_str(props, "body"))
        .filter(|s| !s.is_empty());
    let tone = prop_str(props, "type")
        .or_else(|| prop_str(props, "tone"))
        .unwrap_or("info");
    let (bg, border, fg) = tone_colors(t, tone);
    let icon = match tone {
        "success" => icons::check_circle_2(15.0, fg),
        "warning" => icons::triangle_alert(15.0, fg),
        "danger" | "error" => icons::circle_x(15.0, fg),
        _ => icons::info(15.0, fg),
    };

    let mut text_col = col().grow(1.0).min_w(0.0).gap(3.0);
    if !title.is_empty() {
        text_col = text_col.child(
            text(title)
                .font(sans(12.5, 18.0, 600.0))
                .color(fg)
                .wrap(),
        );
    }
    if let Some(body) = body {
        text_col = text_col.child(
            text(body)
                .font(sans(12.0, 18.0, 400.0))
                .color(t.fg_primary)
                .wrap(),
        );
    }

    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(10.0)
        .px(12.0)
        .py(10.0)
        .radius(8.0)
        .fill(bg)
        .border(1.0, border.alpha(0.55))
        .child(el().pt(1.5).child(icon))
        .child(text_col)
}

fn render_callout(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let tone = prop_str(props, "variant")
        .or_else(|| prop_str(props, "tone"))
        .unwrap_or("note");
    let title = prop_str(props, "title").filter(|s| !s.is_empty());
    let body = prop_str(props, "text")
        .or_else(|| prop_str(props, "body"))
        .unwrap_or("");
    let (bg, border, fg) = match tone {
        "tip" => (t.status_success_bg, t.status_success_border, t.status_success_fg),
        "warning" => (t.status_warning_bg, t.status_warning_border, t.status_warning_fg),
        "danger" => (t.status_danger_bg, t.status_danger_border, t.status_danger_fg),
        "info" => (t.status_info_bg, t.status_info_border, t.status_info_fg),
        _ => (t.bg_layer_2.alpha(0.55), t.border_strong, t.fg_primary),
    };
    let icon = match tone {
        "tip" => icons::lightbulb(14.0, fg),
        "warning" => icons::triangle_alert(14.0, fg),
        "danger" => icons::circle_x(14.0, fg),
        _ => icons::info(14.0, fg),
    };

    let mut body_col = col().grow(1.0).min_w(0.0).gap(4.0);
    if let Some(title) = title {
        body_col = body_col.child(
            text(title)
                .font(sans(12.5, 18.0, 600.0))
                .color(fg)
                .wrap(),
        );
    }
    body_col = body_col.child(
        text(body)
            .font(sans(12.5, 19.0, 400.0))
            .color(t.fg_primary)
            .wrap(),
    );

    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(10.0)
        .px(12.0)
        .py(10.0)
        .radius(6.0)
        .fill(bg)
        .border_sides([0.0, 0.0, 0.0, 3.0], border)
        .child(el().pt(2.0).child(icon))
        .child(body_col)
}

fn render_quote(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let body = prop_str(props, "text").unwrap_or("");
    let attr = prop_str(props, "attribution").filter(|s| !s.is_empty());
    let src = prop_str(props, "source").filter(|s| !s.is_empty());

    let mut q = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .pl(12.0)
        .py(4.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 0.0, 2.0], t.border_strong)
        .child(
            text(body)
                .font(sans(13.5, 21.0, 400.0).italic())
                .color(t.fg_primary)
                .wrap(),
        );

    if attr.is_some() || src.is_some() {
        let mut byline = String::new();
        if let Some(a) = attr {
            byline.push_str("— ");
            byline.push_str(a);
        }
        if let Some(s) = src {
            if !byline.is_empty() {
                byline.push_str(", ");
            }
            byline.push_str(s);
        }
        q = q.child(
            text(byline)
                .font(sans(11.5, 16.0, 400.0))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }

    q
}

// ---------------------------------------------------------------------------
// Data & metrics: Table, KeyValueList, Metric, MetricGrid, Progress, Bars,
// Gauge, Sparkline, Person, Calendar
// ---------------------------------------------------------------------------

struct TableCol {
    key: String,
    label: String,
    align: String,
}

fn render_table(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let compact = prop_bool(props, "compact").unwrap_or(false);
    let caption = prop_str(props, "caption").filter(|s| !s.is_empty());
    let cell_py = if compact { 5.0 } else { 8.0 };

    let cols: Vec<TableCol> = props
        .get("columns")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(idx, item)| match item {
                    Value::String(s) => TableCol {
                        key: s.clone(),
                        label: s.clone(),
                        align: "left".to_owned(),
                    },
                    Value::Object(m) => {
                        let k = m
                            .get("key")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| idx.to_string());
                        let label = m
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| k.clone());
                        let align = m
                            .get("align")
                            .and_then(Value::as_str)
                            .unwrap_or("left")
                            .to_owned();
                        TableCol { key: k, label, align }
                    }
                    _ => TableCol {
                        key: idx.to_string(),
                        label: value_to_display(item),
                        align: "left".to_owned(),
                    },
                })
                .collect()
        })
        .unwrap_or_default();

    let rows = props
        .get("rows")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if cols.is_empty() {
        return el().key(key);
    }

    let mut table = col().w_full().min_w(0.0);

    // Header row
    let mut header = row()
        .w_full()
        .min_w(0.0)
        .fill(t.bg_layer_2.alpha(0.45))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_default);

    for (ci, c) in cols.iter().enumerate() {
        let mut cell = row()
            .key(format!("{key}/th/{ci}"))
            .grow(1.0)
            .min_w(72.0)
            .px(10.0)
            .py(cell_py)
            .items_center();
        cell = match c.align.as_str() {
            "right" => cell.justify_end(),
            "center" => cell.justify_center(),
            _ => cell.justify_start(),
        };
        cell = cell.child(
            text(c.label.clone())
                .font(sans(11.0, 15.0, 600.0))
                .color(t.fg_secondary)
                .wrap(),
        );
        header = header.child(cell);
    }
    table = table.child(header);

    // Body rows
    for (ri, rval) in rows.iter().enumerate() {
        let mut row_el = row()
            .key(format!("{key}/tr/{ri}"))
            .w_full()
            .min_w(0.0)
            .items_start()
            .hover_fill(t.bg_layer_2.alpha(0.3));
        if ri > 0 {
            row_el = row_el.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        }

        for (ci, c) in cols.iter().enumerate() {
            let cell_text = match rval {
                Value::Array(arr) => arr.get(ci).map(value_to_display).unwrap_or_default(),
                Value::Object(map) => map
                    .get(&c.key)
                    .or_else(|| map.get(&c.label))
                    .map(value_to_display)
                    .unwrap_or_default(),
                other => {
                    if ci == 0 {
                        value_to_display(other)
                    } else {
                        String::new()
                    }
                }
            };

            let style = if c.align == "right" {
                tnum(sans(12.0, 17.0, 400.0))
            } else {
                sans(12.0, 17.0, 400.0)
            };

            let mut cell = row()
                .key(format!("{key}/td/{ri}/{ci}"))
                .grow(1.0)
                .min_w(72.0)
                .px(10.0)
                .py(cell_py);
            cell = match c.align.as_str() {
                "right" => cell.justify_end(),
                "center" => cell.justify_center(),
                _ => cell.justify_start(),
            };
            cell = cell.child(
                text(cell_text)
                    .font(style)
                    .color(t.fg_primary)
                    .wrap(),
            );
            row_el = row_el.child(cell);
        }

        table = table.child(row_el);
    }

    let frame = col()
        .w_full()
        .min_w(0.0)
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .scroll_x()
        .child(table);

    let mut outer = col().key(key).w_full().min_w(0.0).gap(6.0).child(frame);
    if let Some(cap) = caption {
        outer = outer.child(
            text(cap)
                .font(sans(11.0, 15.0, 400.0))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }
    outer
}

fn render_kv_list(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let cols = prop_i64(props, "columns").unwrap_or(1).clamp(1, 2) as usize;
    let dividers = prop_bool(props, "dividers").unwrap_or(true);

    let render_item = |idx: usize, item: &Value| -> El {
        let k = item
            .get("key")
            .or_else(|| item.get("label"))
            .map(value_to_display)
            .unwrap_or_default();
        let v = item.get("value").map(value_to_display).unwrap_or_default();
        let is_mono = item.get("mono").and_then(Value::as_bool).unwrap_or(false);
        let tone = item.get("tone").and_then(Value::as_str);

        let val_el = if let Some(tone) = tone {
            render_tag(cx, &v, tone)
        } else {
            let st = if is_mono {
                mono(12.0, 17.0, 500.0)
            } else {
                tnum(sans(12.5, 18.0, 500.0))
            };
            text(v).font(st).color(t.fg_primary).wrap()
        };

        let mut r = row()
            .key(format!("{key}/kv/{idx}"))
            .w_full()
            .min_w(0.0)
            .items_start()
            .justify_between()
            .gap(12.0)
            .py(6.0);
        if dividers && idx > 0 && cols == 1 {
            r = r.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        }
        r.child(
            text(k)
                .font(sans(12.0, 17.0, 400.0))
                .color(t.fg_secondary)
                .min_w(0.0)
                .wrap(),
        )
        .child(val_el.min_w(0.0))
    };

    if cols == 2 {
        let mut outer = col().key(key).w_full().min_w(0.0).gap(6.0);
        for (ri, chunk) in items.chunks(2).enumerate() {
            let mut r = row()
                .key(format!("{key}/kvr/{ri}"))
                .w_full()
                .min_w(0.0)
                .gap(16.0);
            for (ci, item) in chunk.iter().enumerate() {
                r = r.child(col().grow(1.0).min_w(0.0).child(render_item(ri * 2 + ci, item)));
            }
            if chunk.len() == 1 {
                r = r.child(el().grow(1.0).min_w(0.0));
            }
            outer = outer.child(r);
        }
        outer
    } else {
        let mut outer = col().key(key).w_full().min_w(0.0);
        for (idx, item) in items.iter().enumerate() {
            outer = outer.child(render_item(idx, item));
        }
        outer
    }
}

fn render_metric(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let label = prop_str(props, "label").unwrap_or("");
    let val = props.get("value").map(value_to_display).unwrap_or_default();
    let delta = prop_str(props, "delta").filter(|s| !s.is_empty());
    let trend = prop_str(props, "trend").unwrap_or("flat");
    let tone = prop_str(props, "tone");
    let hint = prop_str(props, "hint").filter(|s| !s.is_empty());

    let delta_color = if let Some(tone) = tone {
        tone_colors(t, tone).2
    } else {
        match trend {
            "up" => t.status_success_fg,
            "down" => t.status_danger_fg,
            _ => t.fg_tertiary,
        }
    };

    let mut card = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .padding(12.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(
            text(label)
                .font(sans(11.0, 15.0, 500.0))
                .color(t.fg_secondary)
                .wrap(),
        );

    let mut val_row = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(8.0)
        .child(
            text(val)
                .font(tnum(sans(22.0, 26.0, 600.0)))
                .color(t.fg_primary),
        );

    if let Some(d) = delta {
        let arrow = match trend {
            "up" => Some(icons::trending_up(13.0, delta_color)),
            "down" => Some(icons::trending_down(13.0, delta_color)),
            _ => Some(icons::minus(12.0, delta_color)),
        };
        let mut pill = row().items_center().gap(3.0);
        if let Some(ic) = arrow {
            pill = pill.child(ic);
        }
        pill = pill.child(
            text(d)
                .font(tnum(sans(11.5, 16.0, 500.0)))
                .color(delta_color),
        );
        val_row = val_row.child(pill);
    }

    card = card.child(val_row);

    if let Some(hint) = hint {
        card = card.child(
            text(hint)
                .font(sans(11.0, 15.0, 400.0))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }
    card
}

fn render_metric_grid(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let cols = prop_i64(props, "columns")
        .unwrap_or_else(|| items.len().clamp(2, 4) as i64)
        .clamp(2, 4) as usize;

    let mut outer = col().key(key).w_full().min_w(0.0).gap(10.0);
    for (ri, chunk) in items.chunks(cols).enumerate() {
        let mut r = row()
            .key(format!("{key}/mg/{ri}"))
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .items_stretch();
        for (ci, item) in chunk.iter().enumerate() {
            let mkey = format!("{key}/m/{}", ri * cols + ci);
            r = r.child(col().grow(1.0).min_w(0.0).child(render_metric(cx, item, &mkey).min_w(0.0)));
        }
        for _ in chunk.len()..cols {
            r = r.child(el().grow(1.0).min_w(0.0));
        }
        outer = outer.child(r);
    }
    outer
}

fn render_progress(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let label = prop_str(props, "label").filter(|s| !s.is_empty());
    let detail = prop_str(props, "detail").filter(|s| !s.is_empty());
    let value = prop_f64(props, "value").unwrap_or(0.0).clamp(0.0, 100.0);
    let show_value = prop_bool(props, "showValue").unwrap_or(true);
    let tone = prop_str(props, "tone").unwrap_or("accent");
    let fill_color = match tone {
        "success" => t.status_success_fg,
        "warning" => t.status_warning_fg,
        "danger" => t.status_danger_fg,
        "info" => t.status_info_fg,
        _ => t.fg_accent,
    };

    let mut outer = col().key(key).w_full().min_w(0.0).gap(5.0);
    if label.is_some() || show_value {
        let mut hdr = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0);
        hdr = hdr.child(
            text(label.unwrap_or(""))
                .font(sans(12.0, 16.0, 500.0))
                .color(t.fg_primary)
                .min_w(0.0)
                .wrap(),
        );
        if show_value {
            hdr = hdr.child(
                text(format!("{value:.0}%"))
                    .font(tnum(sans(11.5, 16.0, 500.0)))
                    .color(t.fg_secondary),
            );
        }
        outer = outer.child(hdr);
    }

    let frac = (value / 100.0) as f32;
    let track = row()
        .w_full()
        .h(7.0)
        .radius(9999.0)
        .clip_rounded(9999.0)
        .fill(t.bg_layer_2)
        .child(el().w_frac(frac).h_full().radius(9999.0).fill(fill_color));
    outer = outer.child(track);

    if let Some(detail) = detail {
        outer = outer.child(
            text(detail)
                .font(sans(11.0, 15.0, 400.0))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }
    outer
}

fn render_bars(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let unit = prop_str(props, "unit").unwrap_or("");
    let explicit_max = prop_f64(props, "max");
    let computed_max = items
        .iter()
        .filter_map(|it| it.get("value").and_then(Value::as_f64))
        .fold(0.0_f64, f64::max);
    let max_val = explicit_max.unwrap_or(computed_max).max(1e-9);

    let mut outer = col().key(key).w_full().min_w(0.0).gap(8.0);
    for (idx, item) in items.iter().enumerate() {
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or("");
        let val = item.get("value").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
        let display = item
            .get("display")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if unit.is_empty() {
                    format!("{val}")
                } else {
                    format!("{val}{unit}")
                }
            });
        let tone = item.get("tone").and_then(Value::as_str).unwrap_or("accent");
        let bar_color = match tone {
            "success" => t.status_success_fg,
            "warning" => t.status_warning_fg,
            "danger" => t.status_danger_fg,
            "info" => t.status_info_fg,
            _ => t.fg_accent,
        };
        let frac = (val / max_val).clamp(0.0, 1.0) as f32;

        let item_el = col()
            .key(format!("{key}/bar/{idx}"))
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .child(
                        text(label)
                            .font(sans(12.0, 16.0, 500.0))
                            .color(t.fg_primary)
                            .min_w(0.0)
                            .wrap(),
                    )
                    .child(
                        text(display)
                            .font(tnum(sans(11.5, 16.0, 500.0)))
                            .color(t.fg_secondary),
                    ),
            )
            .child(
                row()
                    .w_full()
                    .h(6.0)
                    .radius(9999.0)
                    .clip_rounded(9999.0)
                    .fill(t.bg_layer_2)
                    .child(el().w_frac(frac).h_full().radius(9999.0).fill(bar_color)),
            );
        outer = outer.child(item_el);
    }
    outer
}

fn render_gauge(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let label = prop_str(props, "label").filter(|s| !s.is_empty());
    let unit = prop_str(props, "unit").unwrap_or("");
    let min = prop_f64(props, "min").unwrap_or(0.0);
    let max = prop_f64(props, "max").unwrap_or(100.0);
    let value = prop_f64(props, "value").unwrap_or(min);
    let tone = prop_str(props, "tone").unwrap_or("accent");
    let arc_color = match tone {
        "success" => t.status_success_fg,
        "warning" => t.status_warning_fg,
        "danger" => t.status_danger_fg,
        "info" => t.status_info_fg,
        _ => t.fg_accent,
    };

    let span = (max - min).abs().max(1e-9);
    let frac = ((value - min) / span).clamp(0.0, 1.0) as f32;

    let w = 136.0_f32;
    let h = 76.0_f32;
    let cx_pt = w * 0.5;
    let cy_pt = h - 10.0;
    let radius = 52.0_f32;

    let track_path = Path::arc([cx_pt, cy_pt], radius, PI, 2.0 * PI);
    let mut shape = Shape::new()
        .view_box(w, h)
        .stroke_path(&track_path, 9.0, LineCap::Round, t.bg_layer_2);
    if frac > 0.005 {
        let active_path = Path::arc([cx_pt, cy_pt], radius, PI, PI + PI * frac);
        shape = shape.stroke_path(&active_path, 9.0, LineCap::Round, arc_color);
    }

    let formatted = if (value.fract()).abs() < 1e-6 {
        format!("{value:.0}{unit}")
    } else {
        format!("{value:.1}{unit}")
    };

    let mut box_el = col()
        .key(key)
        .w_fit()
        .items_center()
        .gap(4.0)
        .padding(10.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(canvas(shape).size(w, h).a11y_hidden())
        .child(
            text(formatted)
                .font(tnum(sans(18.0, 22.0, 600.0)))
                .color(t.fg_primary),
        );

    if let Some(label) = label {
        box_el = box_el.child(
            text(label)
                .font(sans(11.0, 15.0, 500.0))
                .color(t.fg_secondary)
                .wrap(),
        );
    }
    box_el
}

fn render_sparkline(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let values: Vec<f64> = props
        .get("values")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_f64)
                .filter(|n| n.is_finite())
                .collect()
        })
        .unwrap_or_default();
    if values.len() < 2 {
        return el().key(key);
    }

    let label = prop_str(props, "label").filter(|s| !s.is_empty());
    let display_val = props.get("value").map(value_to_display).filter(|s| !s.is_empty());
    let tone = prop_str(props, "tone").unwrap_or("accent");
    let line_color = match tone {
        "success" => t.status_success_fg,
        "warning" => t.status_warning_fg,
        "danger" => t.status_danger_fg,
        "info" => t.status_info_fg,
        _ => t.fg_accent,
    };

    let w = 112.0_f32;
    let h = prop_f64(props, "height").unwrap_or(34.0).clamp(18.0, 96.0) as f32;
    let min_v = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = (max_v - min_v).max(1e-9);

    let pad = 3.0_f32;
    let step_x = (w - pad * 2.0) / (values.len() - 1) as f32;
    let pts: Vec<[f32; 2]> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let x = pad + i as f32 * step_x;
            let norm = ((v - min_v) / span) as f32;
            let y = (h - pad) - norm * (h - pad * 2.0);
            [x, y]
        })
        .collect();

    let shape = Shape::new()
        .view_box(w, h)
        .stroke(pts, 1.75, line_color);

    let mut r = row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .clip_x()
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle);

    if label.is_some() || display_val.is_some() {
        let mut left = col().grow(1.0).min_w(0.0).gap(2.0);
        if let Some(l) = label {
            left = left.child(
                text(l)
                    .font(sans(11.0, 15.0, 500.0))
                    .color(t.fg_secondary)
                    .min_w(0.0)
                    .truncate(),
            );
        }
        if let Some(v) = display_val {
            left = left.child(
                text(v)
                    .font(tnum(sans(14.0, 18.0, 600.0)))
                    .color(t.fg_primary)
                    .min_w(0.0)
                    .truncate(),
            );
        }
        r = r.child(left);
    }

    r.child(canvas(shape).size(w, h).a11y_hidden())
}

fn render_person(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let name = prop_str(props, "name").unwrap_or("");
    let role = prop_str(props, "role").filter(|s| !s.is_empty());
    let org = prop_str(props, "org").filter(|s| !s.is_empty());
    let email = prop_str(props, "email").filter(|s| !s.is_empty());
    let status = prop_str(props, "status").filter(|s| !s.is_empty());

    let initials: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();

    let avatar = row()
        .size(34.0, 34.0)
        .radius(9999.0)
        .items_center()
        .justify_center()
        .fill(t.status_info_bg)
        .border(1.0, t.status_info_border.alpha(0.5))
        .child(if initials.is_empty() {
            icons::user(15.0, t.status_info_fg)
        } else {
            text(initials)
                .font(sans(12.0, 14.0, 600.0))
                .color(t.status_info_fg)
        });

    let mut info = col().grow(1.0).min_w(0.0).gap(2.0);
    let mut name_row = row().items_center().flex_wrap().gap(6.0).child(
        text(name)
            .font(sans(13.0, 18.0, 600.0))
            .color(t.fg_primary),
    );
    if let Some(st) = status {
        name_row = name_row.child(render_tag(cx, st, "neutral"));
    }
    info = info.child(name_row);

    let sub = match (role, org) {
        (Some(r), Some(o)) => Some(format!("{r} · {o}")),
        (Some(r), None) => Some(r.to_owned()),
        (None, Some(o)) => Some(o.to_owned()),
        (None, None) => None,
    };
    if let Some(sub) = sub {
        info = info.child(
            text(sub)
                .font(sans(11.5, 16.0, 400.0))
                .color(t.fg_secondary)
                .wrap(),
        );
    }
    if let Some(email) = email {
        info = info.child(
            text(email)
                .font(mono(11.0, 15.0, 400.0))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }

    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(10.0)
        .padding(10.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(avatar)
        .child(info)
}

fn render_calendar(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let title = prop_str(props, "title").filter(|s| !s.is_empty());
    let items = props
        .get("days")
        .or_else(|| props.get("items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut outer = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .padding(10.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle);

    if let Some(title) = title {
        outer = outer.child(
            row()
                .items_center()
                .gap(6.0)
                .pb(4.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(icons::calendar(13.0, t.fg_secondary))
                .child(
                    text(title)
                        .font(sans(12.0, 16.0, 600.0))
                        .color(t.fg_primary),
                ),
        );
    }

    for (idx, item) in items.iter().enumerate() {
        let date = item
            .get("date")
            .or_else(|| item.get("day"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let ev_title = item
            .get("title")
            .or_else(|| item.get("label"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let time = item.get("time").and_then(Value::as_str).filter(|s| !s.is_empty());
        let detail = item.get("detail").and_then(Value::as_str).filter(|s| !s.is_empty());
        let tone = item
            .get("tone")
            .or_else(|| item.get("state"))
            .and_then(Value::as_str)
            .unwrap_or("info");
        let (bg, border, fg) = tone_colors(t, tone);

        let date_chip = row()
            .min_w(72.0)
            .px(8.0)
            .py(4.0)
            .radius(6.0)
            .justify_center()
            .fill(bg)
            .border(1.0, border.alpha(0.45))
            .child(text(date).font(tnum(mono(11.0, 15.0, 500.0))).color(fg));

        let mut body = col().grow(1.0).min_w(0.0).gap(2.0);
        let mut head = row().items_center().flex_wrap().gap(6.0).child(
            text(ev_title)
                .font(sans(12.5, 17.0, 500.0))
                .color(t.fg_primary)
                .wrap(),
        );
        if let Some(tm) = time {
            head = head.child(
                text(tm)
                    .font(tnum(mono(11.0, 15.0, 400.0)))
                    .color(t.fg_tertiary),
            );
        }
        body = body.child(head);
        if let Some(det) = detail {
            body = body.child(
                text(det)
                    .font(sans(11.5, 16.0, 400.0))
                    .color(t.fg_secondary)
                    .wrap(),
            );
        }

        let mut ev_row = row()
            .key(format!("{key}/cal/{idx}"))
            .w_full()
            .min_w(0.0)
            .items_start()
            .gap(10.0)
            .py(5.0);
        if idx > 0 {
            ev_row = ev_row.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        }
        outer = outer.child(ev_row.child(date_chip).child(body));
    }

    outer
}

// ---------------------------------------------------------------------------
// Lists, code, diff, excerpt, tree, links, files, media
// ---------------------------------------------------------------------------

fn render_timeline(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let events = props
        .get("items")
        .or_else(|| props.get("events"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut list = col().key(key).w_full().min_w(0.0).gap(0.0);
    let len = events.len();
    for (idx, ev) in events.iter().enumerate() {
        let time = ev
            .get("when")
            .or_else(|| ev.get("time"))
            .or_else(|| ev.get("date"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let title = ev.get("title").and_then(Value::as_str).unwrap_or("");
        let detail = ev
            .get("detail")
            .or_else(|| ev.get("description"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let tone = ev
            .get("tone")
            .or_else(|| ev.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("info");
        let (_, _, dot_fg) = tone_colors(t, tone);

        let mut rail = col().items_center().w(14.0).pt(4.0).child(
            el().size(8.0, 8.0).radius(9999.0).fill(dot_fg),
        );
        if idx + 1 < len {
            rail = rail.child(
                el().w(1.5)
                    .min_h(20.0)
                    .grow(1.0)
                    .fill(t.border_default),
            );
        }

        let mut content = col().grow(1.0).min_w(0.0).pb(12.0).gap(2.0);
        let mut head = row().items_center().flex_wrap().gap(8.0).child(
            text(title)
                .font(sans(12.5, 18.0, 500.0))
                .color(t.fg_primary)
                .wrap(),
        );
        if let Some(tm) = time {
            head = head.child(
                text(tm)
                    .font(tnum(mono(11.0, 15.0, 400.0)))
                    .color(t.fg_tertiary),
            );
        }
        content = content.child(head);
        if let Some(det) = detail {
            content = content.child(
                text(det)
                    .font(sans(12.0, 17.0, 400.0))
                    .color(t.fg_secondary)
                    .wrap(),
            );
        }

        list = list.child(
            row()
                .key(format!("{key}/tl/{idx}"))
                .w_full()
                .min_w(0.0)
                .items_stretch()
                .gap(10.0)
                .child(rail)
                .child(content),
        );
    }

    list
}

fn render_checklist(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut list = col().key(key).w_full().min_w(0.0).gap(6.0);
    for (idx, item) in items.iter().enumerate() {
        let label = item
            .get("label")
            .or_else(|| item.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let checked = item
            .get("checked")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| item.get("status").and_then(Value::as_str) == Some("done"));
        let detail = item.get("detail").and_then(Value::as_str).filter(|s| !s.is_empty());

        let icon = if checked {
            icons::square_check(15.0, t.status_success_fg)
        } else {
            icons::square(15.0, t.fg_tertiary)
        };

        let mut lbl_el = text(label)
            .font(sans(12.5, 18.0, 400.0))
            .color(if checked { t.fg_secondary } else { t.fg_primary })
            .wrap();
        if checked && !label.is_empty() {
            lbl_el = lbl_el.text_decoration(TextDecoration::strikethrough(0..label.len()));
        }

        let mut body = col().grow(1.0).min_w(0.0).gap(2.0).child(lbl_el);
        if let Some(det) = detail {
            body = body.child(
                text(det)
                    .font(sans(11.5, 16.0, 400.0))
                    .color(t.fg_tertiary)
                    .wrap(),
            );
        }

        list = list.child(
            row()
                .key(format!("{key}/chk/{idx}"))
                .w_full()
                .min_w(0.0)
                .items_start()
                .gap(8.0)
                .child(el().pt(1.5).child(icon))
                .child(body),
        );
    }

    list
}

fn render_steps(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let steps = props
        .get("items")
        .or_else(|| props.get("steps"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let len = steps.len();

    let mut outer = col().key(key).w_full().min_w(0.0);
    for (idx, step) in steps.iter().enumerate() {
        let title = step.get("title").and_then(Value::as_str).unwrap_or("");
        let detail = step
            .get("detail")
            .or_else(|| step.get("description"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let status = step.get("status").and_then(Value::as_str).unwrap_or("pending");

        let (bg, border, fg) = match status {
            "done" => (t.status_success_bg, t.status_success_border, t.status_success_fg),
            "active" => (t.status_info_bg, t.status_info_border, t.status_info_fg),
            "error" => (t.status_danger_bg, t.status_danger_border, t.status_danger_fg),
            _ => (t.bg_layer_2, t.border_default, t.fg_secondary),
        };

        let badge = row()
            .size(22.0, 22.0)
            .radius(9999.0)
            .items_center()
            .justify_center()
            .fill(bg)
            .border(1.0, border.alpha(0.7))
            .child(match status {
                "done" => icons::check(12.0, fg),
                "error" => icons::circle_x(12.0, fg),
                _ => text(format!("{}", idx + 1))
                    .font(tnum(sans(11.0, 14.0, 600.0)))
                    .color(fg),
            });

        let mut rail = col().items_center().w(22.0).child(badge);
        if idx + 1 < len {
            rail = rail.child(el().w(1.5).min_h(16.0).grow(1.0).fill(t.border_subtle));
        }

        let mut body = col().grow(1.0).min_w(0.0).pb(12.0).gap(2.0).child(
            text(title)
                .font(sans(12.5, 20.0, 500.0))
                .color(t.fg_primary)
                .wrap(),
        );
        if let Some(det) = detail {
            body = body.child(
                text(det)
                    .font(sans(12.0, 17.0, 400.0))
                    .color(t.fg_secondary)
                    .wrap(),
            );
        }

        outer = outer.child(
            row()
                .key(format!("{key}/step/{idx}"))
                .w_full()
                .min_w(0.0)
                .items_stretch()
                .gap(10.0)
                .child(rail)
                .child(body),
        );
    }

    outer
}

fn highlight_code_el(cx: &Cx<State>, code: &str, language: Option<&str>) -> El {
    let t = tok(cx);
    let k = kit(cx);
    let theme = SyntaxTheme::from_kit(&k);
    let hl = with_builtin_highlighter(|h| h.highlight(language, code));
    let spans = theme.spans(&hl, 0);
    if spans.is_empty() {
        text(code)
            .font(mono(12.0, 18.0, 400.0))
            .color(t.fg_primary)
    } else {
        rich(code, spans)
            .font(mono(12.0, 18.0, 400.0))
            .color(t.fg_primary)
    }
}

fn render_code(s: &State, cx: &mut Cx<State>, props: &Value, key: &str) -> El {
    let dark = cx.system_dark();
    let copy_key = format!("{key}/copied");
    let copied = s.ui.is_open(&copy_key);
    let props_hash = json_value_hash(props);

    rune::memo(key, (props_hash, dark, copied), || {
        let t = tok(cx);
        let code = prop_str(props, "text")
            .or_else(|| prop_str(props, "code"))
            .unwrap_or("");
        let language = prop_str(props, "lang")
            .or_else(|| prop_str(props, "language"))
            .filter(|v| !v.is_empty());
        let title = prop_str(props, "title").filter(|v| !v.is_empty());
        let caption = prop_str(props, "caption").filter(|v| !v.is_empty());

        let copy_text = code.to_owned();
        let copy_state_key = copy_key.clone();

        let copy_btn = row()
            .key(format!("{key}/copy-btn"))
            .items_center()
            .gap(4.0)
            .px(7.0)
            .py(3.0)
            .radius(5.0)
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_2)
            .press_on_return()
            .label("Copy code")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.copy(copy_text.clone());
                s.ui.open(copy_state_key.clone());
            })
            .child(if copied {
                icons::check(12.0, t.status_success_fg)
            } else {
                icons::copy(12.0, t.fg_secondary)
            })
            .child(
                text(if copied { "Copied" } else { "Copy" })
                    .font(sans(11.0, 14.0, 500.0))
                    .color(if copied { t.status_success_fg } else { t.fg_secondary }),
            );

        let header_label = title.or(language).unwrap_or("code");
        let header = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(10.0)
            .py(6.0)
            .fill(t.bg_layer_2.alpha(0.45))
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .min_w(0.0)
                    .child(icons::code_2(13.0, t.fg_tertiary))
                    .child(
                        text(header_label)
                            .font(mono(11.0, 15.0, 500.0))
                            .color(t.fg_secondary),
                    ),
            )
            .child(copy_btn);

        let body = row()
            .w_full()
            .min_w(0.0)
            .padding(10.0)
            .scroll_x()
            .child(highlight_code_el(cx, code, language));

        let frame = col()
            .w_full()
            .min_w(0.0)
            .radius(8.0)
            .clip_rounded(8.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(header)
            .child(body);

        let mut outer = col().w_full().min_w(0.0).gap(5.0).child(frame);
        if let Some(cap) = caption {
            outer = outer.child(
                text(cap)
                    .font(sans(11.0, 15.0, 400.0))
                    .color(t.fg_tertiary)
                    .wrap(),
            );
        }
        outer
    })
}

fn render_diff(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let dark = cx.system_dark();
    let props_hash = json_value_hash(props);

    rune::memo(key, (props_hash, dark), || {
        let t = tok(cx);
        let before = prop_str(props, "before").unwrap_or("");
        let after = prop_str(props, "after").unwrap_or("");
        let before_label = prop_str(props, "beforeLabel").unwrap_or("Before");
        let after_label = prop_str(props, "afterLabel").unwrap_or("After");
        let title = prop_str(props, "title").filter(|s| !s.is_empty());

        let before_lines: Vec<&str> = before.lines().collect();
        let after_lines: Vec<&str> = after.lines().collect();
        let after_set: BTreeSet<&str> = after_lines.iter().copied().collect();
        let before_set: BTreeSet<&str> = before_lines.iter().copied().collect();

        let render_side = |side_key: &str, heading: &str, lines: &[&str], other: &BTreeSet<&str>, removed: bool| -> El {
            let mut pane = col()
                .key(side_key)
                .grow(1.0)
                .min_w(0.0)
                .radius(8.0)
                .clip_rounded(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(
                    row()
                        .w_full()
                        .px(10.0)
                        .py(6.0)
                        .fill(t.bg_layer_2.alpha(0.45))
                        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                        .child(
                            text(heading)
                                .font(sans(11.0, 15.0, 600.0))
                                .color(if removed { t.status_danger_fg } else { t.status_success_fg }),
                        ),
                );

            let mut code_col = col().w_full().py(6.0).scroll_x();
            for (i, line) in lines.iter().enumerate() {
                let changed = !other.contains(line);
                let mut lrow = row()
                    .key(format!("{side_key}/l{i}"))
                    .w_full()
                    .px(8.0)
                    .py(1.0)
                    .gap(8.0);
                if changed {
                    lrow = lrow.fill(if removed {
                        t.status_danger_bg
                    } else {
                        t.status_success_bg
                    });
                }
                let marker = if !changed {
                    " "
                } else if removed {
                    "-"
                } else {
                    "+"
                };
                let marker_fg = if !changed {
                    t.fg_tertiary
                } else if removed {
                    t.status_danger_fg
                } else {
                    t.status_success_fg
                };
                lrow = lrow
                    .child(text(marker).font(mono(11.5, 17.0, 600.0)).color(marker_fg))
                    .child(text(*line).font(mono(11.5, 17.0, 400.0)).color(t.fg_primary));
                code_col = code_col.child(lrow);
            }
            pane = pane.child(code_col);
            pane
        };

        let mut outer = col().w_full().min_w(0.0).gap(6.0);
        if let Some(title) = title {
            outer = outer.child(
                text(title)
                    .font(sans(12.0, 16.0, 600.0))
                    .color(t.fg_primary),
            );
        }

        outer.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .items_stretch()
                .child(render_side(
                    &format!("{key}/before"),
                    before_label,
                    &before_lines,
                    &after_set,
                    true,
                ))
                .child(render_side(
                    &format!("{key}/after"),
                    after_label,
                    &after_lines,
                    &before_set,
                    false,
                )),
        )
    })
}

/// Numbered source excerpt with syntax highlighting, marked highlight rows, 18-line cap +
/// expand toggle, and copy action (ports `Excerpt.tsx`).
pub fn render_excerpt(s: &State, cx: &mut Cx<State>, props: &Value, key: &str) -> El {
    let dark = cx.system_dark();
    let expand_key = format!("{key}/expand");
    let expanded = s.ui.is_open(&expand_key);
    let copy_key = format!("{key}/copied");
    let copied = s.ui.is_open(&copy_key);
    let version = (json_value_hash(props), dark, expanded, copied);

    rune::memo(key, version, || {
        let t = tok(cx);
        let path = prop_str(props, "path").unwrap_or("file");
        let code = prop_str(props, "text")
            .or_else(|| prop_str(props, "code"))
            .unwrap_or("");
        let start_line = prop_i64(props, "start")
            .or_else(|| prop_i64(props, "startLine"))
            .unwrap_or(1)
            .max(1) as usize;
        let language = prop_str(props, "lang")
            .or_else(|| prop_str(props, "language"))
            .filter(|v| !v.is_empty())
            .or_else(|| infer_lang_from_path(path));
        let caption = prop_str(props, "caption").filter(|v| !v.is_empty());

        let highlights: BTreeSet<usize> = props
            .get("highlights")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_u64)
                    .map(|n| n as usize)
                    .collect()
            })
            .unwrap_or_default();

        let lines = excerpt_lines(code, start_line).unwrap_or_default();
        let total_lines = lines.len();
        let end_line = if total_lines == 0 {
            start_line
        } else {
            start_line + total_lines - 1
        };

        const CAP: usize = 18;
        let visible_count = if expanded || total_lines <= CAP {
            total_lines
        } else {
            CAP
        };

        let copy_text = code.to_owned();
        let copy_state_key = copy_key.clone();

        let header = row()
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(10.0)
            .py(6.0)
            .fill(t.bg_layer_2.alpha(0.45))
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .min_w(0.0)
                    .child(icons::file(13.0, t.fg_tertiary))
                    .child(
                        text(format!("{path}:{start_line}-{end_line}"))
                            .font(tnum(mono(11.0, 15.0, 500.0)))
                            .color(t.fg_secondary),
                    ),
            )
            .child(
                row()
                    .key(format!("{key}/copy"))
                    .items_center()
                    .gap(4.0)
                    .px(7.0)
                    .py(3.0)
                    .radius(5.0)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2)
                    .press_on_return()
                    .label("Copy excerpt")
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        tx.copy(copy_text.clone());
                        s.ui.open(copy_state_key.clone());
                    })
                    .child(if copied {
                        icons::check(12.0, t.status_success_fg)
                    } else {
                        icons::copy(12.0, t.fg_secondary)
                    })
                    .child(
                        text(if copied { "Copied" } else { "Copy" })
                            .font(sans(11.0, 14.0, 500.0))
                            .color(if copied { t.status_success_fg } else { t.fg_secondary }),
                    ),
            );

        let k = kit(cx);
        let syn_theme = SyntaxTheme::from_kit(&k);

        let body = with_builtin_highlighter(|hl| {
            let mut body = col().w_full().py(6.0).scroll_x();
            for &(ln, line_text) in lines.iter().take(visible_count) {
                let marked = highlights.contains(&ln);
                let tokens = hl.highlight(language, line_text);
                let spans = syn_theme.spans(&tokens, 0);
                let line_el = if spans.is_empty() {
                    text(line_text)
                        .font(mono(12.0, 18.0, 400.0))
                        .color(t.fg_primary)
                } else {
                    rich(line_text, spans)
                        .font(mono(12.0, 18.0, 400.0))
                        .color(t.fg_primary)
                };

                let mut row_el = row()
                    .key(format!("{key}/ln/{ln}"))
                    .w_full()
                    .items_start()
                    .gap(10.0)
                    .px(10.0)
                    .py(1.0);
                if marked {
                    row_el = row_el
                        .fill(t.status_info_bg)
                        .border_sides([0.0, 0.0, 0.0, 2.0], t.fg_accent);
                }
                row_el = row_el
                    .child(
                        row()
                            .w(34.0)
                            .justify_end()
                            .child(
                                text(ln.to_string())
                                    .font(tnum(mono(11.0, 18.0, 400.0)))
                                    .color(if marked { t.fg_accent } else { t.fg_tertiary }),
                            ),
                    )
                    .child(line_el);
                body = body.child(row_el);
            }
            body
        });

        let mut frame = col()
            .w_full()
            .min_w(0.0)
            .radius(8.0)
            .clip_rounded(8.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(header)
            .child(body);

        if total_lines > CAP {
            let toggle_key = expand_key.clone();
            let btn_label = if expanded {
                "Collapse excerpt".to_owned()
            } else {
                format!("Show all {total_lines} lines")
            };
            frame = frame.child(
                row()
                    .key(format!("{key}/expand-btn"))
                    .w_full()
                    .justify_center()
                    .py(6.0)
                    .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                    .cursor(Cursor::Pointer)
                    .hover_fill(t.bg_layer_2.alpha(0.5))
                    .press_on_return()
                    .label(btn_label.clone())
                    .on_press(move |s: &mut State| {
                        s.ui.toggle(toggle_key.clone());
                    })
                    .child(
                        text(btn_label)
                            .font(sans(11.5, 16.0, 500.0))
                            .color(t.fg_accent),
                    ),
            );
        }

        let mut outer = col().w_full().min_w(0.0).gap(5.0).child(frame);
        if let Some(cap) = caption {
            outer = outer.child(
                text(cap)
                    .font(sans(11.0, 15.0, 400.0))
                    .color(t.fg_tertiary)
                    .wrap(),
            );
        }
        outer
    })
}

fn infer_lang_from_path(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "ts" | "tsx" => Some("typescript"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "py" => Some("python"),
        "json" => Some("json"),
        "toml" => Some("toml"),
        "yaml" | "yml" => Some("yaml"),
        "sh" | "bash" | "zsh" => Some("bash"),
        "css" => Some("css"),
        "html" => Some("html"),
        "md" => Some("markdown"),
        "sql" => Some("sql"),
        "go" => Some("go"),
        "c" | "h" => Some("c"),
        "cpp" | "cc" | "hpp" => Some("cpp"),
        _ => None,
    }
}

fn render_tree(s: &State, cx: &mut Cx<State>, props: &Value, key: &str) -> El {
    let nodes = props
        .get("items")
        .or_else(|| props.get("nodes"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let max_depth = prop_i64(props, "depth").unwrap_or(6).clamp(0, 6) as usize;
    render_tree_rows(s, cx, &nodes, key, 0, max_depth)
}

fn render_tree_rows(
    s: &State,
    cx: &mut Cx<State>,
    nodes: &[Value],
    key: &str,
    depth: usize,
    max_depth: usize,
) -> El {
    let t = tok(cx);
    let mut list = col().key(key).w_full().min_w(0.0).gap(2.0);
    for (idx, node) in nodes.iter().enumerate() {
        let label = node.get("label").and_then(Value::as_str).unwrap_or("");
        let detail = node.get("detail").and_then(Value::as_str).filter(|v| !v.is_empty());
        let badge = node.get("badge").and_then(Value::as_str).filter(|v| !v.is_empty());
        let children = node
            .get("children")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty());

        let row_key = format!("{key}/n{idx}");
        let has_children = children.is_some() && depth < max_depth;
        let collapsed = s.ui.is_open(&row_key);
        let is_open = !collapsed;

        let indent = (depth as f32) * 14.0;
        let mut head = row()
            .key(format!("{row_key}/h"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(6.0)
            .pl(indent + 4.0)
            .pr(6.0)
            .py(4.0)
            .radius(5.0);

        if has_children {
            let toggle_key = row_key.clone();
            head = head
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2.alpha(0.5))
                .press_on_return()
                .label(label.to_owned())
                .on_press(move |s: &mut State| {
                    s.ui.toggle(toggle_key.clone());
                })
                .child(if is_open {
                    icons::chevron_down(13.0, t.fg_secondary)
                } else {
                    icons::chevron_right(13.0, t.fg_secondary)
                })
                .child(icons::folder(13.0, t.fg_accent));
        } else {
            head = head
                .child(el().w(13.0))
                .child(icons::file(13.0, t.fg_tertiary));
        }

        head = head.child(
            text(label)
                .font(sans(12.5, 17.0, if has_children { 500.0 } else { 400.0 }))
                .color(t.fg_primary)
                .min_w(0.0)
                .wrap(),
        );
        if let Some(b) = badge {
            head = head.child(render_tag(cx, b, "neutral"));
        }
        if let Some(det) = detail {
            head = head.child(
                text(det)
                    .font(sans(11.5, 16.0, 400.0))
                    .color(t.fg_tertiary)
                    .min_w(0.0)
                    .wrap(),
            );
        }

        list = list.child(head);

        if has_children && is_open {
            if let Some(ch) = children {
                list = list.child(render_tree_rows(
                    s,
                    cx,
                    ch,
                    &format!("{row_key}/c"),
                    depth + 1,
                    max_depth,
                ));
            }
        }
    }
    list
}

fn render_glossary(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut list = col().key(key).w_full().min_w(0.0);
    for (idx, item) in items.iter().enumerate() {
        let term = item.get("term").and_then(Value::as_str).unwrap_or("");
        let def = item.get("definition").and_then(Value::as_str).unwrap_or("");

        let mut entry = col()
            .key(format!("{key}/gl/{idx}"))
            .w_full()
            .min_w(0.0)
            .py(7.0)
            .gap(3.0)
            .child(
                text(term)
                    .font(sans(12.5, 18.0, 600.0))
                    .color(t.fg_primary)
                    .wrap(),
            )
            .child(
                text(def)
                    .font(sans(12.0, 18.0, 400.0))
                    .color(t.fg_secondary)
                    .wrap(),
            );
        if idx > 0 {
            entry = entry.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        }
        list = list.child(entry);
    }
    list
}

fn render_image(s: &State, cx: &mut Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let src = prop_str(props, "src").unwrap_or("");
    let alt = prop_str(props, "alt").unwrap_or("image");
    let caption = prop_str(props, "caption").filter(|v| !v.is_empty());

    let is_data_uri = src.trim().to_ascii_lowercase().starts_with("data:image/");
    let load_key = format!("{key}/loaded");
    let loaded = is_data_uri || s.ui.is_open(&load_key);

    let mut outer = col().key(key).w_full().min_w(0.0).gap(6.0);
    if !loaded {
        let lk = load_key.clone();
        outer = outer.child(
            row()
                .key(format!("{key}/load-btn"))
                .w_fit()
                .items_center()
                .gap(8.0)
                .px(12.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_default)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2)
                .press_on_return()
                .label(format!("Load image {alt}"))
                .on_press(move |s: &mut State| {
                    s.ui.open(lk.clone());
                })
                .child(icons::image(14.0, t.fg_secondary))
                .child(
                    text(format!("Load image · {alt}"))
                        .font(sans(12.0, 16.0, 500.0))
                        .color(t.fg_primary),
                ),
        );
    } else {
        let open_url = src.to_owned();
        let is_http = catalog::is_http_url(src);
        let mut box_row = row()
            .key(format!("{key}/preview"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .justify_between()
            .gap(10.0)
            .px(12.0)
            .py(10.0)
            .radius(8.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                row()
                    .items_center()
                    .gap(8.0)
                    .min_w(0.0)
                    .grow(1.0)
                    .child(icons::image(16.0, t.fg_accent))
                    .child(
                        col()
                            .min_w(0.0)
                            .grow(1.0)
                            .gap(2.0)
                            .child(
                                text(alt)
                                    .font(sans(12.5, 17.0, 500.0))
                                    .color(t.fg_primary)
                                    .wrap(),
                            )
                            .child(
                                text(if is_data_uri { "Inline data image" } else { src })
                                    .font(mono(10.5, 14.0, 400.0))
                                    .color(t.fg_tertiary)
                                    .max_lines(1),
                            ),
                    ),
            );
        if is_http {
            box_row = box_row
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2.alpha(0.6))
                .press_on_return()
                .label(format!("Open image {alt}"))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    let _ = tx.open_url(&open_url);
                })
                .child(icons::external_link(13.0, t.fg_secondary));
        }
        outer = outer.child(box_row);
    }

    if let Some(cap) = caption {
        outer = outer.child(
            text(cap)
                .font(sans(11.0, 15.0, 400.0))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }
    outer
}

fn render_link_list(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut list = col().key(key).w_full().min_w(0.0).gap(4.0);
    for (idx, item) in items.iter().enumerate() {
        let label = item
            .get("label")
            .or_else(|| item.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let href = item
            .get("url")
            .or_else(|| item.get("href"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let desc = item
            .get("note")
            .or_else(|| item.get("description"))
            .or_else(|| item.get("detail"))
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty());

        let allowed = catalog::is_http_url(href);
        let url_owned = href.to_owned();

        let mut text_col = col().grow(1.0).min_w(0.0).gap(2.0).child(
            text(if label.is_empty() { href } else { label })
                .font(sans(12.5, 18.0, 500.0))
                .color(if allowed { t.fg_accent } else { t.fg_secondary })
                .wrap(),
        );
        if let Some(d) = desc {
            text_col = text_col.child(
                text(d)
                    .font(sans(11.5, 16.0, 400.0))
                    .color(t.fg_secondary)
                    .wrap(),
            );
        }

        let mut item_row = row()
            .key(format!("{key}/lnk/{idx}"))
            .w_full()
            .min_w(0.0)
            .items_start()
            .justify_between()
            .gap(8.0)
            .px(10.0)
            .py(7.0)
            .radius(7.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(text_col)
            .child(el().pt(2.0).child(icons::external_link(13.0, t.fg_tertiary)));

        if allowed {
            item_row = item_row
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2.alpha(0.55))
                .press_on_return()
                .label(format!("Open link {label}"))
                .on_press(move |_s: &mut State, tx: &mut Tx| {
                    let _ = tx.open_url(&url_owned);
                });
        }
        list = list.child(item_row);
    }
    list
}

fn render_tags(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let items = props
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut wrap = row().key(key).w_full().min_w(0.0).flex_wrap().gap(6.0);
    for (idx, item) in items.iter().enumerate() {
        let (label, tone) = match item {
            Value::String(s) => (s.as_str(), "neutral"),
            Value::Object(m) => (
                m.get("label").and_then(Value::as_str).unwrap_or(""),
                m.get("tone").and_then(Value::as_str).unwrap_or("neutral"),
            ),
            _ => continue,
        };
        if !label.is_empty() {
            wrap = wrap.child(render_tag(cx, label, tone).key(format!("{key}/tg/{idx}")));
        }
    }
    wrap
}

fn render_file_list(cx: &Cx<State>, props: &Value, key: &str) -> El {
    let t = tok(cx);
    let files = props
        .get("items")
        .or_else(|| props.get("files"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut list = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle);

    for (idx, file) in files.iter().enumerate() {
        let path = file.get("path").and_then(Value::as_str).unwrap_or("");
        let status = file.get("status").and_then(Value::as_str).filter(|v| !v.is_empty());
        let summary = file.get("summary").and_then(Value::as_str).filter(|v| !v.is_empty());
        let additions = file.get("additions").and_then(Value::as_u64);
        let deletions = file.get("deletions").and_then(Value::as_u64);

        let mut head = row()
            .w_full()
            .min_w(0.0)
            .clip_x()
            .items_center()
            .justify_between()
            .gap(8.0)
            .child(
                row()
                    .items_center()
                    .gap(6.0)
                    .min_w(0.0)
                    .grow(1.0)
                    .clip_x()
                    .child(icons::file(13.0, t.fg_tertiary))
                    .child(
                        text(path)
                            .font(mono(12.0, 17.0, 500.0))
                            .color(t.fg_primary)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    ),
            );

        let mut right = row().items_center().gap(6.0);
        if let Some(a) = additions {
            right = right.child(
                text(format!("+{a}"))
                    .font(tnum(mono(11.0, 15.0, 500.0)))
                    .color(t.status_success_fg),
            );
        }
        if let Some(d) = deletions {
            right = right.child(
                text(format!("-{d}"))
                    .font(tnum(mono(11.0, 15.0, 500.0)))
                    .color(t.status_danger_fg),
            );
        }
        if let Some(st) = status {
            right = right.child(render_tag(cx, st, st));
        }
        head = head.child(right);

        let mut entry = col()
            .key(format!("{key}/fl/{idx}"))
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(7.0)
            .gap(3.0)
            .child(head);
        if let Some(sum) = summary {
            entry = entry.child(
                text(sum)
                    .font(sans(11.5, 16.0, 400.0))
                    .color(t.fg_secondary)
                    .wrap(),
            );
        }
        if idx > 0 {
            entry = entry.border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);
        }
        list = list.child(entry);
    }

    list
}

// ---------------------------------------------------------------------------
// 3D delegation: Model3D, Scene3D -> model3d_card::view
// ---------------------------------------------------------------------------

fn render_model3d(
    s: &State,
    cx: &mut Cx<State>,
    props: &Value,
    key: &str,
    session_id: &str,
) -> El {
    let source = if let Some(code) = prop_str(props, "code").filter(|v| !v.trim().is_empty()) {
        code.to_owned()
    } else {
        serde_json::to_string(props).unwrap_or_default()
    };
    model3d_card::view(s, cx, key, &source, session_id).min_w(0.0)
}

fn render_scene3d(
    s: &State,
    cx: &mut Cx<State>,
    props: &Value,
    key: &str,
    session_id: &str,
) -> El {
    let source = if let Some(scene) = props.get("scene") {
        serde_json::to_string(scene).unwrap_or_default()
    } else {
        serde_json::to_string(props).unwrap_or_default()
    };
    model3d_card::view(s, cx, key, &source, session_id).min_w(0.0)
}

// ---------------------------------------------------------------------------
// Interactive Deck components: ActionButton, StreamControls, ResultBanner
// ---------------------------------------------------------------------------

fn deck_result_ui_key(deck_id: &str) -> String {
    format!("surface/deck-result/{deck_id}")
}

fn render_action_button(
    s: &State,
    cx: &mut Cx<State>,
    props: &Value,
    key: &str,
    deck: Option<&DeckInteractCtx>,
) -> El {
    let t = tok(cx);
    let label = prop_str(props, "label").unwrap_or("Run");
    let action = prop_str(props, "action").unwrap_or("");
    let tone = prop_str(props, "tone").unwrap_or("default");
    let disabled = prop_bool(props, "disabled").unwrap_or(false);
    let confirm = prop_bool(props, "confirm").unwrap_or(false);
    let args = props
        .get("args")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

    let deck_id = prop_str(props, "deckId")
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .or_else(|| deck.map(|d| d.deck_id.clone()))
        .filter(|v| !v.is_empty());

    let confirm_key = format!("{key}/confirm");
    let confirming = confirm && s.ui.is_open(&confirm_key);
    let busy_key = format!("{key}/busy");
    let busy = s.ui.is_open(&busy_key);
    let is_inert = deck_id.is_none() || action.is_empty();
    let is_disabled = disabled || busy || is_inert;

    let (fill, hover, border, fg) = match tone {
        "primary" => (t.fg_accent, t.fg_accent.alpha(0.88), t.fg_accent, t.fg_inverse),
        "danger" => (
            t.status_danger_bg,
            t.status_danger_bg.alpha(0.85),
            t.status_danger_border,
            t.status_danger_fg,
        ),
        "ghost" => (Color::TRANSPARENT, t.bg_layer_2, Color::TRANSPARENT, t.fg_primary),
        _ => (t.bg_layer_1, t.bg_layer_2, t.border_default, t.fg_primary),
    };

    let display_label = if busy {
        format!("{label}…")
    } else if confirming {
        format!("Confirm: {label}")
    } else {
        label.to_owned()
    };

    let mut btn = row()
        .key(key)
        .w_fit()
        .items_center()
        .gap(6.0)
        .px(11.0)
        .py(6.0)
        .radius(7.0)
        .fill(fill)
        .border(1.0, border)
        .child(
            text(display_label.clone())
                .font(sans(12.0, 16.0, 500.0))
                .color(fg),
        );

    if is_disabled {
        btn = btn.opacity(0.5);
    } else {
        let dk = deck_id.unwrap_or_default();
        let act = action.to_owned();
        let req_id = format!("req_{key}_{act}");
        let result_key = deck_result_ui_key(&dk);
        let run_epoch = deck.and_then(|d| d.run_epoch);
        let script_rev = deck.and_then(|d| d.script_rev);
        let bk = busy_key.clone();
        let ck = confirm_key.clone();

        btn = btn
            .cursor(Cursor::Pointer)
            .hover_fill(hover)
            .press_on_return()
            .label(display_label)
            .on_press(move |s: &mut State| {
                if confirm && !s.ui.is_open(&ck) {
                    s.ui.open(ck.clone());
                    return;
                }
                s.ui.close(&ck);
                s.ui.open(bk.clone());
                let bk_done = bk.clone();
                let rk_done = result_key.clone();
                let act_done = act.clone();
                s.rpc.call::<DeckInteract>(
                    (
                        dk.clone(),
                        act.clone(),
                        args.clone(),
                        req_id.clone(),
                        run_epoch,
                        script_rev,
                    ),
                    move |s, res, _tx| {
                        s.ui.close(&bk_done);
                        match res {
                            Ok(resp) if resp.ok => {
                                let detail = resp
                                    .result
                                    .map(|v| value_to_display(&v))
                                    .filter(|v| !v.is_empty())
                                    .unwrap_or_else(|| format!("{act_done} completed"));
                                s.ui.set_highlighted(rk_done, format!("ok|{detail}"));
                            }
                            Ok(resp) => {
                                let msg = resp
                                    .error
                                    .unwrap_or_else(|| format!("{act_done} failed"));
                                s.ui.set_highlighted(rk_done, format!("err|{msg}"));
                            }
                            Err(err) => {
                                s.ui.set_highlighted(rk_done, format!("err|{err}"));
                            }
                        }
                    },
                );
            });
    }

    if is_inert {
        row()
            .w_fit()
            .items_center()
            .gap(8.0)
            .child(btn)
            .child(
                text("Inert outside deck")
                    .font(sans(11.0, 15.0, 400.0))
                    .color(t.fg_tertiary),
            )
    } else {
        btn
    }
}

fn render_stream_controls(
    s: &State,
    cx: &mut Cx<State>,
    props: &Value,
    key: &str,
    deck: Option<&DeckInteractCtx>,
) -> El {
    let t = tok(cx);
    let deck_id = prop_str(props, "deckId")
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .or_else(|| deck.map(|d| d.deck_id.clone()))
        .filter(|v| !v.is_empty());

    let runtime_state = prop_str(props, "state")
        .map(str::to_owned)
        .or_else(|| deck.and_then(|d| d.runtime_state.clone()))
        .unwrap_or_else(|| "idle".to_owned());
    let stale = prop_bool(props, "stale").unwrap_or_else(|| deck.is_some_and(|d| d.stale));
    let show_run_once = prop_bool(props, "showRunOnce").unwrap_or(true);
    let disabled = prop_bool(props, "disabled").unwrap_or(false) || deck_id.is_none();

    let state_tone = match runtime_state.as_str() {
        "running" | "streaming" => "success",
        "paused" => "warning",
        "error" | "failed" => "danger",
        _ => "neutral",
    };

    let make_ctrl = |btn_id: &str, label: &str, op: RuntimeControlOp, icon: El| -> El {
        let mut b = row()
            .key(format!("{key}/{btn_id}"))
            .items_center()
            .gap(5.0)
            .px(9.0)
            .py(5.0)
            .radius(6.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_default)
            .child(icon)
            .child(
                text(label)
                    .font(sans(11.5, 15.0, 500.0))
                    .color(t.fg_primary),
            );
        if disabled {
            b = b.opacity(0.45);
        } else if let Some(dk) = deck_id.clone() {
            let rk = deck_result_ui_key(&dk);
            b = b
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2)
                .press_on_return()
                .label(label.to_owned())
                .on_press(move |s: &mut State| {
                    let rk_done = rk.clone();
                    s.rpc.call::<DeckRuntimeControl>((dk.clone(), op), move |s, res, _tx| {
                        match res {
                            Ok(status) => {
                                s.ui.set_highlighted(
                                    rk_done,
                                    format!("ok|Runtime updated (step {})", status.step_count),
                                );
                            }
                            Err(err) => {
                                s.ui.set_highlighted(rk_done, format!("err|{err}"));
                            }
                        }
                    });
                });
        }
        b
    };

    let mut controls = row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(6.0)
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(render_tag(cx, &runtime_state, state_tone));

    if stale {
        controls = controls.child(render_tag(cx, "stale", "warning"));
    }

    match runtime_state.as_str() {
        "running" | "streaming" => {
            controls = controls
                .child(make_ctrl(
                    "pause",
                    "Pause",
                    RuntimeControlOp::Pause,
                    icons::pause(12.0, t.fg_primary),
                ))
                .child(make_ctrl(
                    "stop",
                    "Stop",
                    RuntimeControlOp::Stop,
                    icons::square(11.0, t.status_danger_fg),
                ));
        }
        "paused" => {
            controls = controls
                .child(make_ctrl(
                    "resume",
                    "Resume",
                    RuntimeControlOp::Resume,
                    icons::play(12.0, t.status_success_fg),
                ))
                .child(make_ctrl(
                    "stop",
                    "Stop",
                    RuntimeControlOp::Stop,
                    icons::square(11.0, t.status_danger_fg),
                ));
        }
        _ => {
            controls = controls.child(make_ctrl(
                "start",
                "Start",
                RuntimeControlOp::Start,
                icons::play(12.0, t.status_success_fg),
            ));
        }
    }

    if show_run_once {
        controls = controls.child(make_ctrl(
            "run_once",
            "Run once",
            RuntimeControlOp::RunOnce,
            icons::refresh_cw(12.0, t.fg_secondary),
        ));
    }

    if deck_id.is_none() {
        controls = controls.child(spacer()).child(
            text("Inert outside deck")
                .font(sans(11.0, 15.0, 400.0))
                .color(t.fg_tertiary),
        );
    }

    controls
}

fn render_result_banner(
    s: &State,
    cx: &mut Cx<State>,
    props: &Value,
    key: &str,
    deck: Option<&DeckInteractCtx>,
) -> El {
    let t = tok(cx);
    let deck_id = prop_str(props, "deckId")
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .or_else(|| deck.map(|d| d.deck_id.clone()))
        .filter(|v| !v.is_empty());

    let live_entry = deck_id
        .as_deref()
        .and_then(|dk| s.ui.highlighted(&deck_result_ui_key(dk)));

    let (tone, title, body) = if let Some(entry) = live_entry {
        if let Some(msg) = entry.strip_prefix("ok|") {
            ("success", "Action succeeded", Some(msg.to_owned()))
        } else if let Some(msg) = entry.strip_prefix("err|") {
            ("danger", "Action failed", Some(msg.to_owned()))
        } else {
            ("info", entry, None)
        }
    } else if let Some(prop_title) = prop_str(props, "title").filter(|v| !v.is_empty()) {
        (
            prop_str(props, "tone").unwrap_or("info"),
            prop_title,
            prop_str(props, "body").map(str::to_owned),
        )
    } else {
        let empty = prop_str(props, "emptyText").unwrap_or("No action result yet.");
        return row()
            .key(key)
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(7.0)
            .radius(7.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .child(
                text(empty)
                    .font(sans(11.5, 16.0, 400.0))
                    .color(t.fg_tertiary)
                    .wrap(),
            );
    };

    let (bg, border, fg) = tone_colors(t, tone);
    let icon = match tone {
        "success" => icons::check_circle_2(14.0, fg),
        "danger" => icons::circle_x(14.0, fg),
        "warning" => icons::triangle_alert(14.0, fg),
        _ => icons::info(14.0, fg),
    };

    let mut content = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(title)
            .font(sans(12.0, 17.0, 600.0))
            .color(fg)
            .wrap(),
    );
    if let Some(b) = body.filter(|v| !v.is_empty()) {
        content = content.child(
            text(b)
                .font(sans(11.5, 16.0, 400.0))
                .color(t.fg_primary)
                .wrap(),
        );
    }

    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .px(10.0)
        .py(8.0)
        .radius(8.0)
        .fill(bg)
        .border(1.0, border.alpha(0.55))
        .child(el().pt(1.5).child(icon))
        .child(content)
}
