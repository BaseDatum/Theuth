//! Port of `crates/desktop/ui/src/components/chat/pane-leaf.tsx`:
//! dispatches every Trellis view leaf to `WebFrame`, `TileLeaf`, `NewChatPane` (`crate::new_chat`),
//! or the Session View (`crate::session::view_live_session`).
//!
//! Notice the one-way dependency: `pane_leaf` calls `crate::session::view_live_session` passing
//! plain session parameters (`session_id`, `pane_leaf`, `first`, `read_only`), so `crate::session`
//! NEVER imports `trellis`.
//! Owned by lane `panes-adapter-core`.

use rune::{Cx, El, Icon, Tx, col, el};
use trellis::{TabbarMode, ViewAllow, ViewRenderCtx, ViewRules, ViewTypeDefinition, WorkspaceOptions};

use crate::app::State;
use crate::icons;
use crate::panes::{
    CHAT_TYPE, DRAFT_TYPE, TileKind, WEB_TYPE, lib_panes, lib_tile_arrival, lib_tiles,
};
use crate::theme::tok;

/// Default human-readable fallback title for each of the 24 [`TileKind`] variants.
fn tile_kind_default_title(kind: TileKind) -> &'static str {
    match kind {
        TileKind::Artifact => "Artifact",
        TileKind::Diff => "Diff",
        TileKind::File => "File",
        TileKind::Media => "Media",
        TileKind::Diagram => "Diagram",
        TileKind::Context => "Context",
        TileKind::Jobs => "Jobs",
        TileKind::View => "View",
        TileKind::Note => "Note",
        TileKind::Whiteboard => "Whiteboard",
        TileKind::Terminals => "Terminals",
        TileKind::Browser => "Browser",
        TileKind::Vm => "VM",
        TileKind::Codemap => "Code Map",
        TileKind::TasksGraph => "Task Graph",
        TileKind::Archive => "Archive",
        TileKind::Memory => "Memory",
        TileKind::Plugin => "Plugin",
        TileKind::Prompt => "Prompt",
        TileKind::Skill => "Skill",
        TileKind::Window => "Window",
        TileKind::NewTask => "New Task",
        TileKind::Deck => "Deck",
        TileKind::Settings => "Settings",
    }
}

/// Static Lucide [`Icon`] for a [`TileKind`] rendered in Trellis tab headers.
pub fn tile_kind_icon(kind: TileKind) -> &'static Icon {
    match kind {
        TileKind::Artifact => &icons::raw::BOX,
        TileKind::Diff => &icons::raw::FILE_DIFF,
        TileKind::File => &icons::raw::FILE_CODE,
        TileKind::Media => &icons::raw::FILM,
        TileKind::Diagram => &icons::raw::WORKFLOW,
        TileKind::Context => &icons::raw::BOOK_OPEN,
        TileKind::Jobs => &icons::raw::PLAY,
        TileKind::View => &icons::raw::PANELS_TOP_LEFT,
        TileKind::Note => &icons::raw::NOTEBOOK_TEXT,
        TileKind::Whiteboard => &icons::raw::PRESENTATION,
        TileKind::Terminals => &icons::raw::SQUARE_TERMINAL,
        TileKind::Browser => &icons::raw::GLOBE,
        TileKind::Vm => &icons::raw::CPU,
        TileKind::Codemap => &icons::raw::CODE_XML,
        TileKind::TasksGraph => &icons::raw::WORKFLOW,
        TileKind::Archive => &icons::raw::ARCHIVE,
        TileKind::Memory => &icons::raw::BRAIN,
        TileKind::Plugin => &icons::raw::PUZZLE,
        TileKind::Prompt => &icons::raw::SPARKLES,
        TileKind::Skill => &icons::raw::BOOK_OPEN,
        TileKind::Window => &icons::raw::APP_WINDOW,
        TileKind::NewTask => &icons::raw::CLIPBOARD_LIST,
        TileKind::Deck => &icons::raw::LAYOUT_DASHBOARD,
        TileKind::Settings => &icons::raw::SETTINGS,
    }
}

/// Standard view rules shared by all theuth docked panes: docked stage/side allowed, floating
/// disabled (`floating: false`), auto tabbar (shown on multi-tab panels), and closable.
fn theuth_view_rules() -> ViewRules {
    ViewRules {
        placement: None,
        allow: ViewAllow {
            stage: true,
            side: true,
            floating: false,
        },
        singleton: false,
        closable: true,
        min_size: None,
        scaling: trellis::ViewScaling::Interactive,
        tabbar: TabbarMode::Auto,
    }
}

