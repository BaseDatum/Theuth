//! Compact horizontal background tray pills, category marks, docs/links trays,
//! fit helpers, and drag-to-split payload builders.
//!
//! Ported from:
//! - `crates/desktop/ui/src/components/chat/TrayItems.tsx`
//! - `crates/desktop/ui/src/components/chat/CategoryMark.tsx`
//! - `crates/desktop/ui/src/components/chat/DocsTray.tsx`
//! - `crates/desktop/ui/src/components/chat/LinksTray.tsx`
//! - `crates/desktop/ui/src/components/chat/tray-drag.ts`
//! - `crates/desktop/ui/src/components/chat/tray-fit.ts`
//! - `crates/desktop/ui/src/lib/background-colors.ts`

use rune::{
    Color, Cursor, Cx, Drag, El, LineCap, LoopSpec, Path, Phase, Shape, Tx, canvas, col, el, row,
    spacer, text,
};
use serde_json::json;

use crate::app::State;
use crate::icons;
use crate::panes::{self, DragPayload, TileKind};
use crate::status::TrayPillItem;
use crate::theme::{Tok, text_px, text_xs, text_xs_mono, tok, weight};

// ---------------------------------------------------------------------------
// tray-fit.ts — height cap, swipe-down heuristic, and horizontal width fit
// ---------------------------------------------------------------------------

/// Cap the tray at just under half the pane so the thread stays visible above it.
pub const TRAY_MAX_RATIO: f32 = 0.48;
/// Never squeeze the tray below ~2 cards on short panes.
pub const TRAY_FLOOR_PX: f32 = 160.0;
/// Fallback before pane height is known.
pub const TRAY_FALLBACK_PX: f32 = 340.0;
/// Downward travel on the grabber / top of tray that closes it.
pub const SWIPE_CLOSE_PX: f32 = 24.0;
/// Drag distance before handing off a tray pill to Trellis split-drop overlay.
pub const DRAG_THRESHOLD_PX: f32 = 6.0;
/// Default horizontal budget for compact tray pills when pane width is not yet measured.
pub const DEFAULT_PILL_STRIP_BUDGET_PX: f32 = 280.0;

pub fn tray_max_height(viewport_height: f32) -> f32 {
    if viewport_height <= 0.0 || !viewport_height.is_finite() {
        return TRAY_FALLBACK_PX;
    }
    let ratio = (viewport_height * TRAY_MAX_RATIO).round();
    let max_by_room = (viewport_height - 24.0).max(0.0);
    ratio.max(TRAY_FLOOR_PX).min(max_by_room)
}

pub fn tray_capped(natural_height: f32, max_height: f32) -> bool {
    natural_height > max_height + 1.0
}

pub fn is_swipe_down(dy: f32, scroll_top: f32) -> bool {
    scroll_top <= 0.0 && dy >= SWIPE_CLOSE_PX
}

/// Estimate rendered width of one compact pill in points so we can fit pills cleanly
/// and show a `+N` overflow button without horizontal clipping.
pub fn estimate_pill_width(item: &TrayPillItem) -> f32 {
    // 10 px horizontal padding + 6 px dot + 5 px gap + ~6.6 px/char + optional badge
    let label_chars = item.label.chars().count().min(18) as f32;
    let badge_w = item
        .badge
        .as_deref()
        .map(|b| 12.0 + (b.chars().count().min(6) as f32) * 6.0)
        .unwrap_or(0.0);
    (26.0 + label_chars * 6.6 + badge_w).clamp(44.0, 156.0)
}

/// Compute `(visible_count, overflow_count)` for `items` fitting within `budget_px`.
pub fn fit_tray_pills(items: &[TrayPillItem], budget_px: f32) -> (usize, usize) {
    if items.is_empty() {
        return (0, 0);
    }
    let overflow_chip_w = 34.0;
    let gap = 5.0;
    let mut used = 0.0;
    let mut visible = 0;

    for (idx, item) in items.iter().enumerate() {
        let w = estimate_pill_width(item) + if visible > 0 { gap } else { 0.0 };
        let remaining = items.len().saturating_sub(idx + 1);
        let reserve = if remaining > 0 {
            overflow_chip_w + gap
        } else {
            0.0
        };
        if visible == 0 || used + w + reserve <= budget_px {
            used += w;
            visible += 1;
        } else {
            break;
        }
    }
    (visible, items.len().saturating_sub(visible))
}

