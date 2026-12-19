//! Port of `crates/desktop/ui/src/components/tiles/kinds/view.tsx`:
//! renders any Library, Vault, or Viewer route inside a [`TileFrame`] with per-tile memory
//! navigation history (`s.library.view_tile_history`), Back/Forward navigation bar, title sync,
//! and outer-route interception (`/c/$session`, `/new`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::{Route, State};
use crate::icons;
use crate::library::router::{self, LibraryRoute, ViewHost};
use crate::panes::lib_tiles;
use crate::panes::tiles::host;
use crate::panes::tiles::open::{normalize_view_path, view_title};
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame::{self, TileFrameOptions};
use crate::panes::{TileId, TileRecord};
use crate::theme::{radius, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonSize, ButtonVariant, button, tooltip};

/// Per-tile forward history stack `(expected_active_path, stack)` complementing frozen
/// `s.library.view_tile_history`. Storing the active path invalidates stale forward entries
/// automatically whenever a viewer navigates via `router::navigate_in_host`.
fn forward_stacks() -> &'static Mutex<HashMap<TileId, (String, Vec<String>)>> {
    static STACKS: OnceLock<Mutex<HashMap<TileId, (String, Vec<String>)>>> = OnceLock::new();
    STACKS.get_or_init(|| Mutex::new(HashMap::new()))
}

enum OuterRoute {
    Chat(String),
    NewChat,
}

/// Detect routes that belong to the outer workspace rather than a nested `ViewTile`
/// (`isOuterRoute` in `crates/desktop/ui/src/components/tiles/kinds/view.tsx`).
fn detect_outer_route(href: &str) -> Option<OuterRoute> {
    let path = normalize_view_path(href);
    let clean = path.split(['?', '#']).next().unwrap_or(&path);
    if let Some(rest) = clean.strip_prefix("/c/") {
        let seg = rest.split('/').next().unwrap_or("");
        if !seg.is_empty() {
            return Some(OuterRoute::Chat(lib_tiles::decode_uri_component(seg)));
        }
    }
    if clean == "/new" {
        return Some(OuterRoute::NewChat);
    }
    None
}

/// Initial path configured on a `ViewTile` from its props or tile key.
fn initial_tile_path(tile: &TileRecord) -> String {
    let raw = tile
        .props
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| {
            let k = tile.key.trim();
            if k.is_empty() { None } else { Some(k) }
        })
        .unwrap_or("/library");
    normalize_view_path(raw)
}

/// Resolve the active route path for a `ViewTile`: reads top of `s.library.view_tile_history`,
/// gracefully ignoring empty/stale entries and falling back to `props["path"]` / `tile.key`.
pub fn active_path(s: &State, tile: &TileRecord) -> String {
    if let Some(stack) = s.library.view_tile_history.get(&tile.id)
        && let Some(top) = stack.last().map(String::as_str).map(str::trim)
        && !top.is_empty()
    {
        return normalize_view_path(top);
    }
    initial_tile_path(tile)
}

/// Derive a live title for a parsed [`LibraryRoute`] from loaded viewer state when available,
/// falling back to [`view_title`].
pub fn live_route_title(s: &State, path: &str) -> String {
    match router::parse_view_path(path) {
        LibraryRoute::DeckDetail { deck_id, .. } => s
            .deck
            .open
            .get(&deck_id)
            .and_then(|e| e.detail.as_ref())
            .map(|d| d.doc.title.trim())
            .filter(|t| !t.is_empty())
            .or_else(|| {
                s.deck
                    .list
                    .iter()
                    .find(|d| d.id == deck_id)
                    .map(|d| d.title.trim())
                    .filter(|t| !t.is_empty())
            })
            .map(str::to_owned)
            .unwrap_or_else(|| view_title(path)),
        LibraryRoute::FrontPage { .. } => "Frontpage".to_owned(),
        LibraryRoute::NoteDetail { doc_id, .. } => s
            .viewers
            .notes
            .docs
            .iter()
            .find(|d| d.id == doc_id)
            .map(|d| d.title.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| view_title(path)),
        LibraryRoute::WhiteboardDetail { doc_id } => s
            .whiteboard
            .list
            .iter()
            .find(|d| d.id == doc_id)
            .map(|d| d.title.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| view_title(path)),
        LibraryRoute::WebArchive { archive_id, .. } => s
            .viewers
            .webarchive
            .by_id
            .get(&archive_id)
            .and_then(|r| r.detail.as_ref())
            .map(|d| d.item.title.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| view_title(path)),
        LibraryRoute::Skills {
            name: Some(name), ..
        } if !name.trim().is_empty() => lib_tiles::decode_uri_component(&name),
        LibraryRoute::Unknown { .. } if path == "/" => "Library".to_owned(),
        _ => view_title(path),
    }
}

