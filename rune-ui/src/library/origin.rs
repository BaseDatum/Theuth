//! Library return-origin banner, back navigation, moved-settings redirects, and MCP name segmenter.
//!
//! Ports:
//! - `crates/desktop/ui/src/components/library/origin.ts`
//! - `crates/desktop/ui/src/components/nav/SectionBand.tsx` (`LibraryBackBand`, `LibraryOriginBand`)
//! - `crates/desktop/ui/src/components/library/moved.ts`
//! - `crates/desktop/ui/src/components/library/names.ts`
//!
//! Owned by lane `library-core`.

use std::sync::Mutex;

use rune::{Color, Cursor, Cx, El, Tx, el, row, text};

use crate::app::{Route, State};
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::library::filter::{FilterToken, LibrarySort, format_filter_query};
use crate::library::router::{ViewHost, navigate_in_host, tile_can_go_back, tile_go_back};
use crate::new_chat::header::{MOBILE_BREAKPOINT, corner_pad_left, header_toggle};
use crate::new_chat::search_trigger::search_trigger;
use crate::new_chat::sidebar_toggle::sidebar_toggle;
use crate::theme::{Tok, text_sm, text_xs, tok, weight};

/// Query-parameter value identifying destinations opened from the full `/library` page.
pub const LIBRARY_ORIGIN: &str = "library";

/// Duration (30 min) during which a plain "← Library" still restores the remembered Library filter.
pub const FRESH_MS: u64 = 30 * 60_000;

/// Target path for the retired `/artifacts` list (`ARTIFACTS_LIBRARY` in `origin.ts`).
pub const ARTIFACTS_LIBRARY_PATH: &str = "/library?type=artifact";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LibraryReturnSearch {
    pub q: Option<String>,
    pub sort: Option<LibrarySort>,
    pub item_type: Option<String>,
}

#[derive(Default)]
struct ReturnMemory {
    search: LibraryReturnSearch,
    opened_at_ms: u64,
}

static RETURN_MEMORY: Mutex<Option<ReturnMemory>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryOrigin {
    pub path: String,
    pub label: String,
}

pub fn set_origin(s: &mut State, path: impl Into<String>, label: impl Into<String>) {
    s.library.origin = Some(LibraryOrigin {
        path: path.into(),
        label: label.into(),
    });
}

pub fn clear_origin(s: &mut State) {
    s.library.origin = None;
}

/// Record the Library's current filter state so Back from a destination restores it.
pub fn remember_library_return(tokens: &[FilterToken], free_text: &str, sort: LibrarySort) {
    let q = format_filter_query(tokens, free_text);
    let sort_opt = match sort {
        LibrarySort::UpdatedDesc => None,
        other => Some(other),
    };
    let mut guard = match RETURN_MEMORY.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let mem = guard.get_or_insert_with(ReturnMemory::default);
    mem.search = LibraryReturnSearch {
        q: if q.is_empty() { None } else { Some(q) },
        sort: sort_opt,
        item_type: None,
    };
}

/// Record the moment the Library opened an item (`markLibraryOpened` in `origin.ts`).
pub fn mark_library_opened() {
    let mut guard = match RETURN_MEMORY.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let mem = guard.get_or_insert_with(ReturnMemory::default);
    mem.opened_at_ms = if rune::is_headless() { 1 } else { now_ms() };
}

/// True when the Library opened an item within [`FRESH_MS`] (`libraryReturnFresh` in `origin.ts`).
pub fn library_return_fresh() -> bool {
    let guard = match RETURN_MEMORY.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let Some(mem) = guard.as_ref() else {
        return false;
    };
    if mem.opened_at_ms == 0 {
        return false;
    }
    if rune::is_headless() {
        return true;
    }
    now_ms().saturating_sub(mem.opened_at_ms) <= FRESH_MS
}