// ---------------------------------------------------------------------------
// lib/background-colors.ts & CategoryMark.tsx
// ---------------------------------------------------------------------------

/// Map a background category key onto its mineral theme token.
/// Every color comes from `Tok` (zero raw color literals).
pub fn category_color(t: &Tok, key: &str) -> Color {
    match key.to_ascii_lowercase().as_str() {
        "todos" | "todo" | "tasks" => t.project_sand,
        "subagents" | "subagent" | "agents" => t.project_malachite,
        "jobs" | "job" | "schedule" | "schedules" | "reminders" | "reminder" => t.project_lapis,
        "artifacts" | "artifact" | "file" | "diff" => t.project_faience,
        "terminals" | "terminal" | "pty" => t.project_nile,
        "kernels" | "kernel" | "codemap" => t.project_slate,
        "browser" | "web" | "webview" => t.project_umber,
        "whiteboard" | "advisor" => t.project_plum,
        "desktop" | "vm" | "window" => t.project_ochre,
        "board" | "tasksgraph" | "tasks_graph" => t.project_carnelian,
        "docs" | "doc" | "note" => t.project_lapis,
        "links" | "link" | "url" => t.dash_link,
        "deck" | "presentation" => t.project_faience,
        "notebook" => t.project_nile,
        _ => t.fg_tertiary,
    }
}

/// Vertical `h-4 w-1 rounded-full` category stripe (`CategoryMark.tsx`).
pub fn category_mark(cx: &Cx<State>, category: &str) -> El {
    let t = tok(cx);
    let color = category_color(&t, category);
    el().size(4.0, 16.0)
        .radius(999.0)
        .fill(color)
        
        .a11y_hidden()
}

// ---------------------------------------------------------------------------
// tray-drag.ts — DragPayload builders & shared drag-to-split attachment
// ---------------------------------------------------------------------------

pub fn artifact_drag(
    artifact_id: &str,
    session_id: &str,
    title: &str,
) -> (DragPayload, String) {
    (
        DragPayload::Tile {
            kind: TileKind::Artifact,
            props: json!({ "artifactId": artifact_id, "sessionId": session_id }),
            key: Some(format!("artifact:{artifact_id}")),
            title: title.to_string(),
        },
        title.to_string(),
    )
}

pub fn whiteboard_drag(board_id: &str, title: &str) -> (DragPayload, String) {
    (
        DragPayload::Tile {
            kind: TileKind::Whiteboard,
            props: json!({ "whiteboardId": board_id }),
            key: Some(format!("whiteboard:{board_id}")),
            title: title.to_string(),
        },
        title.to_string(),
    )
}

pub fn vm_drag(session_id: &str, title: &str) -> (DragPayload, String) {
    (
        DragPayload::Tile {
            kind: TileKind::Vm,
            props: json!({ "sessionId": session_id }),
            key: Some(format!("vm:{session_id}")),
            title: title.to_string(),
        },
        title.to_string(),
    )
}

pub fn jobs_drag(session_id: &str) -> (DragPayload, String) {
    (
        DragPayload::Tile {
            kind: TileKind::Jobs,
            props: json!({ "sessionId": session_id }),
            key: Some(format!("jobs:{session_id}")),
            title: "Jobs".to_string(),
        },
        "Jobs".to_string(),
    )
}

pub fn terminals_drag(session_id: &str) -> (DragPayload, String) {
    (
        DragPayload::Tile {
            kind: TileKind::Terminals,
            props: json!({ "sessionId": session_id }),
            key: Some(format!("terminals:{session_id}")),
            title: "Terminals".to_string(),
        },
        "Terminals".to_string(),
    )
}

pub fn terminal_drag(
    session_id: &str,
    pty_id: &str,
    title: &str,
) -> (DragPayload, String) {
    (
        DragPayload::Tile {
            kind: TileKind::Terminals,
            props: json!({ "sessionId": session_id, "ptyId": pty_id }),
            key: Some(format!("terminal:{pty_id}")),
            title: title.to_string(),
        },
        title.to_string(),
    )
}