/// Resolve the display title for a `ViewTile`, honoring synced titles (`view_tile_titles`),
/// live viewer titles on in-tile navigation, explicit tile titles, and route fallbacks.
pub fn resolved_title(s: &State, tile: &TileRecord) -> String {
    if let Some(synced) = s.library.view_tile_titles.get(&tile.id)
        && !synced.trim().is_empty()
    {
        return synced.trim().to_owned();
    }

    let current = active_path(s, tile);
    let prop_path = initial_tile_path(tile);
    let key_path = (!tile.key.trim().is_empty()).then(|| normalize_view_path(&tile.key));

    let navigated_away = s
        .library
        .view_tile_history
        .get(&tile.id)
        .is_some_and(|stack| {
            stack.len() > 1
                || key_path
                    .as_deref()
                    .is_some_and(|kp| kp.starts_with('/') && kp != current.as_str())
        });

    if !navigated_away {
        if let Some(explicit) = tile
            .props
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            return explicit.to_owned();
        }
        let tile_trimmed = tile.title.trim();
        if !tile_trimmed.is_empty() && tile_trimmed != "View" && current == prop_path {
            return tile_trimmed.to_owned();
        }
    }

    live_route_title(s, &current)
}

/// Navigate inside an open `ViewTile`, pushing onto `s.library.view_tile_history`, syncing
/// `tile.props` + tile title, and triggering `router::on_route_enter`. Outer workspace routes
/// (`/c/$session`, `/new`) are intercepted and opened in the outer workspace.
pub fn navigate_tile(
    s: &mut State,
    tile_id: &str,
    path: &str,
    title: Option<String>,
    tx: &mut Tx,
) {
    prune_stale_history(s);
    let norm = normalize_view_path(path);

    if let Some(outer) = detect_outer_route(&norm) {
        match outer {
            OuterRoute::Chat(session_id) => {
                crate::panes::open_chat(s, session_id.clone(), tx);
                crate::app::navigate(s, Route::Session(session_id), tx);
            }
            OuterRoute::NewChat => {
                crate::app::navigate(s, Route::NewChat, tx);
            }
        }
        return;
    }

    let seed_path = s.panes.tiles.get(tile_id).map(initial_tile_path);
    let stack = s
        .library
        .view_tile_history
        .entry(tile_id.to_owned())
        .or_default();
    if stack.is_empty()
        && let Some(seed) = seed_path
        && seed != norm
    {
        stack.push(seed);
    }
    if stack.last().map(String::as_str) != Some(norm.as_str()) {
        stack.push(norm.clone());
    }

    if let Ok(mut fwd) = forward_stacks().lock() {
        fwd.remove(tile_id);
    }

    apply_tile_route_update(s, tile_id, &norm, title, tx);
}

