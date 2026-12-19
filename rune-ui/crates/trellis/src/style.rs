//! Styling tokens & built-in themes (`light`, `medium`, `dark`, `darker`, `system`) plus
//! `prefers-reduced-motion`, coarse-pointer sizing, and `forced-colors` overrides mirroring
//! `@danfessler/trellis/dist/style.css` 1:1.
//! Owned by lane `trellis-style-motion`.

use rune::{Color, Cx, Shadow, SystemContrast};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Stock CSS layout & chrome metric constants from `@danfessler/trellis/dist/style.css`
// ---------------------------------------------------------------------------

/// Default `--trellis-gap` (6 px).
pub const DEFAULT_GAP: f32 = 6.0;
/// Default `--trellis-radius` (10 px).
pub const DEFAULT_RADIUS: f32 = 10.0;
/// Default `--trellis-tab-radius` (7 px).
pub const DEFAULT_TAB_RADIUS: f32 = 7.0;
/// Default `--trellis-tabbar-height` (34 px).
pub const DEFAULT_TABBAR_HEIGHT: f32 = 34.0;
/// Coarse-pointer (`@media (pointer: coarse)`) tabbar height (40 px).
pub const COARSE_TABBAR_HEIGHT: f32 = 40.0;
/// Default `--trellis-font-size` (12.5 px).
pub const DEFAULT_FONT_SIZE: f32 = 12.5;
/// Root line-height multiplier (`line-height: 1.3` in `style.css:120`).
pub const DEFAULT_LINE_HEIGHT: f32 = 1.3;
/// Default `[data-trellis-part="tab"]` minimum width (`min-width: 72px` in `style.css:285`).
pub const DEFAULT_TAB_MIN_WIDTH: f32 = 72.0;
/// Coarse-pointer minimum tab width (`min-width: 148px`).
pub const COARSE_TAB_MIN_WIDTH: f32 = 148.0;
/// Default `--trellis-tab-max-width` (220 px).
pub const DEFAULT_TAB_MAX_WIDTH: f32 = 220.0;
/// Default `--trellis-tab-inset` (4 px).
pub const DEFAULT_TAB_INSET: f32 = 4.0;
/// Default `--trellis-frame-icon-size` fallback (24 px, `style.css:511`).
pub const DEFAULT_FRAME_ICON_SIZE: f32 = 24.0;
/// Default `--trellis-focus-ring` width (`2px`, `style.css:31`).
pub const DEFAULT_FOCUS_RING_WIDTH: f32 = 2.0;
/// Minimum split-divider hit strip thickness (`Math.max(8, gap + 4)` in `workspace.ts:4117`).
pub const MIN_DIVIDER_HIT_SIZE: f32 = 8.0;
/// Visual accent bar thickness rendered on divider hover/drag (`3px` in `style.css:638,644`).
pub const DIVIDER_BAR_THICKNESS: f32 = 3.0;
/// Tab icon box size (`16px` in `style.css:369-370`).
pub const TAB_ICON_SIZE: f32 = 16.0;
/// Tab close / panel menu button box size (`20px` in `style.css:426-427`).
pub const TAB_CLOSE_BUTTON_SIZE: f32 = 20.0;
/// Coarse-pointer tab close button box size (`28px`).
pub const COARSE_TAB_CLOSE_BUTTON_SIZE: f32 = 28.0;
/// Tab close / panel menu icon glyph size (`14px` in `style.css:458-459`).
pub const TAB_CLOSE_ICON_SIZE: f32 = 14.0;
/// Tab badge pill minimum width / height (`16px`, `style.css:390-391`).
pub const TAB_BADGE_HEIGHT: f32 = 16.0;
/// Tab badge dot diameter (`8px`, `style.css:402-404`).
pub const TAB_BADGE_DOT_SIZE: f32 = 8.0;
/// Context menu width bounds and item metrics (`style.css:848-875`).
pub const MENU_MIN_WIDTH: f32 = 190.0;
pub const MENU_MAX_WIDTH: f32 = 320.0;
pub const MENU_PADDING: f32 = 5.0;
pub const MENU_RADIUS: f32 = 10.0;
pub const MENU_ITEM_HEIGHT: f32 = 28.0;
pub const MENU_ITEM_RADIUS: f32 = 6.0;
pub const MENU_SHORTCUT_FONT_SIZE: f32 = 11.5;
/// Floating panel edge/corner resize hit strip dimensions (`style.css:671-726`).
pub const FLOAT_EDGE_HANDLE_SIZE: f32 = 8.0;
pub const FLOAT_CORNER_HANDLE_SIZE: f32 = 14.0;
/// Default `--trellis-font` stack (`style.css:9`).
pub const DEFAULT_FONT_FAMILY: &str =
    "ui-sans-serif, system-ui, -apple-system, \"Segoe UI\", Roboto, \"Helvetica Neue\", sans-serif";

