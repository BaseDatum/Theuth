//! Port of `crates/desktop/ui/src/components/tiles/registry.tsx`:
//! maps every [`TileKind`] to its Lucide tab icon (`crate::icons::*`), default title, and
//! body renderer in `kinds::*` (with explicit routing for `TileKind::Deck` and `TileKind::Settings`).

use rune::{Color, Cx, El, col, text};

use crate::app::State;
use crate::icons;
use crate::panes::tiles::kinds;
use crate::panes::tiles::tile_context::TileContext;
use crate::panes::tiles::tile_frame;
use crate::panes::{TileId, TileKind, TileRecord};
use crate::theme::{text_sm, tok, weight};

/// SVG body string for the Trellis tab icon of each [`TileKind`].
pub fn tile_icon_svg(kind: TileKind) -> &'static str {
    match kind {
        TileKind::Archive => icons::raw::ARCHIVE.body,
        TileKind::Artifact => icons::raw::SPARKLES.body,
        TileKind::Browser => icons::raw::GLOBE.body,
        TileKind::Codemap => icons::raw::MAP.body,
        TileKind::Context => icons::raw::LAYERS.body,
        TileKind::Diagram => icons::raw::WORKFLOW.body,
        TileKind::Diff => icons::raw::FILE_DIFF.body,
        TileKind::File => icons::raw::FILE_TEXT.body,
        TileKind::Jobs => icons::raw::LIST_CHECKS.body,
        TileKind::Media => icons::raw::IMAGE.body,
        TileKind::Memory => icons::raw::BRAIN.body,
        TileKind::NewTask => icons::raw::PLUS.body,
        TileKind::Note => icons::raw::NOTEBOOK_TEXT.body,
        TileKind::Plugin => icons::raw::PUZZLE.body,
        TileKind::Prompt => icons::raw::SCROLL_TEXT.body,
        TileKind::Skill => icons::raw::BOOK_OPEN.body,
        TileKind::TasksGraph => icons::raw::NETWORK.body,
        TileKind::Terminals => icons::raw::TERMINAL.body,
        TileKind::View => icons::raw::PANELS_TOP_LEFT.body,
        TileKind::Vm => icons::raw::MONITOR.body,
        TileKind::Whiteboard => icons::raw::LAYOUT_DASHBOARD.body,
        TileKind::Window => icons::raw::APP_WINDOW.body,
        TileKind::Deck => icons::raw::PRESENTATION.body,
        TileKind::Settings => icons::raw::SETTINGS_2.body,
    }
}

/// Render the Rune `El` Lucide icon for a [`TileKind`].
pub fn tile_icon(kind: TileKind, size: f32, color: Color) -> El {
    match kind {
        TileKind::Archive => icons::archive(size, color),
        TileKind::Artifact => icons::sparkles(size, color),
        TileKind::Browser => icons::globe(size, color),
        TileKind::Codemap => icons::map(size, color),
        TileKind::Context => icons::layers(size, color),
        TileKind::Diagram => icons::workflow(size, color),
        TileKind::Diff => icons::file_diff(size, color),
        TileKind::File => icons::file_text(size, color),
        TileKind::Jobs => icons::list_checks(size, color),
        TileKind::Media => icons::image(size, color),
        TileKind::Memory => icons::brain(size, color),
        TileKind::NewTask => icons::plus(size, color),
        TileKind::Note => icons::notebook_text(size, color),
        TileKind::Plugin => icons::puzzle(size, color),
        TileKind::Prompt => icons::scroll_text(size, color),
        TileKind::Skill => icons::book_open(size, color),
        TileKind::TasksGraph => icons::network(size, color),
        TileKind::Terminals => icons::terminal(size, color),
        TileKind::View => icons::panels_top_left(size, color),
        TileKind::Vm => icons::monitor(size, color),
        TileKind::Whiteboard => icons::layout_dashboard(size, color),
        TileKind::Window => icons::app_window(size, color),
        TileKind::Deck => icons::presentation(size, color),
        TileKind::Settings => icons::settings_2(size, color),
    }
}

/// Human-readable default label for each [`TileKind`].
pub fn default_kind_title(kind: TileKind) -> &'static str {
    match kind {
        TileKind::Archive => "Web archive",
        TileKind::Artifact => "Artifact",
        TileKind::Browser => "Browser",
        TileKind::Codemap => "Code Map",
        TileKind::Context => "Context",
        TileKind::Diagram => "Diagram",
        TileKind::Diff => "Diff",
        TileKind::File => "File",
        TileKind::Jobs => "Jobs",
        TileKind::Media => "Media",
        TileKind::Memory => "Memory",
        TileKind::NewTask => "New task",
        TileKind::Note => "Note",
        TileKind::Plugin => "Plugin",
        TileKind::Prompt => "Prompt",
        TileKind::Skill => "Skill",
        TileKind::TasksGraph => "Tasks Graph",
        TileKind::Terminals => "Terminals",
        TileKind::View => "View",
        TileKind::Vm => "Virtual Machine",
        TileKind::Whiteboard => "Whiteboard",
        TileKind::Window => "Window",
        TileKind::Deck => "Deck",
        TileKind::Settings => "Settings",
    }
}