/// Navigate one step back in a `ViewTile`'s memory history.
pub fn tile_go_back(s: &mut State, tile_id: &str, tx: &mut Tx) -> bool {
    prune_stale_history(s);

    let key_fallback = s
        .panes
        .tiles
        .get(tile_id)
        .filter(|t| !t.key.trim().is_empty())
        .map(|t| normalize_view_path(&t.key))
        .filter(|p| p.starts_with('/'));

    let target = {
        let Some(stack) = s.library.view_tile_history.get_mut(tile_id) else {
            return false;
        };
        if stack.len() > 1 {
            let popped = stack.pop();
            let prev = stack.last().cloned();
            if let (Some(popped), Some(prev_path)) = (popped, prev.as_ref())
                && let Ok(mut fwd) = forward_stacks().lock()
            {
                let entry = fwd
                    .entry(tile_id.to_owned())
                    .or_insert_with(|| (prev_path.clone(), Vec::new()));
                entry.0 = prev_path.clone();
                entry.1.push(popped);
            }
            prev
        } else if stack.len() == 1
            && let Some(prev) = key_fallback
            && stack[0] != prev
        {
            let popped = stack.pop();
            stack.push(prev.clone());
            if let Some(popped) = popped
                && let Ok(mut fwd) = forward_stacks().lock()
            {
                let entry = fwd
                    .entry(tile_id.to_owned())
                    .or_insert_with(|| (prev.clone(), Vec::new()));
                entry.0 = prev.clone();
                entry.1.push(popped);
            }
            Some(prev)
        } else {
            None
        }
    };

    let Some(next_path) = target else {
        return false;
    };

    apply_tile_route_update(s, tile_id, &next_path, None, tx);
    true
}

/// Navigate one step forward in a `ViewTile`'s memory history.
pub fn tile_go_forward(s: &mut State, tile_id: &str, tx: &mut Tx) -> bool {
    prune_stale_history(s);

    let current = s
        .panes
        .tiles
        .get(tile_id)
        .map(|t| active_path(s, t));

    let next_path = forward_stacks().lock().ok().and_then(|mut fwd| {
        let (expected, entries) = fwd.get_mut(tile_id)?;
        if let Some(cur) = current.as_deref()
            && expected != cur
        {
            fwd.remove(tile_id);
            return None;
        }
        let next = entries.pop()?;
        if entries.is_empty() {
            fwd.remove(tile_id);
        } else {
            *expected = next.clone();
        }
        Some(next)
    });

    let Some(next_path) = next_path else {
        return false;
    };

    let seed_path = s.panes.tiles.get(tile_id).map(initial_tile_path);
    let stack = s
        .library
        .view_tile_history
        .entry(tile_id.to_owned())
        .or_default();
    if stack.is_empty()
        && let Some(seed) = seed_path
        && seed != next_path
    {
        stack.push(seed);
    }
    if stack.last().map(String::as_str) != Some(next_path.as_str()) {
        stack.push(next_path.clone());
    }

    apply_tile_route_update(s, tile_id, &next_path, None, tx);
    true
}

/// Remove a closed `ViewTile`'s history, title override, and forward stack entries.
pub fn cleanup_tile_history(s: &mut State, tile_id: &str) {
    s.library.view_tile_history.remove(tile_id);
    s.library.view_tile_titles.remove(tile_id);
    if let Ok(mut fwd) = forward_stacks().lock() {
        fwd.remove(tile_id);
    }
}

/// Prune any `view_tile_history` / `view_tile_titles` / forward-stack entries for tiles
/// that are no longer present in `s.panes.tiles`.
pub fn prune_stale_history(s: &mut State) {
    let tiles = &s.panes.tiles;
    s.library
        .view_tile_history
        .retain(|tid, _| tiles.contains_key(tid));
    s.library
        .view_tile_titles
        .retain(|tid, _| tiles.contains_key(tid));
    if let Ok(mut fwd) = forward_stacks().lock() {
        fwd.retain(|tid, _| tiles.contains_key(tid));
    }
}