pub fn codemap_drag(project: &str, title: &str) -> (DragPayload, String) {
    (
        DragPayload::Tile {
            kind: TileKind::Codemap,
            props: json!({ "project": project }),
            key: Some(format!("codemap:{project}")),
            title: title.to_string(),
        },
        title.to_string(),
    )
}

pub fn browser_drag(session_id: &str, title: &str) -> (DragPayload, String) {
    (
        DragPayload::Tile {
            kind: TileKind::Browser,
            props: json!({ "sessionId": session_id }),
            key: Some(format!("browser:{session_id}")),
            title: title.to_string(),
        },
        title.to_string(),
    )
}

pub fn doc_drag(doc_id: &str, title: &str) -> (DragPayload, String) {
    (
        DragPayload::Tile {
            kind: TileKind::Note,
            props: json!({ "docId": doc_id }),
            key: Some(format!("doc:{doc_id}")),
            title: title.to_string(),
        },
        title.to_string(),
    )
}

pub fn link_drag(url: &str, title: &str) -> (DragPayload, String) {
    (
        DragPayload::Web {
            web_id: format!("link:{url}"),
            url: url.to_string(),
            title: title.to_string(),
        },
        title.to_string(),
    )
}

/// Resolve the `TileKind` corresponding to a `TrayPillItem`.
pub fn resolve_tile_kind(item: &TrayPillItem) -> TileKind {
    if let Some(tk) = item.tile_kind {
        return tk;
    }
    match item.kind.to_ascii_lowercase().as_str() {
        "jobs" | "job" | "schedule" | "reminders" => TileKind::Jobs,
        "terminals" | "terminal" | "pty" => TileKind::Terminals,
        "whiteboard" => TileKind::Whiteboard,
        "browser" | "web" => TileKind::Browser,
        "vm" | "desktop" => TileKind::Vm,
        "codemap" => TileKind::Codemap,
        "deck" => TileKind::Deck,
        "docs" | "doc" | "note" => TileKind::Note,
        "board" | "tasksgraph" | "tasks_graph" => TileKind::TasksGraph,
        "diff" => TileKind::Diff,
        "file" => TileKind::File,
        "context" => TileKind::Context,
        "memory" => TileKind::Memory,
        "archive" => TileKind::Archive,
        _ => TileKind::Artifact,
    }
}

/// Build the `DragPayload` for any `TrayPillItem`.
pub fn tray_item_drag(item: &TrayPillItem, session_id: &str) -> (DragPayload, String) {
    let kind = resolve_tile_kind(item);
    let key = format!("{}:{}", kind.as_str(), item.id);
    let payload = DragPayload::Tile {
        kind,
        props: json!({
            "id": item.id,
            "kind": item.kind,
            "sessionId": session_id,
            "label": item.label,
        }),
        key: Some(key),
        title: item.label.clone(),
    };
    (payload, item.label.clone())
}

/// Attach a drag-to-split gesture to any tray pill or card row.
/// Crosses `DRAG_THRESHOLD_PX` before calling `crate::panes::begin_drag` so short clicks stay taps.
pub fn attach_tray_drag(el_in: El, payload: DragPayload, label: String) -> El {
    el_in.on_drag(move |s: &mut State, d: &mut Drag, _tx: &mut Tx| match d.phase {
        Phase::Down => {
            d.data = 0.0;
        }
        Phase::Move => {
            let dist = d.dx.hypot(d.dy);
            if d.data == 0.0 && dist >= DRAG_THRESHOLD_PX {
                d.data = 1.0;
                panes::begin_drag(s, payload.clone(), label.clone(), d.x as f64, d.y as f64);
            } else if d.data > 0.0
                && let Some(drag) = s.panes.sidebar_drag.as_mut()
            {
                drag.pointer_x = d.x as f64;
                drag.pointer_y = d.y as f64;
            }
        }
        Phase::Up => {
            d.data = 0.0;
        }
    })
}

