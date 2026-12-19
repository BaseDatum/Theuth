//! Shadcn `Button` primitive ported from `crates/desktop/ui/src/components/ui/button.tsx`.
//!
//! # Public API
//!
//! - `pub enum ButtonVariant { Default, Destructive, Outline, Secondary, Ghost, Link }`
//! - `pub enum ButtonSize { Default, Xs, Sm, Lg, Icon, IconXs, IconSm, IconLg }`
//! - `pub enum ButtonContent { Text(String), El(El), Children(Vec<El>) }`
//!   (implements `From<&str>`, `From<String>`, `From<El>`, `From<Vec<El>>`)
//! - `pub struct ButtonProps` (builder with `.variant`, `.size`, `.disabled`, `.invalid`,
//!   `.has_svg`, `.key`, `.a11y_label`, `.default_button`)
//! - `pub fn button(cx: &Cx<State>, content: impl Into<ButtonContent>, variant: ButtonVariant, size: ButtonSize) -> El`
//! - `pub fn button_with(cx: &Cx<State>, content: impl Into<ButtonContent>, props: ButtonProps) -> El`
//! - `pub fn button_text_color(t: &Tok, variant: ButtonVariant) -> Color`
//! - `pub fn button_icon_size(size: ButtonSize) -> f32`

use rune::{Color, Cursor, Cx, El, el, row, text};

use crate::app::State;
use crate::theme::{Tok, tok};
use crate::ui::{control_ring_color, radius_md, shadow_xs, text_sm_medium, text_xs_medium};

/// Visual variants matching `buttonVariants` in `button.tsx`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ButtonVariant {
    #[default]
    Default,
    Destructive,
    Outline,
    Secondary,
    Ghost,
    Link,
}

/// Size variants matching `buttonVariants` in `button.tsx`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ButtonSize {
    #[default]
    Default,
    Xs,
    Sm,
    Lg,
    Icon,
    IconXs,
    IconSm,
    IconLg,
}

/// Content accepted by [`button`] and [`button_with`].
pub enum ButtonContent {
    /// Plain text label, styled automatically with the button's variant ink and size font.
    Text(String),
    /// A single child element (such as an icon from `crate::icons` or a custom row).
    El(El),
    /// Alias for a single icon element.
    Icon(El),
    /// An icon followed by a styled text label.
    IconText { icon: El, text: String },
    /// Multiple children laid out inside the button's flex row (`gap-2` / `gap-1.5` / `gap-1`).
    Children(Vec<El>),
}

impl From<&str> for ButtonContent {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}

impl From<String> for ButtonContent {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}

impl From<El> for ButtonContent {
    fn from(e: El) -> Self {
        Self::El(e)
    }
}

impl From<Vec<El>> for ButtonContent {
    fn from(v: Vec<El>) -> Self {
        Self::Children(v)
    }
}

/// Full configuration for [`button_with`].
#[derive(Clone, Debug, Default)]
pub struct ButtonProps {
    pub key: Option<String>,
    pub variant: ButtonVariant,
    pub size: ButtonSize,
    pub disabled: bool,
    pub invalid: bool,
    /// Mirrors Tailwind `has-[>svg]:px-*` tighter horizontal padding when an icon child is present.
    pub has_svg: bool,
    pub a11y_label: Option<String>,
    pub default_button: bool,
}

impl ButtonProps {
    pub fn new(variant: ButtonVariant, size: ButtonSize) -> Self {
        Self {
            variant,
            size,
            ..Self::default()
        }
    }

    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub fn has_svg(mut self, has_svg: bool) -> Self {
        self.has_svg = has_svg;
        self
    }

    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }

    pub fn default_button(mut self, is_default: bool) -> Self {
        self.default_button = is_default;
        self
    }
}

/// Returns the foreground ink colour for a `ButtonVariant` (useful when building icon children).
#[inline]
pub fn button_text_color(t: &Tok, variant: ButtonVariant) -> Color {
    match variant {
        ButtonVariant::Default | ButtonVariant::Destructive => t.primary_foreground,
        ButtonVariant::Outline | ButtonVariant::Ghost => t.foreground,
        ButtonVariant::Secondary => t.secondary_foreground,
        ButtonVariant::Link => t.primary,
    }
}

/// Returns the default icon pixel size for a `ButtonSize` (`12.0` for `Xs`/`IconXs`, `16.0` otherwise).
#[inline]
pub const fn button_icon_size(size: ButtonSize) -> f32 {
    match size {
        ButtonSize::Xs | ButtonSize::IconXs => 12.0,
        _ => 16.0,
    }
}

/// Renders a shadcn `Button` with the given `variant` and `size`.
///
/// Chain `.key(..)`, `.on_press(..)`, `.disabled(..)`, `.label(..)` etc. directly on the returned `El`.
pub fn button(
    cx: &Cx<State>,
    content: impl Into<ButtonContent>,
    variant: ButtonVariant,
    size: ButtonSize,
) -> El {
    button_with(cx, content, ButtonProps::new(variant, size))
}