/// Resolve the display title for a `TileRecord`.
pub fn tile_title(_s: &State, tile: &TileRecord) -> String {
    let trimmed = tile.title.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if tile.kind == TileKind::View
        && let Some(path) = tile.props.get("path").and_then(|v| v.as_str())
    {
        return crate::panes::tiles::open::view_title(path);
    }
    default_kind_title(tile.kind).to_string()
}

/// Dispatch a `TileRecord` + `TileContext` to its concrete kind renderer (all 24 kinds).
pub fn render_tile(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    ctx: &TileContext,
) -> El {
    match tile.kind {
        // 10 real Surface 3 tile bodies
        TileKind::Archive => kinds::archive::view(s, cx, tile, ctx),
        TileKind::Artifact => kinds::artifact::view(s, cx, tile, ctx),
        TileKind::Context => kinds::context::view(s, cx, tile, ctx),
        TileKind::Diagram => kinds::diagram::view(s, cx, tile, ctx),
        TileKind::Diff => kinds::diff::view(s, cx, tile, ctx),
        TileKind::File => kinds::file::view(s, cx, tile, ctx),
        TileKind::Jobs => kinds::jobs::view(s, cx, tile, ctx),
        TileKind::Media => kinds::media::view(s, cx, tile, ctx),
        TileKind::Memory => kinds::memory::view(s, cx, tile, ctx),
        TileKind::Prompt => kinds::prompt::view(s, cx, tile, ctx),

        // 12 dedicated placeholder tile kinds
        TileKind::Browser => kinds::browser::view(s, cx, tile, ctx),
        TileKind::Codemap => kinds::codemap::view(s, cx, tile, ctx),
        TileKind::NewTask => kinds::new_task::view(s, cx, tile, ctx),
        TileKind::Note => kinds::note::view(s, cx, tile, ctx),
        TileKind::Plugin => kinds::plugin::view(s, cx, tile, ctx),
        TileKind::Skill => kinds::skill::view(s, cx, tile, ctx),
        TileKind::TasksGraph => kinds::tasks_graph::view(s, cx, tile, ctx),
        TileKind::Terminals => kinds::terminals::view(s, cx, tile, ctx),
        TileKind::View => kinds::view::view(s, cx, tile, ctx),
        TileKind::Vm => kinds::vm::view(s, cx, tile, ctx),
        TileKind::Whiteboard => kinds::whiteboard::view(s, cx, tile, ctx),
        TileKind::Window => kinds::window::view(s, cx, tile, ctx),

        // 2 additional routed placeholder kinds (Deck & Settings)
        TileKind::Deck => render_deck_placeholder(s, cx, tile, ctx),
        TileKind::Settings => render_settings_placeholder(s, cx, tile, ctx),
    }
}

/// Render a tile hosted inside a main-window Trellis pane leaf (`TileLeaf`).
pub fn view_tile_leaf(
    s: &State,
    cx: &mut Cx<State>,
    tile_id: &TileId,
    is_first_panel: bool,
    visible: bool,
) -> El {
    let Some(tile) = s.panes.tiles.get(tile_id) else {
        return view_closed_tile(cx, tile_id);
    };
    let ctx = TileContext::for_tile(
        tile.id.clone(),
        tile.host_session.clone(),
        is_first_panel,
        visible,
    );
    render_tile(s, cx, tile, &ctx)
}

/// Render a tile popped out into its own secondary native window (`alone = true`).
pub fn view_popped_tile(s: &State, cx: &mut Cx<State>, tile_id: &TileId) -> El {
    let Some(tile) = s.panes.tiles.get(tile_id) else {
        return view_closed_tile(cx, tile_id);
    };
    let ctx = TileContext::for_popout(tile.id.clone(), tile.host_session.clone());
    render_tile(s, cx, tile, &ctx)
}

fn view_closed_tile(cx: &mut Cx<State>, tile_id: &str) -> El {
    let t = tok(cx);
    col()
        .key(format!("tile/{tile_id}/closed"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .center()
        .padding(24.0)
        .fill(t.background)
        .child(
            text("This tile is closed.")
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        )
}

fn render_deck_placeholder(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    ctx: &TileContext,
) -> El {
    let target = tile
        .props
        .get("deckId")
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .unwrap_or(&tile.key);
    let summary = if target.is_empty() {
        "kind: deck".to_string()
    } else {
        format!("kind: deck · {target}")
    };
    let body = tile_frame::view_placeholder_body(s, cx, "Deck", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}

fn render_settings_placeholder(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    ctx: &TileContext,
) -> El {
    let target = tile
        .props
        .get("section")
        .or_else(|| tile.props.get("path"))
        .and_then(|v| v.as_str())
        .unwrap_or("/settings");
    let summary = format!("kind: settings · {target}");
    let body = tile_frame::view_placeholder_body(s, cx, "Settings", &summary);
    tile_frame::view(s, cx, tile, ctx.is_first_panel, ctx.tiled, Vec::new(), body)
}
