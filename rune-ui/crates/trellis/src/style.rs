//! Styling tokens & built-in themes (`light`, `medium`, `dark`, `darker`, `system`) plus
//! `prefers-reduced-motion` and `forced-colors` overrides mirroring
//! `@danfessler/trellis/dist/style.css` 1:1.
//! Owned by lane `trellis-style-motion`.

use rune::Color;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    #[default]
    Light,
    Medium,
    Dark,
    Darker,
    System,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MotionPref {
    #[default]
    System,
    Full,
    Reduced,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowLayer {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowSpec {
    pub key: ShadowLayer,
    pub ambient: ShadowLayer,
}

/// Exact 1:1 Rust representation of every `--trellis-*` CSS custom property in `style.css`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemeTokens {
    // Metrics
    pub gap: f32,
    pub radius: f32,
    pub tab_radius: f32,
    pub tabbar_height: f32,
    pub font_size: f32,
    pub tab_min_width: f32,
    pub tab_max_width: f32,
    pub tab_inset: f32,
    pub frame_icon_size: f32,

    // Colors
    pub bg: Color,
    pub panel: Color,
    pub tabbar: Color,
    pub tab_hover: Color,
    pub tab_active: Color,
    pub text: Color,
    pub text_muted: Color,
    pub border: Color,
    pub accent: Color,
    pub accent_contrast: Color,
    pub stage: Color,
    pub slot: Color,
    pub menu: Color,
    pub menu_hover: Color,
    pub focus_ring_color: Color,
    pub focus_ring_width: f32,
    pub danger_text: Color,

    // Shadows
    pub shadow_float: ShadowSpec,
    pub shadow_lifted: ShadowSpec,

    // Accessibility
    pub forced_colors: bool,
}

/// Return the exact stock `@danfessler/trellis/dist/style.css` tokens for `theme`
/// (`light`, `medium`, `dark`, `darker`, or `system` resolved by `system_dark`).
pub fn tokens_for_theme(theme: Theme, system_dark: bool) -> ThemeTokens {
    todo!("trellis-style-motion: tokens_for_theme")
}

/// Resolve final tokens applying optional host overrides (e.g. theuth's `styles.css` `.trellis`
/// palette) and `forced_colors` high-contrast borders.
pub fn resolve_tokens(
    theme: Theme,
    system_dark: bool,
    overrides: Option<&ThemeTokens>,
    forced_colors: bool,
) -> ThemeTokens {
    todo!("trellis-style-motion: resolve_tokens")
}
