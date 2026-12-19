//! Bridge between theuth's generated [`crate::theme::Tok`] palette and [`rune_kit::Kit`], plus
//! Trellis pane/tab layout constants derived strictly from `styles.css` tokens (zero raw hex literals).

use rune::{Color, Cx};
use rune_kit::{Kit, StateColors};

use crate::app::State;
use crate::theme::{Tok, tok};

/// Construct a [`rune_kit::Kit`] styled with theuth's light/dark [`Tok`] palette so every
/// `rune-kit` widget (`Markdown`, `DiffView`, `MediaViewer`, `BarChart`, `LineChart`, `Table`,
/// `Timeline`, `AnsiLogView`, `CodeEditor`, `ZoomPan`, `Dock`, `TabStrip`) renders with exact
/// theuth colours and typography.
pub fn kit(cx: &Cx<State>) -> Kit {
    kit_for(tok(cx), cx.system_dark())
}

/// Build a [`rune_kit::Kit`] from an explicit [`Tok`] and polarity (useful inside builders that
/// already extracted `Tok`).
pub fn kit_for(t: &Tok, dark: bool) -> Kit {
    let mut k = Kit::neutral(dark);
    k.c.page = t.bg_page;
    k.c.bg_base = t.bg_page;
    k.c.bg_deep = t.bg_layer_2;
    k.c.layer_01 = t.bg_layer_1;
    k.c.layer_02 = t.bg_layer_2;
    k.c.layer_03 = t.bg_layer_3;
    k.c.layer_04 = t.bg_elevated;
    k.c.bg_inverse = t.fg_primary;
    k.c.bg_contrast = t.fg_primary;
    k.c.bg_accent = t.fg_accent;

    k.c.text_base = t.fg_primary;
    k.c.text_strong = t.fg_primary;
    k.c.text_muted = t.fg_secondary;
    k.c.text_weak = t.fg_secondary;
    k.c.text_faint = t.fg_tertiary;
    k.c.text_inverse = t.fg_inverse;
    k.c.text_accent = t.fg_accent;

    k.c.icon_base = t.fg_primary;
    k.c.icon_muted = t.fg_secondary;
    k.c.icon_faint = t.fg_tertiary;
    k.c.icon_inverse = t.fg_inverse;
    k.c.icon_accent = t.fg_accent;

    k.c.border_muted = t.border_subtle;
    k.c.border_weak = t.border_subtle;
    k.c.border_base = t.border_default;
    k.c.border_strong = t.border_strong;
    k.c.border_hover = t.border_strong;
    k.c.border_active = t.fg_accent;
    k.c.border_focus = t.fg_accent;

    k.c.hover = t.bg_layer_1;
    k.c.pressed = t.bg_layer_2;

    k.c.surface_base = t.bg_page;
    k.c.surface_weak = t.bg_layer_1;
    k.c.surface_hover = t.bg_layer_2;
    k.c.surface_raised = t.bg_layer_1;
    k.c.surface_raised_base = t.bg_elevated;
    k.c.surface_raised_hover = t.bg_layer_2;
    k.c.surface_float = t.bg_elevated;

    k.c.success = StateColors {
        bg: t.status_success_bg,
        fg: t.status_success_fg,
        border: t.status_success_border,
        icon: t.status_success_fg,
    };
    k.c.warning = StateColors {
        bg: t.status_warning_bg,
        fg: t.status_warning_fg,
        border: t.status_warning_border,
        icon: t.status_warning_fg,
    };
    k.c.danger = StateColors {
        bg: t.status_danger_bg,
        fg: t.status_danger_fg,
        border: t.status_danger_border,
        icon: t.status_danger_fg,
    };
    k.c.info = StateColors {
        bg: t.status_info_bg,
        fg: t.status_info_fg,
        border: t.status_info_border,
        icon: t.status_info_fg,
    };
    k
}

/// Build [`trellis::ThemeTokens`] overriding stock Trellis chrome with theuth's exact
/// `styles.css` `.trellis { --trellis-* }` palette (zero raw hex literals; light and dark
/// follow [`Tok`] automatically).
pub fn trellis_tokens(t: &Tok, dark: bool) -> trellis::ThemeTokens {
    let mut tok = trellis::tokens_for_theme(
        if dark { trellis::Theme::Dark } else { trellis::Theme::Light },
        dark,
    );
    tok.gap = 1.0;
    tok.radius = 0.0;
    tok.tab_radius = 6.0;
    tok.tabbar_height = 34.0;
    tok.font_size = 12.5;
    tok.tab_min_width = 108.0;
    tok.tab_max_width = 210.0;
    tok.bg = t.border_default;
    tok.panel = t.bg_page;
    tok.tabbar = t.bg_layer_1;
    tok.tab_hover = t.bg_layer_2;
    tok.tab_active = t.bg_page;
    tok.text = t.fg_primary;
    tok.text_muted = t.fg_secondary;
    tok.border = t.border_subtle;
    tok.accent = t.fg_accent;
    tok.accent_contrast = t.fg_inverse;
    tok.stage = t.bg_page;
    tok.slot = t.fg_accent.alpha(0.14);
    tok.menu = t.bg_elevated;
    tok.menu_hover = t.bg_layer_2;
    tok.focus_ring_color = t.fg_accent;
    tok.focus_ring_width = 2.0;
    tok
}

/// Workspace pane header height inside Trellis panes (`--trellis-pane-header-height: 26px`
/// when tiled; `52px` when standalone/phone).
pub const TRELLIS_PANE_HEADER_HEIGHT: f32 = 26.0;

/// 8-colour categorical diagram & chart palette (`--chart-1` .. `--chart-8`).
#[inline]
pub fn chart_palette(t: &Tok) -> [Color; 8] {
    [
        t.chart_1, t.chart_2, t.chart_3, t.chart_4, t.chart_5, t.chart_6, t.chart_7, t.chart_8,
    ]
}