/// Built-in Trellis theme variants matching `type Theme = "light" | "medium" | "dark" | "darker" | "system"`
/// in `@danfessler/trellis/dist/index.d.ts` and `dist/style.css`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Light,
    Medium,
    Dark,
    Darker,
    System,
}

impl Theme {
    /// Resolve `Theme::System` to concrete `Theme::Dark` or `Theme::Light`.
    #[inline]
    pub const fn resolve(self, system_dark: bool) -> Self {
        match self {
            Self::System => {
                if system_dark {
                    Self::Dark
                } else {
                    Self::Light
                }
            }
            other => other,
        }
    }

    /// Whether the resolved theme is a dark palette (`medium`, `dark`, `darker`, or `system` in dark mode).
    #[inline]
    pub const fn is_dark(self, system_dark: bool) -> bool {
        matches!(self.resolve(system_dark), Self::Medium | Self::Dark | Self::Darker)
    }

    /// The exact `data-theme` attribute value from `dist/style.css`.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Medium => "medium",
            Self::Dark => "dark",
            Self::Darker => "darker",
            Self::System => "system",
        }
    }
}

/// Motion preference matching `WorkspaceOptions["motion"]` (`"system" | "full" | "reduced"`)
/// in `@danfessler/trellis/dist/index.d.ts:408` and `workspace.ts:3003`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MotionPref {
    #[default]
    System,
    Full,
    Reduced,
}

impl MotionPref {
    /// Exact port of `reduced()` in `workspace.ts:3003`:
    /// `options.motion === "reduced" || (options.motion !== "full" && system_reduced_motion)`.
    #[inline]
    pub const fn is_reduced(self, system_reduced_motion: bool) -> bool {
        match self {
            Self::Reduced => true,
            Self::Full => false,
            Self::System => system_reduced_motion,
        }
    }

