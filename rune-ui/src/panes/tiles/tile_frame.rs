//! Port of `crates/desktop/ui/src/components/tiles/TileFrame.tsx`:
//! shared 52 px header chrome (optional macOS corner pad, `SidebarToggle` when `first && !alone`,
//! optional `Back` button, title + optional subtitle/meta, kind-specific `controls`/`actions`,
//! `PopoutButton` when `!alone`, `Close ×` when `!alone`) over a 1 px hairline and full-bleed
//! flex body, plus the clean themed placeholder body for unported surfaces.

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::{State, TITLEBAR_HEIGHT};
use crate::icons;
use crate::new_chat::header::{MOBILE_BREAKPOINT, corner_pad_left, header_toggle};
use crate::new_chat::sidebar_toggle::sidebar_toggle_icon;
use crate::panes::lib_panes::{self, tile_leaf};
use crate::panes::lib_popout;
use crate::panes::lib_tiles;
use crate::panes::popout_button;
use crate::panes::{PopoutTarget, TileRecord};
use crate::theme::{radius, text_base, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::tooltip;

/// Optional overrides when constructing a `TileFrame`.
pub struct TileFrameOptions {
    pub title_override: Option<String>,
    pub subtitle_override: Option<String>,
    pub on_back: Option<fn(&mut State, &mut Tx)>,
    pub hide_popout: bool,
}

impl Default for TileFrameOptions {
    fn default() -> Self {
        Self {
            title_override: None,
            subtitle_override: None,
            on_back: None,
            hide_popout: false,
        }
    }
}

/// Standard `TileFrame` chrome wrapping any tile body (`TileFrame.tsx`).
///
/// - `tiled == true`: rendered inside the main Trellis workspace (`!alone`) -> shows
///   `SidebarToggle` (when `is_first_panel && header_toggle`), `PopoutButton`, and `Close ×`.
/// - `tiled == false`: rendered alone in a secondary pop-out window (`alone`) -> hides
///   redundant `SidebarToggle`, `PopoutButton`, and `Close ×` chrome.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    is_first_panel: bool,
    tiled: bool,
    actions: Vec<El>,
    body: El,
) -> El {
    view_with_options(
        s,
        cx,
        tile,
        is_first_panel,
        tiled,
        actions,
        body,
        TileFrameOptions::default(),
    )
}