/// Register `"chat"`, `"draft"`, `"web"`, all 24 `"tile:<kind>"` view types, plus kebab-case
/// aliases (`tile:tasks-graph`, `tile:new-task`, `tile:job-terminal`, `tile:job-log`) so
/// `MissingTypePolicy::Drop` never strips valid persisted tiles.
pub fn register_theuth_view_types(opts: &mut WorkspaceOptions) {
    let rules = theuth_view_rules();

    opts.types.insert(
        CHAT_TYPE.to_owned(),
        ViewTypeDefinition::new(CHAT_TYPE)
            .with_title("Chat")
            .with_rules(rules.clone()),
    );
    opts.types.insert(
        DRAFT_TYPE.to_owned(),
        ViewTypeDefinition::new(DRAFT_TYPE)
            .with_title("New chat")
            .with_rules(rules.clone()),
    );
    opts.types.insert(
        WEB_TYPE.to_owned(),
        ViewTypeDefinition::new(WEB_TYPE)
            .with_title("Web")
            .with_rules(rules.clone()),
    );

    for kind in lib_tiles::ALL_TILE_KINDS {
        let trellis_ty = kind.trellis_type();
        opts.types.insert(
            trellis_ty.clone(),
            ViewTypeDefinition::new(trellis_ty)
                .with_title(tile_kind_default_title(kind))
                .with_rules(rules.clone()),
        );
    }

    // Kebab-case aliases referenced by persisted layouts and tile/group tests.
    for (alias, title) in [
        ("tile:tasks-graph", "Task Graph"),
        ("tile:new-task", "New Task"),
        ("tile:job-terminal", "Terminal"),
        ("tile:job-log", "Job Log"),
    ] {
        opts.types.insert(
            alias.to_owned(),
            ViewTypeDefinition::new(alias)
                .with_title(title)
                .with_rules(rules.clone()),
        );
    }
}

/// Render the body of a single Trellis view leaf, dispatching cleanly to:
/// - `web:<id>` -> [`crate::panes::web_frame::view`]
/// - `tile:<id>` -> [`crate::panes::tiles::registry::view_tile_leaf`]
/// - `draft:<id>` -> [`crate::new_chat::new_chat_pane`]
/// - chat session -> [`crate::session::view_live_session`] (one-way plain args only)
pub fn render_pane_leaf(s: &State, cx: &mut Cx<State>, ctx: &ViewRenderCtx) -> El {
    let leaf_id = ctx.view_id.clone();
    let is_first = ctx.is_first_panel;

    let body = if let Some(wid) = lib_panes::web_id(&ctx.view_id) {
        crate::panes::web_frame::view(s, cx, wid, is_first)
    } else if let Some(tid) = lib_panes::tile_of(&ctx.view_id) {
        let tile_id = tid.to_owned();
        let tile_el =
            crate::panes::tiles::registry::view_tile_leaf(s, cx, &tile_id, is_first, ctx.visible);
        let now_ms = crate::composer_meta::money::now_ms() as f64;
        if let Some(progress) = lib_tile_arrival::arrival_progress(s, &tile_id, now_ms) {
            let t = tok(cx);
            let alpha = ((1.0 - progress).clamp(0.0, 1.0) * 0.75).max(0.0);
            col()
                .key(format!("panes/arrival/{tile_id}"))
                .w_full()
                .h_full()
                .min_w(0.0)
                .min_h(0.0)
                .border(2.0, t.fg_accent.alpha(alpha))
                .child(tile_el)
        } else {
            tile_el
        }
    } else if lib_panes::is_draft(&ctx.view_id) || ctx.view_type == DRAFT_TYPE {
        crate::new_chat::new_chat_pane(s, cx)
    } else {
        // One-way boundary into `crate::session`: strictly plain data, never Trellis types.
        crate::session::view_live_session(s, cx, &ctx.view_id, &ctx.view_id, is_first, false)
    };

    let press_leaf = leaf_id.clone();
    col()
        .key(format!("panes/leaf/{leaf_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            lib_panes::picked(s, &press_leaf, tx);
        })
        .child(body)
}

/// Render the 14×14 Lucide tab icon shown beside a view's title in Trellis's tab strip.
pub fn render_tab_icon(s: &State, cx: &mut Cx<State>, ctx: &ViewRenderCtx) -> Option<El> {
    let t = tok(cx);
    let color = if ctx.selected {
        t.fg_primary
    } else {
        t.fg_secondary
    };

    let glyph: &'static Icon = if lib_panes::is_web(&ctx.view_id) || ctx.view_type == WEB_TYPE {
        &icons::raw::GLOBE
    } else if lib_panes::is_draft(&ctx.view_id) || ctx.view_type == DRAFT_TYPE {
        &icons::raw::SQUARE_PEN
    } else if let Some(kind_raw) = ctx.view_type.strip_prefix("tile:") {
        let kind = lib_tiles::parse_tile_kind(kind_raw)
            .or_else(|| {
                lib_panes::tile_of(&ctx.view_id)
                    .and_then(|tid| s.panes.tiles.get(tid))
                    .map(|rec| rec.kind)
            })
            .unwrap_or(TileKind::View);
        tile_kind_icon(kind)
    } else {
        &icons::raw::MESSAGE_SQUARE
    };

    Some(
        el().key(format!("panes/tab-icon/{}", ctx.view_id))
            .shrink_by(0.0)
            .center()
            .child(icons::render(glyph, 14.0, color)),
    )
}