/// Open a `TrayPillItem` in a pane tile on click.
pub fn open_tray_item_tile(s: &mut State, session_id: &str, item: &TrayPillItem, tx: &mut Tx) {
    let kind = resolve_tile_kind(item);
    let key = Some(format!("{}:{}", kind.as_str(), item.id));
    let props = json!({
        "id": item.id,
        "kind": item.kind,
        "sessionId": session_id,
        "label": item.label,
    });
    panes::open_tile(
        s,
        kind,
        session_id.to_string(),
        key,
        item.label.clone(),
        props,
        None,
        tx,
    );
}

// ---------------------------------------------------------------------------
// Patterned dashes for TrayItems, DocsTray, LinksTray
// ---------------------------------------------------------------------------

/// Custom 24×5 chain-link glyph for `LinksDash` (`LinksTray.tsx`).
pub fn links_dash_shape(color: Color) -> El {
    let left_ring = Path::new()
        .move_to([3.0, 0.75])
        .line_to([9.0, 0.75])
        .cubic_to([10.2, 0.75], [10.8, 1.5], [10.8, 2.5])
        .cubic_to([10.8, 3.5], [10.2, 4.25], [9.0, 4.25])
        .line_to([3.0, 4.25])
        .cubic_to([1.8, 4.25], [1.2, 3.5], [1.2, 2.5])
        .cubic_to([1.2, 1.5], [1.8, 0.75], [3.0, 0.75])
        .close();
    let right_ring = Path::new()
        .move_to([15.0, 0.75])
        .line_to([21.0, 0.75])
        .cubic_to([22.2, 0.75], [22.8, 1.5], [22.8, 2.5])
        .cubic_to([22.8, 3.5], [22.2, 4.25], [21.0, 4.25])
        .line_to([15.0, 4.25])
        .cubic_to([13.8, 4.25], [13.2, 3.5], [13.2, 2.5])
        .cubic_to([13.2, 1.5], [13.8, 0.75], [15.0, 0.75])
        .close();
    let shape = Shape::new()
        .stroke_path(&left_ring, 1.35, LineCap::Round, color)
        .stroke_path(&right_ring, 1.35, LineCap::Round, color)
        .segment([8.5, 2.5], [15.5, 2.5], 1.5, LineCap::Round, color);
    canvas(shape).size(24.0, 5.0).a11y_hidden()
}

/// Patterned micro-dash (`20×4` pt) matching `TrayItems.tsx` visual signatures per kind.
pub fn category_dash_glyph(cx: &Cx<State>, kind: &str, running: bool) -> El {
    let t = tok(cx);
    let color = category_color(&t, kind);
    let shape = match kind.to_ascii_lowercase().as_str() {
        // Two-segment terminal dash `[11px gap 6px]`
        "terminals" | "terminal" | "pty" => Shape::new()
            .rounded_rect([0.0, 0.0, 11.0, 4.0], 2.0, color)
            .rounded_rect([14.0, 0.0, 6.0, 4.0], 2.0, color.alpha(0.75)),
        // Three-dot kernel / codemap dash
        "kernels" | "kernel" | "codemap" => Shape::new()
            .rounded_rect([0.0, 0.0, 5.0, 4.0], 2.0, color)
            .rounded_rect([7.5, 0.0, 5.0, 4.0], 2.0, color)
            .rounded_rect([15.0, 0.0, 5.0, 4.0], 2.0, color.alpha(0.75)),
        // Framed browser / desktop dash
        "browser" | "web" | "vm" | "desktop" => Shape::new()
            .rounded_rect([0.0, 0.0, 20.0, 4.0], 2.0, color.alpha(0.35))
            .rounded_rect([2.0, 1.0, 12.0, 2.0], 1.0, color),
        // Split twin-bar whiteboard / deck dash
        "whiteboard" | "deck" => Shape::new()
            .rounded_rect([0.0, 0.0, 9.0, 4.0], 2.0, color)
            .rounded_rect([11.0, 0.0, 9.0, 4.0], 2.0, color.alpha(0.85)),
        // Default solid tic-tac bar
        _ => Shape::new().rounded_rect([0.0, 0.0, 20.0, 4.0], 2.0, color),
    };
    let mut glyph = canvas(shape).size(20.0, 4.0).a11y_hidden();
    if running {
        glyph = glyph.looping(LoopSpec::opacity(1.8, 0.0, 0.45, 1.0).essential(true));
    }
    glyph
}

