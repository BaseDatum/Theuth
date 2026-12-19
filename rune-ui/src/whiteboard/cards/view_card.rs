//! Embedded Library Viewer card body.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/cards/ViewCard.tsx`
//! and `crates/desktop/ui/src/components/whiteboard/view-card.ts`.
//!
//! Owned by lane `whiteboard-cards`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::Markdown;

use crate::app::{Route, State};
use crate::icons;
use crate::library::router::{
    LibraryRoute, ViewHost, on_route_enter, parse_view_path, query_param, view_route,
};
use crate::panes::tiles::open::{
    normalize_view_path, open_view_from_card, talk_pane_to_keep, view_title,
};
use crate::theme::{Tok, text_px, text_xs, text_xs_mono, tok, weight};
use crate::theme_kit;
use crate::whiteboard::lod::LodLevel;
use crate::whiteboard::model::{Card, CardKind, FrameColour};

/// Maximum accepted app-relative view path length (`view-card.ts`).
pub const MAX_VIEW_PATH_LEN: usize = 512;

/// Target that should leave an embedded view card and open in the outer workspace (`leavesCard`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaveTarget {
    Chat(String),
    Whiteboard(String),
}

/// Detect whether `raw` leaves an embedded view card (nested whiteboard or chat session).
pub fn leaves_card(raw: &str) -> Option<LeaveTarget> {
    let norm = normalize_view_path(raw);
    let clean = norm.split(['?', '#']).next().unwrap_or(&norm);
    if let Some(id) = clean.strip_prefix("/c/")
        && !id.is_empty()
    {
        return Some(LeaveTarget::Chat(id.to_string()));
    }
    if let Some(id) = clean.strip_prefix("/whiteboards/")
        && !id.is_empty()
    {
        return Some(LeaveTarget::Whiteboard(id.to_string()));
    }
    if let Some(id) = clean.strip_prefix("/whiteboard/")
        && !id.is_empty()
    {
        return Some(LeaveTarget::Whiteboard(id.to_string()));
    }
    None
}

/// Validate and normalize a stored `View` card path (`viewCardPath` in `view-card.ts`).
///
/// Rejects empty paths, overlong paths (> 512 chars), protocol-relative or external URLs,
/// root `/`, chat sessions `/c/<id>`, and nested whiteboards `/whiteboards/<id>`.
pub fn view_card_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_VIEW_PATH_LEN {
        return None;
    }
    if trimmed.starts_with("//") || trimmed.contains("://") {
        return None;
    }
    let norm = normalize_view_path(trimmed);
    if norm == "/" || !norm.starts_with('/') {
        return None;
    }
    if leaves_card(&norm).is_some() {
        return None;
    }
    Some(norm)
}

/// Resolve display title for a `View` card (`viewCardTitle` in `view-card.ts`).
pub fn view_card_title(path: &str, explicit_title: Option<&str>) -> String {
    if let Some(title) = explicit_title.map(str::trim).filter(|t| !t.is_empty()) {
        return title.to_string();
    }
    let norm = normalize_view_path(path);
    let clean = norm.split(['?', '#']).next().unwrap_or(&norm);
    if clean == "/tasks/graph" {
        if let Some(project) = query_param(&norm, "project") {
            return format!("Tasks · {project}");
        }
        return "Tasks Graph".to_string();
    }
    view_title(&norm)
}

// ---------------------------------------------------------------------------
// Per-card inner navigation stack (Back button support matching `ViewCard.tsx`)
// ---------------------------------------------------------------------------

thread_local! {
    static VIEW_CARD_NAV: RefCell<BTreeMap<String, Vec<String>>> = const { RefCell::new(BTreeMap::new()) };
}

fn active_path(card_id: &str, root: &str) -> String {
    VIEW_CARD_NAV.with(|nav| {
        nav.borrow()
            .get(card_id)
            .and_then(|stack| stack.last().cloned())
            .unwrap_or_else(|| root.to_string())
    })
}

/// Push a nested route onto a view card's internal history stack.
pub fn push_card_path(card_id: &str, root: &str, next: &str) {
    let Some(valid) = view_card_path(next) else {
        return;
    };
    VIEW_CARD_NAV.with(|nav| {
        let mut map = nav.borrow_mut();
        let stack = map
            .entry(card_id.to_string())
            .or_insert_with(|| vec![root.to_string()]);
        if stack.last().map(String::as_str) != Some(valid.as_str()) {
            stack.push(valid);
        }
    });
}

/// True when `card_id` has navigated deeper than its root view path.
pub fn can_go_back(card_id: &str) -> bool {
    VIEW_CARD_NAV.with(|nav| nav.borrow().get(card_id).is_some_and(|st| st.len() > 1))
}