/// `TileFrame` with explicit title/subtitle overrides or a `Back` button handler.
#[allow(clippy::too_many_arguments)]
pub fn view_with_options(
    s: &State,
    cx: &mut Cx<State>,
    tile: &TileRecord,
    is_first_panel: bool,
    tiled: bool,
    actions: Vec<El>,
    body: El,
    opts: TileFrameOptions,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let alone = !tiled || lib_popout::is_popout_window(cx);
    let is_mobile = cx.window_width() < MOBILE_BREAKPOINT;
    let show_sidebar_toggle = is_first_panel
        && !alone
        && header_toggle(s.new_chat.sidebar_open, is_mobile, s.new_chat.sidebar_rail);

    // Reserve macOS traffic-light clearance on the top-left panel or in a pop-out window.
    let pad_left = if alone {
        #[cfg(target_os = "macos")]
        {
            cx.chrome_insets().leading.max(80.0)
        }
        #[cfg(not(target_os = "macos"))]
        {
            cx.chrome_insets().leading.max(12.0)
        }
    } else if is_first_panel {
        let base = corner_pad_left(
            s.new_chat.sidebar_open,
            is_mobile,
            s.new_chat.sidebar_rail,
            false,
            true,
        );
        cx.chrome_insets().leading.max(base)
    } else {
        12.0
    };

    let title_str = opts
        .title_override
        .unwrap_or_else(|| crate::panes::tiles::registry::tile_title(s, tile));
    let subtitle_str = opts
        .subtitle_override
        .or_else(|| tile.subtitle.clone())
        .filter(|sub| !sub.trim().is_empty());

    let tile_id = tile.id.clone();

    let mut header = row()
        .key(format!("tile/{tile_id}/header"))
        .w_full()
        .h(TITLEBAR_HEIGHT)
        .shrink_by(0.0)
        .pl(pad_left)
        .pr(8.0)
        .gap(4.0)
        .items_center()
        .fill(t.background);

    if show_sidebar_toggle {
        let toggle_btn = el()
            .key(format!("tile/{tile_id}/sidebar-toggle"))
            .role("button")
            .label("Open sidebar")
            .help("Expand sidebar")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .size(32.0, 32.0)
            .shrink_by(0.0)
            .center()
            .radius(t.radius)
            .fill(Color::TRANSPARENT)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(|s: &mut State, tx: &mut Tx| {
                crate::sidebar::toggle(s, tx);
            })
            .child(sidebar_toggle_icon(true, 18.0, t.fg_secondary).group_color(t.foreground));
        header = header.child(tooltip(toggle_btn, "Open sidebar"));
    }

    if let Some(on_back) = opts.on_back {
        let back_btn = el()
            .key(format!("tile/{tile_id}/back"))
            .role("button")
            .label("Back")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .size(32.0, 32.0)
            .shrink_by(0.0)
            .center()
            .radius(t.radius)
            .fill(Color::TRANSPARENT)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(on_back)
            .child(icons::arrow_left(16.0, t.fg_secondary).group_color(t.foreground));
        header = header.child(tooltip(back_btn, "Back"));
    }

    // Window drag region covers only the title/subtitle area, never interactive header buttons.
    let mut title_block = row()
        .key(format!("tile/{tile_id}/title-drag"))
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .px(4.0)
        .gap(8.0)
        .items_center()
        .window_drag();

    if let Some(sub) = subtitle_str {
        title_block = title_block
            .child(
                text(title_str)
                    .font(text_sm(weight::MEDIUM))
                    .color(t.foreground)
                    .truncate()
                    .min_w(0.0),
            )
            .child(
                text(sub)
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
    } else {
        title_block = title_block.child(
            text(title_str)
                .font(text_sm(weight::MEDIUM))
                .color(t.foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    }

    header = header.child(title_block);

    let mut trailing = row()
        .key(format!("tile/{tile_id}/actions"))
        .shrink_by(0.0)
        .items_center()
        .gap(4.0);

    for action in actions {
        trailing = trailing.child(action);
    }

    if !alone && !opts.hide_popout && lib_popout::can_popout() {
        trailing = trailing.child(popout_button::view_with_close(
            s,
            cx,
            format!("tile/{tile_id}/popout"),
            PopoutTarget::Tile(tile_id.clone()),
            Some(tile_leaf(&tile_id)),
        ));
    }

    if !alone {
        let close_id = tile_id.clone();
        let close_btn = el()
            .key(format!("tile/{tile_id}/close"))
            .role("button")
            .label("Close")
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .size(32.0, 32.0)
            .shrink_by(0.0)
            .center()
            .radius(t.radius)
            .fill(Color::TRANSPARENT)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                let leaf = tile_leaf(&close_id);
                lib_panes::close_leaves(s, &[leaf], true, false);
                lib_tiles::close_tile(s, &close_id);
            })
            .child(icons::x(16.0, t.fg_secondary).group_color(t.foreground));
        trailing = trailing.child(tooltip(close_btn, "Close"));
    }

    header = header.child(trailing);

    col()
        .key(format!("tile/{tile_id}/frame"))
        .w_full()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .fill(t.background)
        .child(header)
        .child(
            col()
                .key(format!("tile/{tile_id}/body"))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
                .child(body),
        )
}

/// Clean themed placeholder body for tile surfaces not yet ported in Surface 3.
/// Renders inside a real [`TileFrame`](view) with surface name, target summary/path/id,
/// and a clear `"Surface not yet ported"` status badge.
pub fn view_placeholder_body(
    _s: &State,
    cx: &mut Cx<State>,
    surface_name: &str,
    summary: &str,
) -> El {
    let t = tok(cx);
    let badge = row()
        .shrink_by(0.0)
        .px(8.0)
        .py(3.0)
        .radius(radius::FULL)
        .fill(t.muted)
        .border(1.0, t.border)
        .items_center()
        .child(
            text("Surface not yet ported")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_secondary),
        );

    let mut card = col()
        .w(420.0)
        .max_w_full()
        .padding(24.0)
        .gap(12.0)
        .radius(t.radius)
        .fill(t.card)
        .border(1.0, t.border)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    text(surface_name)
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.foreground)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(badge),
        );

    if !summary.trim().is_empty() {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .radius(radius::MD)
                .fill(t.bg_layer_2.alpha(0.45))
                .border(1.0, t.border_subtle)
                .child(
                    text(summary)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    card = card.child(
        text(format!(
            "The {surface_name} workspace surface is scheduled for a later Rune port surface. Window chrome, tab grouping, and pop-out controls remain fully active."
        ))
        .font(text_sm(weight::NORMAL))
        .color(t.fg_tertiary)
        .w_full()
        .wrap(),
    );

    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .padding(24.0)
        .center()
        .child(card)
}

/// Shared compact icon button helper for tile header controls (`32×32`, ghost, tooltipped).
pub fn header_icon_button(
    cx: &mut Cx<State>,
    key: impl Into<String>,
    label: &'static str,
    icon: El,
    disabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let mut btn = el()
        .key(key.into())
        .role("button")
        .label(label)
        .focusable(!disabled)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .size(32.0, 32.0)
        .shrink_by(0.0)
        .center()
        .radius(t.radius)
        .fill(Color::TRANSPARENT)
        .child(icon);

    if disabled {
        btn = btn.opacity(0.45);
    } else {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(on_press);
    }

    tooltip(btn, label)
}