/// Compact `LinksDash` button (`LinksTray.tsx`) — opens drawer or restores link tile.
pub fn view_links_dash(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let links = s
        .status
        .trays
        .get(session_id)
        .map(|tr| tr.links.as_slice())
        .unwrap_or(&[]);
    if links.is_empty() {
        return el();
    }
    let t = tok(cx);
    let sid = session_id.to_string();
    let count = links.len();
    let first_link = links[0].clone();
    let (drag_payload, drag_label) = link_drag(&first_link.0, &first_link.1);
    let label = if count == 1 {
        format!("Link: {}", first_link.1)
    } else {
        format!("{count} links")
    };

    let btn = row()
        .key(format!("status/links-dash/{session_id}"))
        .items_center()
        .gap(4.0)
        .h(20.0)
        .px(5.0)
        .radius(999.0)
        .hover_fill(t.bg_layer_2)
        .role("button")
        .label(label)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(links_dash_shape(t.dash_link))
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let tr = s.status.trays.entry(sid.clone()).or_default();
            tr.horizon_open = !tr.horizon_open;
            if rune::is_headless() {
                tr.horizon_anim = if tr.horizon_open { 1.0 } else { 0.0 };
            }
        });
    attach_tray_drag(btn, drag_payload, drag_label)
}

/// Compact `DocsDashes` button (`DocsTray.tsx`) — up to 3 lapis dashes + drag-to-split.
pub fn view_docs_dashes(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let docs = s
        .status
        .trays
        .get(session_id)
        .map(|tr| tr.docs.as_slice())
        .unwrap_or(&[]);
    if docs.is_empty() {
        return el();
    }
    let t = tok(cx);
    let sid = session_id.to_string();
    let mut strip = row()
        .key(format!("status/docs-dashes/{session_id}"))
        .items_center()
        .gap(3.0);

    for (idx, (doc_id, doc_title)) in docs.iter().take(3).enumerate() {
        let did = doc_id.clone();
        let dtitle = doc_title.clone();
        let sid_open = sid.clone();
        let (drag_payload, drag_label) = doc_drag(&did, &dtitle);
        let dash = row()
            .key(format!("status/docs-dash/{session_id}/{idx}"))
            .items_center()
            .gap(4.0)
            .h(20.0)
            .px(5.0)
            .radius(999.0)
            .hover_fill(t.bg_layer_2)
            .role("button")
            .label(format!("Document: {dtitle}"))
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(
                el().size(14.0, 4.0)
                    .radius(999.0)
                    .fill(t.project_lapis)
                    .a11y_hidden(),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                panes::open_tile(
                    s,
                    TileKind::Note,
                    sid_open.clone(),
                    Some(format!("doc:{did}")),
                    dtitle.clone(),
                    json!({ "docId": did, "title": dtitle }),
                    None,
                    tx,
                );
            });
        strip = strip.child(attach_tray_drag(dash, drag_payload, drag_label));
    }

    if docs.len() > 3 {
        let extra = docs.len() - 3;
        let sid_more = sid;
        strip = strip.child(
            row()
                .key(format!("status/docs-more/{session_id}"))
                .items_center()
                .h(18.0)
                .px(5.0)
                .radius(999.0)
                .fill(t.bg_layer_2)
                .role("button")
                .label(format!("{extra} more documents"))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text(format!("+{extra}"))
                        .font(text_xs_mono(weight::MEDIUM))
                        .color(t.fg_secondary),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    let tr = s.status.trays.entry(sid_more.clone()).or_default();
                    tr.horizon_open = true;
                    if rune::is_headless() {
                        tr.horizon_anim = 1.0;
                    }
                }),
        );
    }

    strip
}

// ---------------------------------------------------------------------------
// Compact horizontal TrayItems pill strip (`TrayItems.tsx`)
// ---------------------------------------------------------------------------