/// Pop the top route from `card_id`'s internal history stack.
pub fn go_back(card_id: &str) {
    VIEW_CARD_NAV.with(|nav| {
        if let Some(stack) = nav.borrow_mut().get_mut(card_id)
            && stack.len() > 1
        {
            stack.pop();
        }
    });
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn card_accent(colour: Option<FrameColour>, t: &Tok) -> Color {
    match colour {
        Some(FrameColour::Blue) => t.wb_blue,
        Some(FrameColour::Green) => t.wb_green,
        Some(FrameColour::Amber) => t.wb_amber,
        Some(FrameColour::Red) => t.wb_red,
        Some(FrameColour::Violet) => t.wb_violet,
        Some(FrameColour::Neutral) | None => t.wb_violet,
    }
}

fn route_icon(route: &LibraryRoute, size: f32, color: Color) -> El {
    match route {
        LibraryRoute::ArtifactDetail { .. } | LibraryRoute::ArtifactsList => {
            icons::sparkles(size, color)
        }
        LibraryRoute::WebArchive { .. } => icons::globe(size, color),
        LibraryRoute::NoteDetail { .. } | LibraryRoute::NotesList => icons::file_text(size, color),
        LibraryRoute::Knowledge { .. }
        | LibraryRoute::NotebooksList
        | LibraryRoute::NotebookDetail { .. } => icons::book_open(size, color),
        LibraryRoute::DeckDetail { .. } | LibraryRoute::DecksList => icons::layers(size, color),
        LibraryRoute::TerminalsList
        | LibraryRoute::TerminalHistory { .. }
        | LibraryRoute::NodeTerminal { .. } => icons::terminal(size, color),
        LibraryRoute::MeetingsList
        | LibraryRoute::MeetingDetail { .. }
        | LibraryRoute::MeetingNew
        | LibraryRoute::MeetingBriefs => icons::message_square(size, color),
        LibraryRoute::Skills { .. } | LibraryRoute::Tools { .. } => icons::file_code_2(size, color),
        _ => icons::layout_dashboard(size, color),
    }
}

fn resolve_host_session(s: &State) -> String {
    talk_pane_to_keep(s)
        .or_else(|| s.panes.focused.clone())
        .or_else(|| s.panes.first.clone())
        .unwrap_or_default()
}

fn open_in_pane(s: &mut State, path: &str, title: &str, tx: &mut Tx) {
    let host_session = resolve_host_session(s);
    open_view_from_card(s, path, Some(title), &host_session, tx);
    let parsed = parse_view_path(path);
    on_route_enter(s, &parsed, tx);
    if matches!(s.route, Route::NewChat | Route::View(_)) && !s.panes.leaves.is_empty() {
        s.route = Route::Session(host_session);
    }
    tx.instant();
}

fn invalid_view_chip(t: &Tok, message: &str) -> El {
    col()
        .w_full()
        .h_full()
        .items_center()
        .justify_center()
        .padding(14.0)
        .fill(t.bg_layer_1)
        .child(
            row()
                .px(10.0)
                .py(6.0)
                .gap(6.0)
                .items_center()
                .radius(8.0)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::alert_circle(14.0, t.status_warning_fg))
                .child(text(message).font(text_xs(weight::MEDIUM)).color(t.status_warning_fg)),
        )
}