/// Renders a shadcn `Button` with full [`ButtonProps`] (disabled, invalid, `has-[>svg]` padding, etc.).
pub fn button_with(
    cx: &Cx<State>,
    content: impl Into<ButtonContent>,
    props: ButtonProps,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);
    let r = radius_md(t);
    let ink = button_text_color(t, props.variant);
    let font = match props.size {
        ButtonSize::Xs | ButtonSize::IconXs => text_xs_medium(),
        _ => text_sm_medium(),
    };

    let (fill, hover_fill, press_fill, border_color, hover_ink, is_outline) = match props.variant {
        ButtonVariant::Default => (
            t.primary,
            t.primary.alpha(0.9),
            t.primary.alpha(0.85),
            Color::TRANSPARENT,
            None,
            false,
        ),
        ButtonVariant::Destructive => (
            t.destructive,
            t.destructive.alpha(0.9),
            t.destructive.alpha(0.85),
            Color::TRANSPARENT,
            None,
            false,
        ),
        ButtonVariant::Outline => {
            let bg = if dark {
                t.input.alpha(0.3)
            } else {
                t.background
            };
            let hbg = if dark {
                t.input.alpha(0.5)
            } else {
                t.accent
            };
            let pbg = if dark {
                t.input.alpha(0.6)
            } else {
                t.accent.alpha(0.85)
            };
            let bdr = if dark { t.input } else { t.border };
            (bg, hbg, pbg, bdr, Some(t.accent_foreground), true)
        }
        ButtonVariant::Secondary => (
            t.secondary,
            t.secondary.alpha(0.8),
            t.secondary.alpha(0.72),
            Color::TRANSPARENT,
            None,
            false,
        ),
        ButtonVariant::Ghost => {
            let hbg = if dark {
                t.accent.alpha(0.5)
            } else {
                t.accent
            };
            let pbg = if dark {
                t.accent.alpha(0.65)
            } else {
                t.accent.alpha(0.85)
            };
            (
                Color::TRANSPARENT,
                hbg,
                pbg,
                Color::TRANSPARENT,
                Some(t.accent_foreground),
                false,
            )
        }
        ButtonVariant::Link => (
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            None,
            false,
        ),
    };

    let mut btn = row()
        .role("button")
        .center()
        .radius(r)
        .fill(fill)
        .unselectable();

    // Size metrics matching `buttonVariants.variants.size`
    btn = match props.size {
        ButtonSize::Default => {
            let px = if props.has_svg { 12.0 } else { 16.0 };
            btn.h(36.0).px(px).py(8.0).gap(8.0)
        }
        ButtonSize::Xs => {
            let px = if props.has_svg { 6.0 } else { 8.0 };
            btn.h(24.0).px(px).gap(4.0)
        }
        ButtonSize::Sm => {
            let px = if props.has_svg { 10.0 } else { 12.0 };
            btn.h(32.0).px(px).gap(6.0)
        }
        ButtonSize::Lg => {
            let px = if props.has_svg { 16.0 } else { 24.0 };
            btn.h(40.0).px(px).gap(8.0)
        }
        ButtonSize::Icon => btn.size(36.0, 36.0),
        ButtonSize::IconXs => btn.size(24.0, 24.0),
        ButtonSize::IconSm => btn.size(32.0, 32.0),
        ButtonSize::IconLg => btn.size(40.0, 40.0),
    };

    // Border + shadow-xs for outline, or aria-invalid border
    if props.invalid {
        btn = btn.border(1.0, t.destructive);
    } else if is_outline {
        btn = btn.border(1.0, border_color).box_shadow(shadow_xs());
    }

    // Focus-visible ring: 3px ring-ring/50 (or destructive/20..40 for destructive/invalid)
    let ring_color = if props.variant == ButtonVariant::Destructive || props.invalid {
        t.destructive.alpha(if dark { 0.4 } else { 0.2 })
    } else {
        control_ring_color(t, dark, false)
    };
    btn = btn
        .focus_border(if props.invalid { t.destructive } else { t.ring })
        .focus_ring(3.0, 0.0, ring_color);

    if props.invalid {
        btn = btn.invalid(true);
    }

    if let Some(key) = props.key {
        btn = btn.key(key);
    }
    if let Some(label) = props.a11y_label {
        btn = btn.label(label);
    }

    if props.disabled {
        btn = btn.disabled(true).cursor(Cursor::Default);
    } else {
        btn = btn
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_group();
        if props.variant != ButtonVariant::Link {
            btn = btn.hover_fill(hover_fill).press_fill(press_fill);
        }
        if props.default_button {
            btn = btn.default_button();
        }
    }

    // Attach children
    let is_link = props.variant == ButtonVariant::Link;
    match content.into() {
        ButtonContent::Text(s) => {
            let mut label_el = text(s.clone()).font(font).color(ink);
            if !props.disabled
                && let Some(hi) = hover_ink
            {
                label_el = label_el.group_color(hi);
            }
            if is_link && !props.disabled && !s.is_empty() {
                // `underline-offset-4 hover:underline` without triggering a view commit on hover.
                let wrap = el()
                    .child(label_el)
                    .child(
                        el().pin(Some(0.0), None, Some(0.0), Some(0.0))
                            .h(1.0)
                            .fill(t.primary)
                            .group_opacity(0.0, 1.0)
                            .a11y_hidden(),
                    );
                btn = btn.child(wrap);
            } else {
                btn = btn.child(label_el);
            }
        }
        ButtonContent::El(child) | ButtonContent::Icon(child) => {
            btn = btn.child(child);
        }
        ButtonContent::IconText { icon, text: label } => {
            let mut label_el = text(label).font(font).color(ink);
            if !props.disabled
                && let Some(hi) = hover_ink
            {
                label_el = label_el.group_color(hi);
            }
            btn = btn.child(icon).child(label_el);
        }
        ButtonContent::Children(children) => {
            btn = btn.children(children);
        }
    }

    if props.disabled {
        btn = btn.dim(0.5);
    }

    btn
}