/// Render a single compact pill in the horizontal tray bar with click-to-open-tile
/// and drag-to-split via `panes::begin_drag`.
fn view_tray_pill(cx: &Cx<State>, session_id: &str, item: &TrayPillItem) -> El {
    let t = tok(cx);
    let accent = category_color(&t, &item.kind);
    let sid = session_id.to_string();
    let item_for_click = item.clone();
    let (drag_payload, drag_label) = tray_item_drag(item, session_id);

    let mut dot = el()
        .size(6.0, 6.0)
        .radius(999.0)
        .fill(accent)
        
        .a11y_hidden();
    if item.running {
        dot = dot.looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0).essential(true));
    }

    let mut pill = row()
        .key(format!("status/tray-pill/{session_id}/{}", item.id))
        .items_center()
        .gap(5.0)
        .h(22.0)
        .px(7.0)
        .max_w(156.0)
        .min_w(0.0)
        .radius(999.0)
        .fill(t.bg_layer_2.alpha(0.85))
        .hover_fill(t.bg_layer_3)
        .border(1.0, t.border_subtle)
        .role("button")
        .label(format!("Open {}", item.label))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(dot)
        .child(
            text(item.label.clone())
                .font(text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.fg_primary)
                .truncate(),
        );

    if let Some(badge) = item.badge.as_deref()
        && !badge.is_empty()
    {
        pill = pill.child(
            text(badge.to_string())
                .font(text_px(10.0, 14.0, weight::MEDIUM).family(crate::theme::font::MONO))
                .color(t.fg_tertiary)
                ,
        );
    }

    let pill = pill.on_press(move |s: &mut State, tx: &mut Tx| {
        open_tray_item_tile(s, &sid, &item_for_click, tx);
    });

    attach_tray_drag(pill, drag_payload, drag_label)
}

/// Compact horizontal `TrayItems` pill bar fitted to width with `+N` overflow button,
/// plus `LinksDash` and `DocsDashes`.
pub fn view(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let Some(tray) = s.status.trays.get(session_id) else {
        return el();
    };
    if tray.tray_items.is_empty() && tray.docs.is_empty() && tray.links.is_empty() {
        return el();
    }
    let t = tok(cx);
    let (visible, overflow) = fit_tray_pills(&tray.tray_items, DEFAULT_PILL_STRIP_BUDGET_PX);

    let mut strip = row()
        .key(format!("status/tray-items/{session_id}"))
        .items_center()
        .gap(5.0)
        .min_w(0.0);

    for item in tray.tray_items.iter().take(visible) {
        strip = strip.child(view_tray_pill(cx, session_id, item));
    }

    if overflow > 0 {
        let sid = session_id.to_string();
        strip = strip.child(
            row()
                .key(format!("status/tray-overflow/{session_id}"))
                .items_center()
                .h(22.0)
                .px(7.0)
                .radius(999.0)
                .fill(t.bg_layer_2)
                .hover_fill(t.bg_layer_3)
                .border(1.0, t.border_subtle)
                .role("button")
                .label(format!("Show {overflow} more background items"))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .child(
                    text(format!("+{overflow}"))
                        .font(text_px(11.0, 15.0, weight::MEDIUM).family(crate::theme::font::MONO))
                        .color(t.fg_secondary),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    let tr = s.status.trays.entry(sid.clone()).or_default();
                    tr.horizon_open = !tr.horizon_open;
                    if rune::is_headless() {
                        tr.horizon_anim = if tr.horizon_open { 1.0 } else { 0.0 };
                    }
                }),
        );
    }

    if !tray.links.is_empty() {
        strip = strip.child(view_links_dash(s, cx, session_id));
    }
    if !tray.docs.is_empty() {
        strip = strip.child(view_docs_dashes(s, cx, session_id));
    }

    strip
}

// ---------------------------------------------------------------------------
// Expanded drawer card bodies (`TrayTiles`, `DocsCards`, `LinksCard`)
// ---------------------------------------------------------------------------