// ---------------------------------------------------------------------------
// Frozen seam renderer
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, card: &Card, lod: LodLevel) -> El {
    let t = tok(cx);
    let accent = card_accent(card.colour, t);
    let (raw_path, tile_kind) = match &card.kind {
        CardKind::View { path, tile_kind } => (path.as_str(), tile_kind.as_deref()),
        _ => ("", None),
    };

    let valid_root = view_card_path(raw_path);
    let fallback_title = (!card.title.trim().is_empty()).then_some(card.title.as_str());

    // 1. Schematic LOD: ultra-cheap colour block + icon + single truncated title (zero inner viewer).
    if lod == LodLevel::Schematic {
        let title = match &valid_root {
            Some(root) => view_card_title(root, fallback_title),
            None => fallback_title.unwrap_or("App view").to_string(),
        };
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.08))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::layout_dashboard(15.0, accent))
                    .child(
                        text(&title).font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    let Some(root_path) = valid_root else {
        return invalid_view_chip(t, "Not an app view");
    };

    let current = active_path(&card.id, &root_path);
    let route = parse_view_path(&current);
    let title = view_card_title(&current, fallback_title);

    // 2. Compact LOD: compact header + route path pill + optional tile_kind badge.
    if lod == LodLevel::Compact {
        let mut header = row()
            .w_full()
            .items_center()
            .gap(6.0)
            .child(route_icon(&route, 13.0, accent))
            .child(
                text(&title).font(text_xs(weight::SEMIBOLD))
                    .color(t.fg_primary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );

        if let Some(kind_label) = tile_kind.filter(|k| !k.trim().is_empty()) {
            header = header.child(
                el().px(5.0)
                    .py(1.0)
                    .radius(4.0)
                    .fill(accent.alpha(0.12))
                    .child(
                        text(kind_label).font(text_px(10.0, 14.0, weight::MEDIUM)).color(accent),
                    ),
            );
        }

        let mut root = col()
            .w_full()
            .h_full()
            .padding(10.0)
            .gap(6.0)
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(header)
            .child(
                el().px(6.0)
                    .py(3.0)
                    .radius(5.0)
                    .fill(t.bg_layer_2)
                    .border(1.0, t.border_subtle)
                    .child(
                        text(&current).font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .truncate(),
                    ),
            );

        if !card.body.trim().is_empty() {
            root = root.child(
                text(card.body.trim()).font(text_px(11.0, 15.0, weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap()
                    .max_lines(3),
            );
        }
        return root;
    }

    // 3. Full LOD: interactive header bar (Back / icon + title + Open in pane) + embedded viewer.
    let has_back = can_go_back(&card.id);
    let back_card_id = card.id.clone();

    let leading = if has_back {
        el().key(format!("wb-view-back-{}", card.id))
            .padding(3.0)
            .radius(4.0)
            .hover_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .label("Back")
            .press_on_return()
            .on_press(move |_st: &mut State, tx: &mut Tx| {
                go_back(&back_card_id);
                tx.instant();
            })
            .child(icons::chevron_left(13.0, t.fg_secondary))
    } else {
        route_icon(&route, 13.0, accent)
    };

    let open_path = current.clone();
    let open_title = title.clone();

    let mut header = row()
        .w_full()
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .fill(t.bg_layer_2)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(leading)
        .child(
            text(&title).font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if let Some(kind_label) = tile_kind.filter(|k| !k.trim().is_empty()) {
        header = header.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(accent.alpha(0.12))
                .child(text(kind_label).font(text_px(10.0, 14.0, weight::MEDIUM)).color(accent)),
        );
    }

    header = header.child(
        row()
            .key(format!("wb-view-open-{}", card.id))
            .px(6.0)
            .py(3.0)
            .gap(4.0)
            .items_center()
            .radius(5.0)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .hover_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .label("Open in pane")
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                open_in_pane(st, &open_path, &open_title, tx);
            })
            .child(icons::external_link(11.0, t.fg_secondary))
            .child(
                text("Open in pane").font(text_px(11.0, 14.0, weight::MEDIUM)).color(t.fg_secondary),
            ),
    );

    let body = match &route {
        LibraryRoute::WhiteboardDetail { .. } => {
            invalid_view_chip(t, "Cannot embed a whiteboard inside a whiteboard")
        }
        LibraryRoute::Unknown { path } => {
            if !card.body.trim().is_empty() {
                let kit = theme_kit::kit(cx);
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .padding(12.0)
                    .scroll(ScrollSpec::default())
                    .child(Markdown::new(card.body.trim()).build(&kit))
            } else {
                let open_path_cta = path.clone();
                let open_title_cta = title.clone();
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .items_center()
                    .justify_center()
                    .gap(8.0)
                    .padding(16.0)
                    .child(route_icon(&route, 22.0, accent))
                    .child(
                        text(&title).font(text_px(13.0, 18.0, weight::SEMIBOLD)).color(t.fg_primary),
                    )
                    .child(
                        text(path).font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .truncate(),
                    )
                    .child(
                        row()
                            .key(format!("wb-view-cta-{}", card.id))
                            .px(10.0)
                            .py(5.0)
                            .gap(5.0)
                            .items_center()
                            .radius(6.0)
                            .fill(t.bg_layer_2)
                            .border(1.0, t.border_default)
                            .hover_fill(t.bg_layer_3)
                            .cursor(Cursor::Pointer)
                            .label("Open in pane")
                            .press_on_return()
                            .on_press(move |st: &mut State, tx: &mut Tx| {
                                open_in_pane(st, &open_path_cta, &open_title_cta, tx);
                            })
                            .child(icons::external_link(12.0, t.fg_primary))
                            .child(
                                text("Open in pane").font(text_xs(weight::MEDIUM)).color(t.fg_primary),
                            ),
                    )
            }
        }
        _ => {
            let host = ViewHost::Tile {
                tile_id: format!("wb-view-{}", card.id),
                host_session: resolve_host_session(s),
                is_first_panel: false,
                tiled: true,
            };
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .clip_soft(0.0)
                .child(view_route(s, cx, &route, &host))
        }
    };

    col()
        .w_full()
        .h_full()
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(header)
        .child(body)
}