    /// Whether animations should snap immediately, accounting for both [`Self::is_reduced`]
    /// and headless snapshot runs (`rune::is_headless()`).
    #[inline]
    pub fn should_snap(self, system_reduced_motion: bool) -> bool {
        rune::is_headless() || self.is_reduced(system_reduced_motion)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowLayer {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
}

impl ShadowLayer {
    pub const ZERO: Self = Self {
        offset_x: 0.0,
        offset_y: 0.0,
        blur: 0.0,
        spread: 0.0,
        color: Color::TRANSPARENT,
    };

    /// Convert to a Rune [`Shadow`] (outer CSS box-shadow).
    #[inline]
    pub const fn to_rune_shadow(self) -> Shadow {
        Shadow {
            x: self.offset_x,
            y: self.offset_y,
            blur: self.blur,
            spread: self.spread,
            color: self.color,
            inset: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowSpec {
    pub key: ShadowLayer,
    pub ambient: ShadowLayer,
}

impl ShadowSpec {
    pub const ZERO: Self = Self {
        key: ShadowLayer::ZERO,
        ambient: ShadowLayer::ZERO,
    };

    /// Convert both shadow layers (`key`, `ambient`) into Rune [`Shadow`] values.
    #[inline]
    pub const fn to_rune_shadows(self) -> [Shadow; 2] {
        [self.key.to_rune_shadow(), self.ambient.to_rune_shadow()]
    }

    /// Convert `0 0 0 1px border, key, ambient` (matching `style.css:216-229`) into Rune shadows.
    #[inline]
    pub const fn to_rune_shadows_with_border(self, border: Color) -> [Shadow; 3] {
        [
            Shadow {
                x: 0.0,
                y: 0.0,
                blur: 0.0,
                spread: 1.0,
                color: border,
                inset: false,
            },
            self.key.to_rune_shadow(),
            self.ambient.to_rune_shadow(),
        ]
    }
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

impl Default for ThemeTokens {
    fn default() -> Self {
        tokens_for_theme(Theme::Light, false)
    }
}

/// Optional partial host overrides that merge field-by-field onto a resolved [`ThemeTokens`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ThemeTokenOverrides {
    pub gap: Option<f32>,
    pub radius: Option<f32>,
    pub tab_radius: Option<f32>,
    pub tabbar_height: Option<f32>,
    pub font_size: Option<f32>,
    pub tab_min_width: Option<f32>,
    pub tab_max_width: Option<f32>,
    pub tab_inset: Option<f32>,
    pub frame_icon_size: Option<f32>,
    pub bg: Option<Color>,
    pub panel: Option<Color>,
    pub tabbar: Option<Color>,
    pub tab_hover: Option<Color>,
    pub tab_active: Option<Color>,
    pub text: Option<Color>,
    pub text_muted: Option<Color>,
    pub border: Option<Color>,
    pub accent: Option<Color>,
    pub accent_contrast: Option<Color>,
    pub stage: Option<Color>,
    pub slot: Option<Color>,
    pub menu: Option<Color>,
    pub menu_hover: Option<Color>,
    pub focus_ring_color: Option<Color>,
    pub focus_ring_width: Option<f32>,
    pub danger_text: Option<Color>,
    pub shadow_float: Option<ShadowSpec>,
    pub shadow_lifted: Option<ShadowSpec>,
    pub forced_colors: Option<bool>,
}

impl ThemeTokens {
    /// Merge non-`None` fields from `overrides` onto `self`.
    pub fn apply_partial(mut self, overrides: &ThemeTokenOverrides) -> Self {
        if let Some(v) = overrides.gap {
            self.gap = v;
        }
        if let Some(v) = overrides.radius {
            self.radius = v;
        }
        if let Some(v) = overrides.tab_radius {
            self.tab_radius = v;
        }
        if let Some(v) = overrides.tabbar_height {
            self.tabbar_height = v;
        }
        if let Some(v) = overrides.font_size {
            self.font_size = v;
        }
        if let Some(v) = overrides.tab_min_width {
            self.tab_min_width = v;
        }
        if let Some(v) = overrides.tab_max_width {
            self.tab_max_width = v;
        }
        if let Some(v) = overrides.tab_inset {
            self.tab_inset = v;
        }
        if let Some(v) = overrides.frame_icon_size {
            self.frame_icon_size = v;
        }
        if let Some(v) = overrides.bg {
            self.bg = v;
        }
        if let Some(v) = overrides.panel {
            self.panel = v;
        }
        if let Some(v) = overrides.tabbar {
            self.tabbar = v;
        }
        if let Some(v) = overrides.tab_hover {
            self.tab_hover = v;
        }
        if let Some(v) = overrides.tab_active {
            self.tab_active = v;
        }
        if let Some(v) = overrides.text {
            self.text = v;
        }
        if let Some(v) = overrides.text_muted {
            self.text_muted = v;
        }
        if let Some(v) = overrides.border {
            self.border = v;
        }
        if let Some(v) = overrides.accent {
            self.accent = v;
        }
        if let Some(v) = overrides.accent_contrast {
            self.accent_contrast = v;
        }
        if let Some(v) = overrides.stage {
            self.stage = v;
        }
        if let Some(v) = overrides.slot {
            self.slot = v;
        }
        if let Some(v) = overrides.menu {
            self.menu = v;
        }
        if let Some(v) = overrides.menu_hover {
            self.menu_hover = v;
        }
        if let Some(v) = overrides.focus_ring_color {
            self.focus_ring_color = v;
        }
        if let Some(v) = overrides.focus_ring_width {
            self.focus_ring_width = v;
        }
        if let Some(v) = overrides.danger_text {
            self.danger_text = v;
        }
        if let Some(v) = overrides.shadow_float {
            self.shadow_float = v;
        }
        if let Some(v) = overrides.shadow_lifted {
            self.shadow_lifted = v;
        }
        if let Some(v) = overrides.forced_colors {
            self.forced_colors = v;
        }
        self
    }

    /// Apply coarse-pointer touch sizing (`@media (pointer: coarse)`):
    /// `tabbar_height = 40.0` and `tab_min_width >= 148.0`.
    #[inline]
    pub fn with_coarse_pointer(mut self, coarse: bool) -> Self {
        if coarse {
            self.tabbar_height = COARSE_TABBAR_HEIGHT;
            self.tab_min_width = self.tab_min_width.max(COARSE_TAB_MIN_WIDTH);
        }
        self
    }

    /// Override `--trellis-tab-inset` from `WorkspaceOptions::tabs.inset` (`workspace.ts:3038`).
    #[inline]
    pub const fn with_tab_inset(mut self, inset: f32) -> Self {
        self.tab_inset = inset;
        self
    }

    /// Apply OS high-contrast (`forced-colors: active`) palette from Rune's [`SystemContrast`].
    pub fn with_system_contrast(mut self, contrast: SystemContrast) -> Self {
        self.forced_colors = true;
        self.bg = contrast.window;
        self.panel = contrast.window;
        self.stage = contrast.window;
        self.tabbar = contrast.button;
        self.tab_active = contrast.window;
        self.tab_hover = contrast.highlight.alpha(0.18);
        self.menu = contrast.window;
        self.menu_hover = contrast.highlight.alpha(0.22);
        self.text = contrast.text;
        self.text_muted = contrast.disabled;
        self.border = contrast.text;
        self.accent = contrast.highlight;
        self.accent_contrast = contrast.highlight_text;
        self.slot = contrast.highlight.alpha(0.18);
        self.focus_ring_color = contrast.highlight;
        self.focus_ring_width = self.focus_ring_width.max(2.0);
        self.shadow_float = ShadowSpec::ZERO;
        self.shadow_lifted = ShadowSpec::ZERO;
        self
    }

    /// Interactive split-divider hit strip size: `max(8.0, gap + 4.0)` (`workspace.ts:4117`).
    #[inline]
    pub fn divider_hit_size(&self) -> f32 {
        (self.gap + 4.0).max(MIN_DIVIDER_HIT_SIZE)
    }

    /// Selected tab top inset hairline (`color-mix(in srgb, var(--trellis-text) 7%, transparent)`,
    /// `style.css:313`).
    #[inline]
    pub fn selected_tab_top_highlight(&self) -> Color {
        self.text.alpha(0.07)
    }

    /// Tab drop-slot fill (`color-mix(in srgb, var(--trellis-slot) 70%, transparent)`,
    /// `style.css:755`).
    #[inline]
    pub fn drop_slot_tab_bg(&self) -> Color {
        self.slot.alpha(self.slot.a * 0.70)
    }

    /// Free-navigation rectangle-zoom marquee fill (`color-mix(in srgb, var(--trellis-accent) 12%, transparent)`,
    /// `style.css:806`).
    #[inline]
    pub fn marquee_bg(&self) -> Color {
        self.accent.alpha(0.12)
    }

    /// Context menu shadow (`style.css:854-856`: `0 0 0 1px var(--trellis-border), 0 12px 32px -6px rgba(0, 0, 0, 0.3)`).
    /// Under `forced_colors`, the ambient shadow vanishes and only the 1 px border ring remains.
    #[inline]
    pub fn menu_shadow(&self) -> [Shadow; 2] {
        let border_ring = Shadow {
            x: 0.0,
            y: 0.0,
            blur: 0.0,
            spread: 1.0,
            color: self.border,
            inset: false,
        };
        let drop = if self.forced_colors {
            ShadowLayer::ZERO.to_rune_shadow()
        } else {
            Shadow {
                x: 0.0,
                y: 12.0,
                blur: 32.0,
                spread: -6.0,
                color: Color::srgb_u8(0, 0, 0).alpha(0.30),
                inset: false,
            }
        };
        [border_ring, drop]
    }

    /// Dynamic `--trellis-frame-icon-size` for cramped frame-only panels (`workspace.ts:3935`):
    /// `clamp(0, min(40, w - 12, h - 12))`.
    #[inline]
    pub fn frame_icon_size_for(&self, panel_width: f64, panel_height: f64) -> f32 {
        let s = (panel_width - 12.0).min(panel_height - 12.0).min(40.0).max(0.0);
        s as f32
    }

    /// Effective line height in points (`font_size * 1.3`, `style.css:120`).
    #[inline]
    pub fn line_height(&self) -> f32 {
        self.font_size * DEFAULT_LINE_HEIGHT
    }
}

#[inline]
fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color::srgb_u8(r, g, b).alpha(a)
}

#[inline]
fn layer(offset_x: f32, offset_y: f32, blur: f32, spread: f32, color: Color) -> ShadowLayer {
    ShadowLayer {
        offset_x,
        offset_y,
        blur,
        spread,
        color,
    }
}

/// Stock `light` theme (`:where(.trellis)` in `@danfessler/trellis/dist/style.css:3-35`).
fn light_tokens() -> ThemeTokens {
    let accent = Color::srgb(0x3a6ff7);
    ThemeTokens {
        gap: DEFAULT_GAP,
        radius: DEFAULT_RADIUS,
        tab_radius: DEFAULT_TAB_RADIUS,
        tabbar_height: DEFAULT_TABBAR_HEIGHT,
        font_size: DEFAULT_FONT_SIZE,
        tab_min_width: DEFAULT_TAB_MIN_WIDTH,
        tab_max_width: DEFAULT_TAB_MAX_WIDTH,
        tab_inset: DEFAULT_TAB_INSET,
        frame_icon_size: DEFAULT_FRAME_ICON_SIZE,

        bg: Color::srgb(0xdfe0e4),
        panel: Color::srgb(0xffffff),
        tabbar: Color::srgb(0xf1f1f4),
        tab_hover: rgba(15, 17, 25, 0.05),
        tab_active: Color::srgb(0xffffff),
        text: Color::srgb(0x1c1d22),
        text_muted: Color::srgb(0x636670),
        border: rgba(15, 17, 25, 0.1),
        accent,
        accent_contrast: Color::srgb(0xffffff),
        stage: Color::srgb(0xeceef1),
        slot: Color::srgb(0xcdd0d6),
        menu: Color::srgb(0xffffff),
        menu_hover: rgba(15, 17, 25, 0.06),
        focus_ring_color: accent,
        focus_ring_width: DEFAULT_FOCUS_RING_WIDTH,
        danger_text: Color::srgb(0xe5484d),

        shadow_float: ShadowSpec {
            key: layer(0.0, 1.0, 2.0, 0.0, rgba(10, 12, 20, 0.08)),
            ambient: layer(0.0, 12.0, 32.0, -8.0, rgba(10, 12, 20, 0.22)),
        },
        shadow_lifted: ShadowSpec {
            key: layer(0.0, 2.0, 4.0, 0.0, rgba(10, 12, 20, 0.1)),
            ambient: layer(0.0, 24.0, 48.0, -12.0, rgba(10, 12, 20, 0.35)),
        },

        forced_colors: false,
    }
}

/// Stock `medium` theme (`:where(.trellis[data-theme="medium"])` in `style.css:37-53`).
fn medium_tokens() -> ThemeTokens {
    let accent = Color::srgb(0x4d8bff);
    ThemeTokens {
        bg: Color::srgb(0x1f1f22),
        panel: Color::srgb(0x45454a),
        tabbar: Color::srgb(0x38383c),
        tab_hover: rgba(255, 255, 255, 0.06),
        tab_active: Color::srgb(0x45454a),
        text: Color::srgb(0xf1f1f3),
        text_muted: Color::srgb(0xbcbcc3),
        border: rgba(0, 0, 0, 0.28),
        accent,
        accent_contrast: Color::srgb(0xffffff),
        stage: Color::srgb(0x2a2a2e),
        slot: Color::srgb(0x2c2c30),
        menu: Color::srgb(0x3a3a3f),
        menu_hover: rgba(255, 255, 255, 0.08),
        focus_ring_color: accent,
        shadow_float: ShadowSpec {
            key: layer(0.0, 1.0, 2.0, 0.0, rgba(0, 0, 0, 0.3)),
            ambient: layer(0.0, 16.0, 40.0, -8.0, rgba(0, 0, 0, 0.55)),
        },
        shadow_lifted: ShadowSpec {
            key: layer(0.0, 2.0, 6.0, 0.0, rgba(0, 0, 0, 0.35)),
            ambient: layer(0.0, 28.0, 56.0, -12.0, rgba(0, 0, 0, 0.7)),
        },
        ..light_tokens()
    }
}

/// Stock `dark` theme (`:where(.trellis[data-theme="dark"])` in `style.css:54-70`,
/// and `@media (prefers-color-scheme: dark) :where(.trellis[data-theme="system"])` in `style.css:88-106`).
fn dark_tokens() -> ThemeTokens {
    let accent = Color::srgb(0x5b8cff);
    ThemeTokens {
        bg: Color::srgb(0x0c0d0f),
        panel: Color::srgb(0x1a1b1f),
        tabbar: Color::srgb(0x141518),
        tab_hover: rgba(255, 255, 255, 0.05),
        tab_active: Color::srgb(0x1a1b1f),
        text: Color::srgb(0xe7e8eb),
        text_muted: Color::srgb(0x9699a3),
        border: rgba(255, 255, 255, 0.07),
        accent,
        accent_contrast: Color::srgb(0xffffff),
        stage: Color::srgb(0x111215),
        slot: Color::srgb(0x1f2024),
        menu: Color::srgb(0x202126),
        menu_hover: rgba(255, 255, 255, 0.07),
        focus_ring_color: accent,
        shadow_float: ShadowSpec {
            key: layer(0.0, 1.0, 2.0, 0.0, rgba(0, 0, 0, 0.4)),
            ambient: layer(0.0, 16.0, 40.0, -8.0, rgba(0, 0, 0, 0.7)),
        },
        shadow_lifted: ShadowSpec {
            key: layer(0.0, 2.0, 6.0, 0.0, rgba(0, 0, 0, 0.45)),
            ambient: layer(0.0, 28.0, 60.0, -12.0, rgba(0, 0, 0, 0.85)),
        },
        ..light_tokens()
    }
}

/// Stock `darker` theme (`:where(.trellis[data-theme="darker"])` in `style.css:71-87`).
fn darker_tokens() -> ThemeTokens {
    let accent = Color::srgb(0x5b8cff);
    ThemeTokens {
        bg: Color::srgb(0x050506),
        panel: Color::srgb(0x111215),
        tabbar: Color::srgb(0x0b0c0e),
        tab_hover: rgba(255, 255, 255, 0.045),
        tab_active: Color::srgb(0x111215),
        text: Color::srgb(0xd9dbe0),
        text_muted: Color::srgb(0x8a8e98),
        border: rgba(255, 255, 255, 0.06),
        accent,
        accent_contrast: Color::srgb(0xffffff),
        stage: Color::srgb(0x09090b),
        slot: Color::srgb(0x15161a),
        menu: Color::srgb(0x17181b),
        menu_hover: rgba(255, 255, 255, 0.06),
        focus_ring_color: accent,
        shadow_float: ShadowSpec {
            key: layer(0.0, 1.0, 2.0, 0.0, rgba(0, 0, 0, 0.5)),
            ambient: layer(0.0, 16.0, 40.0, -8.0, rgba(0, 0, 0, 0.8)),
        },
        shadow_lifted: ShadowSpec {
            key: layer(0.0, 2.0, 6.0, 0.0, rgba(0, 0, 0, 0.5)),
            ambient: layer(0.0, 28.0, 60.0, -12.0, rgba(0, 0, 0, 0.9)),
        },
        ..light_tokens()
    }
}

/// Return the exact stock `@danfessler/trellis/dist/style.css` tokens for `theme`
/// (`light`, `medium`, `dark`, `darker`, or `system` resolved by `system_dark`).
pub fn tokens_for_theme(theme: Theme, system_dark: bool) -> ThemeTokens {
    match theme.resolve(system_dark) {
        Theme::Light => light_tokens(),
        Theme::Medium => medium_tokens(),
        Theme::Dark => dark_tokens(),
        Theme::Darker => darker_tokens(),
        Theme::System => unreachable!("Theme::resolve maps System to Dark or Light"),
    }
}

/// Resolve final tokens applying optional host overrides (e.g. theuth's `styles.css` `.trellis`
/// palette) and `forced_colors` high-contrast borders (`@media (forced-colors: active)` in
/// `style.css:933-951`).
pub fn resolve_tokens(
    theme: Theme,
    system_dark: bool,
    overrides: Option<&ThemeTokens>,
    forced_colors: bool,
) -> ThemeTokens {
    let mut tok = overrides
        .copied()
        .unwrap_or_else(|| tokens_for_theme(theme, system_dark));

    if forced_colors || tok.forced_colors {
        tok.forced_colors = true;
        // Under forced-colors: active, box-shadows vanish so borders use full-contrast text
        // color (`CanvasText`) and focus / active indicators use full-contrast accent (`Highlight`).
        tok.border = tok.text;
        tok.focus_ring_color = tok.accent;
        tok.focus_ring_width = tok.focus_ring_width.max(2.0);
        tok.shadow_float = ShadowSpec::ZERO;
        tok.shadow_lifted = ShadowSpec::ZERO;
    }

    tok
}

/// Resolve tokens directly from a Rune [`Cx`], applying system dark polarity,
/// OS `forced-colors` [`SystemContrast`] when active, and coarse-pointer sizing (`40 px` tab bar).
pub fn resolve_tokens_for_cx<S: 'static>(
    theme: Theme,
    cx: &Cx<S>,
    overrides: Option<&ThemeTokens>,
) -> ThemeTokens {
    let contrast = cx.system_contrast();
    let mut tok = resolve_tokens(theme, cx.system_dark(), overrides, contrast.is_some());
    if let Some(sc) = contrast {
        tok = tok.with_system_contrast(sc);
    }
    tok.with_coarse_pointer(cx.touch_controls())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_light_tokens_match_style_css() {
        let t = tokens_for_theme(Theme::Light, false);
        assert_eq!(t.gap, 6.0);
        assert_eq!(t.radius, 10.0);
        assert_eq!(t.tab_radius, 7.0);
        assert_eq!(t.tabbar_height, 34.0);
        assert_eq!(t.font_size, 12.5);
        assert_eq!(t.tab_min_width, 72.0);
        assert_eq!(t.tab_max_width, 220.0);
        assert_eq!(t.tab_inset, 4.0);
        assert_eq!(t.frame_icon_size, 24.0);
        assert_eq!(t.bg, Color::srgb(0xdfe0e4));
        assert_eq!(t.panel, Color::srgb(0xffffff));
        assert_eq!(t.tabbar, Color::srgb(0xf1f1f4));
        assert_eq!(t.text, Color::srgb(0x1c1d22));
        assert_eq!(t.text_muted, Color::srgb(0x636670));
        assert_eq!(t.accent, Color::srgb(0x3a6ff7));
        assert_eq!(t.accent_contrast, Color::srgb(0xffffff));
        assert_eq!(t.stage, Color::srgb(0xeceef1));
        assert_eq!(t.slot, Color::srgb(0xcdd0d6));
        assert_eq!(t.danger_text, Color::srgb(0xe5484d));
        assert_eq!(t.focus_ring_color, t.accent);
        assert_eq!(t.focus_ring_width, 2.0);
        assert!(!t.forced_colors);
    }

    #[test]
    fn system_theme_resolves_to_light_or_dark() {
        assert_eq!(tokens_for_theme(Theme::System, false), tokens_for_theme(Theme::Light, false));
        assert_eq!(tokens_for_theme(Theme::System, true), tokens_for_theme(Theme::Dark, true));
    }

    #[test]
    fn medium_dark_darker_palettes_are_distinct() {
        let m = tokens_for_theme(Theme::Medium, true);
        let d = tokens_for_theme(Theme::Dark, true);
        let dk = tokens_for_theme(Theme::Darker, true);
        assert_eq!(m.bg, Color::srgb(0x1f1f22));
        assert_eq!(m.panel, Color::srgb(0x45454a));
        assert_eq!(d.bg, Color::srgb(0x0c0d0f));
        assert_eq!(d.panel, Color::srgb(0x1a1b1f));
        assert_eq!(dk.bg, Color::srgb(0x050506));
        assert_eq!(dk.panel, Color::srgb(0x111215));
        assert_ne!(m.bg, d.bg);
        assert_ne!(d.bg, dk.bg);
    }

    #[test]
    fn resolve_tokens_applies_overrides_and_forced_colors() {
        let mut custom = tokens_for_theme(Theme::Dark, true);
        custom.gap = 1.0;
        custom.radius = 0.0;

        let resolved = resolve_tokens(Theme::Light, false, Some(&custom), false);
        assert_eq!(resolved.gap, 1.0);
        assert_eq!(resolved.radius, 0.0);
        assert!(!resolved.forced_colors);

        let hc = resolve_tokens(Theme::Light, false, Some(&custom), true);
        assert!(hc.forced_colors);
        assert_eq!(hc.border, hc.text);
        assert_eq!(hc.shadow_float, ShadowSpec::ZERO);
        assert_eq!(hc.shadow_lifted, ShadowSpec::ZERO);
        assert!(hc.focus_ring_width >= 2.0);
    }

    #[test]
    fn coarse_pointer_and_partial_overrides() {
        let base = tokens_for_theme(Theme::Light, false);
        let coarse = base.with_coarse_pointer(true);
        assert_eq!(coarse.tabbar_height, 40.0);
        assert_eq!(coarse.tab_min_width, 148.0);

        let partial = ThemeTokenOverrides {
            gap: Some(1.0),
            tabbar_height: Some(36.0),
            ..Default::default()
        };
        let merged = base.apply_partial(&partial);
        assert_eq!(merged.gap, 1.0);
        assert_eq!(merged.tabbar_height, 36.0);
        assert_eq!(merged.radius, base.radius);
    }

    #[test]
    fn motion_pref_reduced_semantics() {
        assert!(!MotionPref::System.is_reduced(false));
        assert!(MotionPref::System.is_reduced(true));
        assert!(!MotionPref::Full.is_reduced(false));
        assert!(!MotionPref::Full.is_reduced(true));
        assert!(MotionPref::Reduced.is_reduced(false));
        assert!(MotionPref::Reduced.is_reduced(true));
    }
}