/// Return the remembered [`LibraryReturnSearch`] (`libraryReturnSearch` in `origin.ts`).
pub fn library_return_search() -> LibraryReturnSearch {
    let guard = match RETURN_MEMORY.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    guard
        .as_ref()
        .map(|m| m.search.clone())
        .unwrap_or_default()
}

/// Format a [`LibraryReturnSearch`] into a `/library?...` route path.
pub fn format_library_return_path(search: &LibraryReturnSearch) -> String {
    let mut params = Vec::new();
    if let Some(q) = search.q.as_deref().filter(|v| !v.is_empty()) {
        params.push(format!("q={}", percent_encode_query(q)));
    }
    if let Some(sort) = search.sort {
        let s = match sort {
            LibrarySort::UpdatedDesc => None,
            LibrarySort::UpdatedAsc => Some("oldest"),
            LibrarySort::TitleAsc => Some("name"),
            LibrarySort::TitleDesc => Some("name_desc"),
        };
        if let Some(val) = s {
            params.push(format!("sort={val}"));
        }
    }
    if let Some(ty) = search.item_type.as_deref().filter(|v| !v.is_empty()) {
        params.push(format!("type={}", percent_encode_query(ty)));
    }
    if params.is_empty() {
        "/library".to_string()
    } else {
        format!("/library?{}", params.join("&"))
    }
}

/// Build the return URL for Back from a page: remembered Library filter when opened from Library
/// (or fresh), else `/library?type=artifact` (`libraryBackTarget` in `origin.ts`).
pub fn library_back_target(from_library: bool) -> String {
    if from_library {
        format_library_return_path(&library_return_search())
    } else {
        ARTIFACTS_LIBRARY_PATH.to_string()
    }
}

/// Reset the remembered Library return filter (test seam, `resetLibraryReturn` in `origin.ts`).
pub fn reset_library_return() {
    let mut guard = match RETURN_MEMORY.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    *guard = None;
}

/// True when `raw_path` carries `?from=library` (or `&from=library`).
pub fn has_library_origin_param(raw_path: &str) -> bool {
    let before_hash = raw_path.split('#').next().unwrap_or(raw_path);
    let Some((_, qs)) = before_hash.split_once('?') else {
        return false;
    };
    qs.split('&').any(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        k == "from" && v == LIBRARY_ORIGIN
    })
}

/// Stamp `from=library` onto a destination route path, preserving existing query params & `#hash`.
pub fn with_library_origin_path(raw_path: &str) -> String {
    if has_library_origin_param(raw_path) {
        return raw_path.to_string();
    }
    let (base, hash) = match raw_path.split_once('#') {
        Some((l, r)) => (l, Some(r)),
        None => (raw_path, None),
    };
    let stamped = if base.contains('?') {
        format!("{base}&from={LIBRARY_ORIGIN}")
    } else {
        format!("{base}?from={LIBRARY_ORIGIN}")
    };
    match hash {
        Some(h) => format!("{stamped}#{h}"),
        None => stamped,
    }
}

fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            other => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.push('%');
                out.push(HEX[(other >> 4) as usize] as char);
                out.push(HEX[(other & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// Resolve the section breadcrumb `(label, icon)` for a Library sub-route, matching `GROUPS.library`
/// in `crates/desktop/ui/src/lib/nav.ts`.
fn library_section_meta(pathname: &str, t: &Tok) -> Option<(&'static str, El)> {
    let clean = pathname.split(['?', '#']).next().unwrap_or(pathname);
    let matches_prefix = |prefix: &str| clean == prefix || clean.starts_with(&format!("{prefix}/"));

    if matches_prefix("/artifacts") {
        Some(("Artifacts", icons::folder_open(16.0, t.fg_tertiary)))
    } else if matches_prefix("/archives") {
        Some(("Web Archives", icons::globe(16.0, t.fg_tertiary)))
    } else if matches_prefix("/knowledge") {
        Some(("Knowledge", icons::book_open(16.0, t.fg_tertiary)))
    } else if matches_prefix("/skills") {
        Some(("Skills", icons::sparkles(16.0, t.fg_tertiary)))
    } else if matches_prefix("/notes") || matches_prefix("/docs") || matches_prefix("/boards") {
        Some(("Notes", icons::sticky_note(16.0, t.fg_tertiary)))
    } else if matches_prefix("/whiteboards") || matches_prefix("/whiteboard") {
        Some(("Boards", icons::presentation(16.0, t.fg_tertiary)))
    } else if matches_prefix("/decks") || matches_prefix("/frontpage") {
        Some(("Decks", icons::layers(16.0, t.fg_tertiary)))
    } else if matches_prefix("/terminals")
        || matches_prefix("/terminal")
        || matches_prefix("/terminal-history")
    {
        Some(("Terminals", icons::terminal(16.0, t.fg_tertiary)))
    } else if matches_prefix("/notebooks") || matches_prefix("/ask") {
        Some(("Notebooks", icons::notebook(16.0, t.fg_tertiary)))
    } else if matches_prefix("/meetings") || matches_prefix("/briefs") {
        Some(("Meetings", icons::mic(16.0, t.fg_tertiary)))
    } else if matches_prefix("/tools") {
        Some(("Tools", icons::wrench(16.0, t.fg_tertiary)))
    } else if matches_prefix("/sources") {
        Some(("Sources", icons::file_text(16.0, t.fg_tertiary)))
    } else {
        None
    }
}

/// Resolve the active pathname for the current host (`Route::View` or `TileKind::View`).
fn active_host_path<'a>(s: &'a State, host: &ViewHost) -> &'a str {
    match host {
        ViewHost::FullWindow => match &s.route {
            Route::View(path) => path.as_str(),
            _ => "",
        },
        ViewHost::Tile { tile_id, .. } => s
            .panes
            .tiles
            .get(tile_id)
            .and_then(|tile| {
                tile.props
                    .get("path")
                    .and_then(|v| v.as_str())
                    .filter(|p| !p.is_empty())
                    .or(Some(tile.key.as_str()))
            })
            .unwrap_or(""),
    }
}

/// Render the compact `"← Library"` (or custom origin label) header band when a viewer was opened
/// from `/library` (or carries an active `LibraryOrigin`), matching `LibraryBackBand` in
/// `crates/desktop/ui/src/components/nav/SectionBand.tsx`.
pub fn origin_back_band(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> Option<El> {
    let origin = s.library.origin.as_ref()?;
    let pathname = active_host_path(s, host);
    Some(render_back_band(
        s,
        cx,
        host,
        pathname,
        &origin.label,
        &origin.path,
        true,
    ))
}

/// Unconditional Library sub-page back band (`SectionBand group="library"` / `LibraryBackBand`),
/// restoring the saved filter when `restore` is true or `library_return_fresh()` holds.
pub fn library_back_band(
    s: &State,
    cx: &mut Cx<State>,
    host: &ViewHost,
    pathname: &str,
    restore: bool,
) -> El {
    let should_restore = restore || library_return_fresh();
    let target = if should_restore {
        format_library_return_path(&library_return_search())
    } else {
        "/library".to_string()
    };
    render_back_band(s, cx, host, pathname, "Library", &target, should_restore)
}

fn render_back_band(
    s: &State,
    cx: &mut Cx<State>,
    host: &ViewHost,
    pathname: &str,
    back_label: &str,
    return_path: &str,
    clear_on_back: bool,
) -> El {
    let t = tok(cx);
    let inside_tile = matches!(host, ViewHost::Tile { .. });
    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;

    let height = if inside_tile { 40.0 } else { 52.0 };
    let leading_pad = if inside_tile {
        12.0
    } else {
        let corner = corner_pad_left(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
            s.new_chat.is_popout,
            false,
        );
        cx.chrome_insets().leading.max(corner)
    };
    let trailing_pad = if inside_tile {
        12.0
    } else {
        cx.chrome_insets().trailing.max(12.0)
    };

    let show_sidebar_lead = !inside_tile
        && !s.new_chat.is_popout
        && header_toggle(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
        );

    let display_label = if back_label.trim().is_empty() {
        "Library"
    } else {
        back_label.trim()
    };

    let key_prefix = match host {
        ViewHost::FullWindow => "library/origin-back/window".to_string(),
        ViewHost::Tile { tile_id, .. } => format!("library/origin-back/tile/{tile_id}"),
    };

    let host_owned = host.clone();
    let target_owned = return_path.to_string();

    let back_button = row()
        .key(format!("{key_prefix}/btn"))
        .role("button")
        .label(format!("Back to {display_label}"))
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .h(32.0)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.layer_2)
        .press_fill(t.layer_3)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if clear_on_back {
                s.library.origin = None;
            } else if target_owned == "/library" {
                s.library.ui.tokens.clear();
                s.library.ui.free_text.clear();
                s.library.ui.sort = LibrarySort::UpdatedDesc;
            }
            match &host_owned {
                ViewHost::FullWindow => {
                    navigate_in_host(s, &host_owned, &target_owned, tx);
                }
                ViewHost::Tile { tile_id, .. } => {
                    if tile_can_go_back(s, tile_id) {
                        tile_go_back(s, tile_id, tx);
                    } else {
                        navigate_in_host(s, &host_owned, &target_owned, tx);
                    }
                }
            }
        })
        .child(icons::arrow_left(14.0, t.fg_secondary).group_color(t.foreground))
        .child(
            text(display_label)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary)
                .group_color(t.foreground),
        );

    let mut header = row()
        .key(format!("{key_prefix}/band"))
        .w_full()
        .h(height)
        .pl(leading_pad)
        .pr(trailing_pad)
        .gap(8.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if show_sidebar_lead {
        let lead = row()
            .key(format!("{key_prefix}/sidebar-lead"))
            .items_center()
            .child(search_trigger(s, cx))
            .child(sidebar_toggle(s, cx));
        header = header.child(lead);
    }

    header = header.child(back_button);

    if let Some((section_label, section_icon)) = library_section_meta(pathname, t) {
        header = header
            .child(
                text("/")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            )
            .child(
                row()
                    .key(format!("{key_prefix}/crumb"))
                    .min_w(0.0)
                    .gap(6.0)
                    .items_center()
                    .child(section_icon)
                    .child(
                        text(section_label)
                            .font(text_sm(weight::SEMIBOLD))
                            .color(t.foreground)
                            .truncate(),
                    ),
            );
    }

    // Only the empty trailing spacer carries `.window_drag()` (never the whole header row).
    let mut drag_spacer = el()
        .key(format!("{key_prefix}/drag-spacer"))
        .grow(1.0)
        .min_w(0.0)
        .h_full();
    if !inside_tile && !s.new_chat.is_popout {
        drag_spacer = drag_spacer.window_drag();
    }
    header.child(drag_spacer)
}

/// Redirect `/settings/<moved>` tabs (`skills`, `secrets`, `environments`) to their Library/Vault paths
/// (`movedTab` in `crates/desktop/ui/src/components/library/moved.ts`).
pub fn moved_tab(tab: &str) -> Option<&'static str> {
    match tab {
        "skills" => Some("/skills"),
        "secrets" => Some("/secrets"),
        "environments" => Some("/vault/environments"),
        _ => None,
    }
}

/// Split an MCP tool name after every underscore run so long names wrap cleanly at underscores
/// (`argocd_prod_dr__get_application_resource_tree` → `["argocd_", "prod_", "dr__", "get_", ...]`).
/// Ports `segments` in `crates/desktop/ui/src/components/library/names.ts`.
pub fn mcp_name_segments(name: &str) -> Vec<&str> {
    let bytes = name.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;

    for i in 0..bytes.len() {
        if bytes[i] == b'_' && i + 1 < bytes.len() && bytes[i + 1] != b'_' {
            out.push(&name[start..=i]);
            start = i + 1;
        }
    }
    out.push(&name[start..]);
    out
}
