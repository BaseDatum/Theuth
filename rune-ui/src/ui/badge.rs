//! Shadcn `Badge` primitive ported from `crates/desktop/ui/src/components/ui/badge.tsx`.
//!
//! # Public API
//!
//! - `pub enum BadgeVariant { Default, Secondary, Destructive, Outline, Ghost, Link }`
//! - `pub enum BadgeContent { Text(String), El(El), Children(Vec<El>) }`
//!   (implements `From<&str>`, `From<String>`, `From<El>`, `From<Vec<El>>`)
//! - `pub struct BadgeProps` (builder with `.variant`, `.interactive`, `.invalid`, `.key`)
//! - `pub fn badge(cx: &Cx<State>, content: impl Into<BadgeContent>, variant: BadgeVariant) -> El`
//! - `pub fn badge_with(cx: &Cx<State>, content: impl Into<BadgeContent>, props: BadgeProps) -> El`
//! - `pub fn badge_text_color(t: &Tok, variant: BadgeVariant) -> Color`

use rune::{Color, Cursor, Cx, El, el, row, text};

use crate::app::State;
use crate::theme::{Tok, tok};
use crate::ui::{control_ring_color, text_xs_medium};

/// Visual variants matching `badgeVariants` in `badge.tsx`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BadgeVariant {
    #[default]
    Default,
    Secondary,
    Destructive,
    Outline,
    Ghost,
    Link,
}

/// Content accepted by [`badge`] and [`badge_with`].
pub enum BadgeContent {
    Text(String),
    El(El),
    Children(Vec<El>),
}

impl From<&str> for BadgeContent {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}

impl From<String> for BadgeContent {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}

impl From<El> for BadgeContent {
    fn from(e: El) -> Self {
        Self::El(e)
    }
}

impl From<Vec<El>> for BadgeContent {
    fn from(v: Vec<El>) -> Self {
        Self::Children(v)
    }
}

/// Full configuration for [`badge_with`].
#[derive(Clone, Debug, Default)]
pub struct BadgeProps {
    pub key: Option<String>,
    pub variant: BadgeVariant,
    /// Enables hover/focus styles matching `[a&]:hover:*` when the badge acts as a link or button.
    pub interactive: bool,
    pub invalid: bool,
}

impl BadgeProps {
    pub fn new(variant: BadgeVariant) -> Self {
        Self {
            variant,
            ..Self::default()
        }
    }

    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    pub fn variant(mut self, variant: BadgeVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }
}

/// Returns the foreground ink colour for a `BadgeVariant`.
#[inline]
pub fn badge_text_color(t: &Tok, variant: BadgeVariant) -> Color {
    match variant {
        BadgeVariant::Default | BadgeVariant::Destructive => t.primary_foreground,
        BadgeVariant::Secondary => t.secondary_foreground,
        BadgeVariant::Outline | BadgeVariant::Ghost => t.foreground,
        BadgeVariant::Link => t.primary,
    }
}

/// Renders a shadcn `Badge` with the given `variant`.
pub fn badge(
    cx: &Cx<State>,
    content: impl Into<BadgeContent>,
    variant: BadgeVariant,
) -> El {
    badge_with(cx, content, BadgeProps::new(variant))
}

/// Renders a shadcn `Badge` with full [`BadgeProps`].
pub fn badge_with(
    cx: &Cx<State>,
    content: impl Into<BadgeContent>,
    props: BadgeProps,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);
    let ink = badge_text_color(t, props.variant);

    let (fill, border_color, hover_fill, hover_ink) = match props.variant {
        BadgeVariant::Default => (t.primary, Color::TRANSPARENT, t.primary.alpha(0.9), None),
        BadgeVariant::Secondary => (
            t.secondary,
            Color::TRANSPARENT,
            t.secondary.alpha(0.9),
            None,
        ),
        BadgeVariant::Destructive => (
            t.destructive,
            Color::TRANSPARENT,
            t.destructive.alpha(0.9),
            None,
        ),
        BadgeVariant::Outline => (
            Color::TRANSPARENT,
            t.border,
            t.accent,
            Some(t.accent_foreground),
        ),
        BadgeVariant::Ghost => (
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            t.accent,
            Some(t.accent_foreground),
        ),
        BadgeVariant::Link => (Color::TRANSPARENT, Color::TRANSPARENT, Color::TRANSPARENT, None),
    };

    // inline-flex w-fit shrink-0 items-center justify-center gap-1 overflow-hidden rounded-full
    // border border-transparent px-2 py-0.5 text-xs font-medium whitespace-nowrap
    let mut b = row()
        .w_fit()
        .center()
        .gap(4.0)
        .px(8.0)
        .py(2.0)
        .radius(9999.0)
        .clip_rounded(9999.0)
        .fill(fill)
        .border(1.0, if props.invalid { t.destructive } else { border_color });

    if let Some(key) = props.key {
        b = b.key(key);
    }
    if props.invalid {
        b = b.invalid(true);
    }

    if props.interactive {
        let ring_color = if props.variant == BadgeVariant::Destructive || props.invalid {
            t.destructive.alpha(if dark { 0.4 } else { 0.2 })
        } else {
            control_ring_color(t, dark, false)
        };
        b = b
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_group()
            .focus_border(if props.invalid { t.destructive } else { t.ring })
            .focus_ring(3.0, 0.0, ring_color);
        if props.variant != BadgeVariant::Link {
            b = b.hover_fill(hover_fill);
        }
    }

    match content.into() {
        BadgeContent::Text(s) => {
            let mut label_el = text(s.clone()).font(text_xs_medium()).color(ink);
            if props.interactive
                && let Some(hi) = hover_ink
            {
                label_el = label_el.group_color(hi);
            }
            if props.interactive && props.variant == BadgeVariant::Link && !s.is_empty() {
                let wrap = el()
                    .child(label_el)
                    .child(
                        el().pin(Some(0.0), None, Some(0.0), Some(0.0))
                            .h(1.0)
                            .fill(t.primary)
                            .group_opacity(0.0, 1.0)
                            .a11y_hidden(),
                    );
                b = b.child(wrap);
            } else {
                b = b.child(label_el);
            }
        }
        BadgeContent::El(child) => {
            b = b.child(child);
        }
        BadgeContent::Children(children) => {
            b = b.children(children);
        }
    }

    b
}