/// Render a row inside an expanded drawer card (Jobs, Terminals, Artifacts, etc.)
/// supporting both click-to-open-tile and drag-to-split.
pub fn view_tray_item_row(cx: &Cx<State>, session_id: &str, item: &TrayPillItem) -> El {
    let t = tok(cx);
    let accent = category_color(&t, &item.kind);
    let sid = session_id.to_string();
    let item_click = item.clone();
    let (drag_payload, drag_label) = tray_item_drag(item, session_id);

    let mut dot = el()
        .size(7.0, 7.0)
        .radius(999.0)
        .fill(accent)
        
        .a11y_hidden();
    if item.running {
        dot = dot.looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0).essential(true));
    }

    let mut item_row = row()
        .key(format!("status/tray-row/{session_id}/{}", item.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(5.0)
        .radius(8.0)
        .hover_fill(t.bg_layer_2)
        .role("button")
        .label(format!("Open {}", item.label))
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .child(dot)
        .child(
            text(item.label.clone())
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );

    if let Some(badge) = item.badge.as_deref()
        && !badge.is_empty()
    {
        item_row = item_row.child(
            el().px(6.0)
                .py(1.0)
                .radius(999.0)
                .fill(t.bg_layer_2)
                
                .child(
                    text(badge.to_string())
                        .font(text_px(10.0, 14.0, weight::MEDIUM).family(crate::theme::font::MONO))
                        .color(t.fg_secondary),
                ),
        );
    }

    item_row = item_row.child(icons::external_link(11.0, t.fg_tertiary));
    let item_row = item_row.on_press(move |s: &mut State, tx: &mut Tx| {
        open_tray_item_tile(s, &sid, &item_click, tx);
    });
    attach_tray_drag(item_row, drag_payload, drag_label)
}

/// Expanded `DocsCards` body (`DocsTray.tsx`).
pub fn view_docs_card_body(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let docs = s
        .status
        .trays
        .get(session_id)
        .map(|tr| tr.docs.as_slice())
        .unwrap_or(&[]);
    let t = tok(cx);
    let mut list = col().w_full().min_w(0.0).gap(2.0);
    for (doc_id, title) in docs {
        let sid = session_id.to_string();
        let did = doc_id.clone();
        let dtitle = title.clone();
        let (drag_payload, drag_label) = doc_drag(&did, &dtitle);
        let r = row()
            .key(format!("status/doc-row/{session_id}/{doc_id}"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(8.0)
            .py(5.0)
            .radius(8.0)
            .hover_fill(t.bg_layer_2)
            .role("button")
            .label(format!("Open document {dtitle}"))
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(icons::file_text(13.0, t.project_lapis))
            .child(
                text(dtitle.clone())
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            )
            .child(icons::external_link(11.0, t.fg_tertiary))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                panes::open_tile(
                    s,
                    TileKind::Note,
                    sid.clone(),
                    Some(format!("doc:{did}")),
                    dtitle.clone(),
                    json!({ "docId": did, "title": dtitle }),
                    None,
                    tx,
                );
            });
        list = list.child(attach_tray_drag(r, drag_payload, drag_label));
    }
    list
}

/// Expanded `LinksCard` body (`LinksTray.tsx`).
pub fn view_links_card_body(s: &State, cx: &mut Cx<State>, session_id: &str) -> El {
    let links = s
        .status
        .trays
        .get(session_id)
        .map(|tr| tr.links.as_slice())
        .unwrap_or(&[]);
    let t = tok(cx);
    let mut list = col().w_full().min_w(0.0).gap(2.0);
    for (idx, (url, label)) in links.iter().enumerate() {
        let sid = session_id.to_string();
        let url_c = url.clone();
        let label_c = if label.is_empty() {
            url.clone()
        } else {
            label.clone()
        };
        let (drag_payload, drag_label) = link_drag(&url_c, &label_c);
        let r = row()
            .key(format!("status/link-row/{session_id}/{idx}"))
            .w_full()
            .min_w(0.0)
            .items_center()
            .gap(8.0)
            .px(8.0)
            .py(5.0)
            .radius(8.0)
            .hover_fill(t.bg_layer_2)
            .role("button")
            .label(format!("Open link {label_c}"))
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .child(icons::link_2(13.0, t.dash_link))
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(
                        text(label_c.clone())
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary)
                            .truncate(),
                    )
                    .child(
                        text(url_c.clone())
                            .font(text_px(10.5, 14.5, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .truncate(),
                    ),
            )
            .child(spacer())
            .child(icons::external_link(11.0, t.fg_tertiary))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                panes::open_tile(
                    s,
                    TileKind::Browser,
                    sid.clone(),
                    Some(format!("link:{url_c}")),
                    label_c.clone(),
                    json!({ "url": url_c, "title": label_c }),
                    None,
                    tx,
                );
            });
        list = list.child(attach_tray_drag(r, drag_payload, drag_label));
    }
    list
}