fn apply_tile_route_update(
    s: &mut State,
    tile_id: &str,
    norm: &str,
    explicit_title: Option<String>,
    tx: &mut Tx,
) {
    let ends_on_close = s
        .panes
        .tiles
        .get(tile_id)
        .and_then(|t| t.props.get("endsOnClose"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut next_props = serde_json::Map::new();
    next_props.insert("path".to_owned(), serde_json::Value::String(norm.to_owned()));
    if let Some(ref title) = explicit_title
        && !title.trim().is_empty()
    {
        next_props.insert(
            "title".to_owned(),
            serde_json::Value::String(title.trim().to_owned()),
        );
    }
    if ends_on_close {
        next_props.insert("endsOnClose".to_owned(), serde_json::Value::Bool(true));
    }
    lib_tiles::set_tile_props(s, tile_id, serde_json::Value::Object(next_props));

    let next_title = match explicit_title
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
    {
        Some(custom) => {
            s.library
                .view_tile_titles
                .insert(tile_id.to_owned(), custom.clone());
            custom
        }
        None => {
            s.library.view_tile_titles.remove(tile_id);
            live_route_title(s, norm)
        }
    };
    lib_tiles::set_tile_title(s, tile_id, next_title);

    let parsed = router::parse_view_path(norm);
    router::on_route_enter(s, &parsed, tx);
}

fn nav_icon_button(
    cx: &mut Cx<State>,
    key: String,
    label: &'static str,
    icon: El,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let mut btn = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(!disabled)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .size(24.0, 24.0)
        .shrink_by(0.0)
        .center()
        .radius(radius::MD)
        .fill(Color::TRANSPARENT)
        .child(icon);

    if disabled {
        btn = btn.opacity(0.38);
    } else {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(on_press);
    }

    tooltip(btn, label)
}

fn history_nav_bar(
    cx: &mut Cx<State>,
    tile_id: &str,
    can_back: bool,
    can_forward: bool,
    back_label: Option<&str>,
    current_path: &str,
    depth: usize,
) -> El {
    let t = tok(cx);
    let back_tid = tile_id.to_owned();
    let fwd_tid = tile_id.to_owned();

    let back_btn = nav_icon_button(
        cx,
        format!("tile/{tile_id}/nav-back"),
        "Back",
        icons::arrow_left(14.0, t.fg_secondary).group_color(t.foreground),
        !can_back,
        move |s: &mut State, tx: &mut Tx| {
            tile_go_back(s, &back_tid, tx);
        },
    );

    let fwd_btn = nav_icon_button(
        cx,
        format!("tile/{tile_id}/nav-forward"),
        "Forward",
        icons::arrow_right(14.0, t.fg_secondary).group_color(t.foreground),
        !can_forward,
        move |s: &mut State, tx: &mut Tx| {
            tile_go_forward(s, &fwd_tid, tx);
        },
    );

    let mut bar = row()
        .key(format!("tile/{tile_id}/nav-bar"))
        .w_full()
        .h(32.0)
        .shrink_by(0.0)
        .px(8.0)
        .gap(4.0)
        .items_center()
        .fill(t.bg_layer_2.alpha(0.35))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(back_btn)
        .child(fwd_btn);

    if let Some(prev_label) = back_label {
        bar = bar
            .child(
                text(prev_label.to_owned())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .truncate()
                    .min_w(0.0),
            )
            .child(icons::chevron_right(12.0, t.fg_tertiary).shrink_by(0.0));
    }

    bar = bar.child(
        text(current_path.to_owned())
            .font(text_xs_mono(weight::NORMAL))
            .color(t.fg_secondary)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );

    if depth > 1 {
        bar = bar.child(
            text(format!("{depth}"))
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_tertiary)
                .shrink_by(0.0),
        );
    }

    bar
}

fn outer_route_redirect_view(cx: &mut Cx<State>, tile_id: &str, outer: OuterRoute) -> El {
    let t = tok(cx);
    let (heading, btn_label, on_open): (String, &'static str, Box<dyn Fn(&mut State, &mut Tx)>) =
        match outer {
            OuterRoute::Chat(sid) => {
                let open_sid = sid.clone();
                (
                    format!("Chat session {sid} opens in the main workspace."),
                    "Open chat",
                    Box::new(move |s: &mut State, tx: &mut Tx| {
                        crate::panes::open_chat(s, open_sid.clone(), tx);
                        crate::app::navigate(s, Route::Session(open_sid.clone()), tx);
                    }),
                )
            }
            OuterRoute::NewChat => (
                "New chat opens in the main workspace.".to_owned(),
                "Open New chat",
                Box::new(|s: &mut State, tx: &mut Tx| {
                    crate::app::navigate(s, Route::NewChat, tx);
                }),
            ),
        };

    col()
        .key(format!("tile/{tile_id}/outer-route"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .center()
        .padding(24.0)
        .gap(12.0)
        .child(
            text(heading)
                .font(text_sm(weight::NORMAL))
                .color(t.fg_secondary),
        )
        .child(
            button(cx, btn_label, ButtonVariant::Outline, ButtonSize::Sm)
                .key(format!("tile/{tile_id}/outer-route-open"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    on_open(s, tx);
                }),
        )
}

pub fn view(s: &State, cx: &mut Cx<State>, tile: &TileRecord, ctx: &TileContext) -> El {
    let current_path = active_path(s, tile);
    let history = s.library.view_tile_history.get(&tile.id);
    let history_len = history.map_or(0, Vec::len);

    let key_back_path = if history_len == 1 {
        let key_trim = tile.key.trim();
        if !key_trim.is_empty() {
            let kp = normalize_view_path(key_trim);
            (kp.starts_with('/') && kp != current_path).then_some(kp)
        } else {
            None
        }
    } else {
        None
    };

    let can_back = history_len > 1 || key_back_path.is_some();
    let can_forward = forward_stacks().lock().ok().is_some_and(|fwd| {
        fwd.get(&tile.id)
            .is_some_and(|(expected, entries)| expected == &current_path && !entries.is_empty())
    });

    let prev_path = if history_len > 1 {
        history.and_then(|h| h.get(h.len() - 2)).cloned()
    } else {
        key_back_path
    };
    let back_label = prev_path.as_deref().map(|p| live_route_title(s, p));

    let title_str = resolved_title(s, tile);
    let subtitle_override = if tile.subtitle.is_none() && current_path != "/" {
        let clean = current_path.split(['?', '#']).next().unwrap_or(&current_path);
        if clean.eq_ignore_ascii_case(&format!("/{title_str}")) {
            None
        } else {
            Some(current_path.clone())
        }
    } else {
        None
    };

    let host_session = host::host_session_of(s, tile)
        .unwrap_or(tile.host_session.as_str())
        .to_owned();
    let view_host = ViewHost::Tile {
        tile_id: tile.id.clone(),
        host_session,
        is_first_panel: ctx.is_first_panel,
        tiled: ctx.tiled,
    };

    let route_body = if let Some(outer) = detect_outer_route(&current_path) {
        outer_route_redirect_view(cx, &tile.id, outer)
    } else {
        let effective_path = if current_path == "/" {
            "/library"
        } else {
            current_path.as_str()
        };
        let parsed = router::parse_view_path(effective_path);
        router::view_route(s, cx, &parsed, &view_host)
    };

    let mut body = col()
        .key(format!("tile/{}/view-body", tile.id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0);

    if can_back || can_forward {
        let depth = if history_len > 1 {
            history_len
        } else if can_back {
            2
        } else {
            1
        };
        body = body.child(history_nav_bar(
            cx,
            &tile.id,
            can_back,
            can_forward,
            back_label.as_deref(),
            &current_path,
            depth,
        ));
    }

    body = body.child(
        col()
            .key(format!("tile/{}/view-outlet", tile.id))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .min_w(0.0)
            .child(route_body),
    );

    tile_frame::view_with_options(
        s,
        cx,
        tile,
        ctx.is_first_panel,
        ctx.tiled,
        Vec::new(),
        body,
        TileFrameOptions {
            title_override: Some(title_str),
            subtitle_override,
            ..Default::default()
        },
    )
}
