//! Shadcn `Separator` primitive ported from `crates/desktop/ui/src/components/ui/separator.tsx`.
//!
//! # Public API
//!
//! - `pub enum SeparatorOrientation { Horizontal, Vertical }`
//! - `pub struct SeparatorProps` (builder with `.orientation`, `.decorative`, `.key`)
//! - `pub fn separator(cx: &Cx<State>, orientation: SeparatorOrientation) -> El`
//! - `pub fn separator_with(cx: &Cx<State>, props: SeparatorProps) -> El`

use rune::{Cx, El, Orientation, el};

use crate::app::State;
use crate::theme::tok;

/// Orientation matching `SeparatorPrimitive.Root` in `separator.tsx`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SeparatorOrientation {
    #[default]
    Horizontal,
    Vertical,
}

/// Configuration for [`separator_with`].
#[derive(Clone, Debug)]
pub struct SeparatorProps {
    pub key: Option<String>,
    pub orientation: SeparatorOrientation,
    /// When `true` (default, matching `separator.tsx`), hidden from the accessibility tree.
    pub decorative: bool,
}

impl Default for SeparatorProps {
    fn default() -> Self {
        Self {
            key: None,
            orientation: SeparatorOrientation::Horizontal,
            decorative: true,
        }
    }
}

impl SeparatorProps {
    pub fn new(orientation: SeparatorOrientation) -> Self {
        Self {
            orientation,
            ..Self::default()
        }
    }

    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    pub fn orientation(mut self, orientation: SeparatorOrientation) -> Self {
        self.orientation = orientation;
        self
    }

    pub fn decorative(mut self, decorative: bool) -> Self {
        self.decorative = decorative;
        self
    }
}

/// Renders a decorative 1px shadcn `Separator` (`bg-border`).
pub fn separator(cx: &Cx<State>, orientation: SeparatorOrientation) -> El {
    separator_with(cx, SeparatorProps::new(orientation))
}

/// Renders a shadcn `Separator` with full [`SeparatorProps`].
pub fn separator_with(cx: &Cx<State>, props: SeparatorProps) -> El {
    let t = tok(cx);
    let mut sep = match props.orientation {
        SeparatorOrientation::Horizontal => el().w_full().h(1.0).fill(t.border),
        SeparatorOrientation::Vertical => el().w(1.0).h_full().fill(t.border),
    };

    if let Some(key) = props.key {
        sep = sep.key(key);
    }

    if props.decorative {
        sep = sep.a11y_hidden();
    } else {
        sep = sep.role("separator").orientation(match props.orientation {
            SeparatorOrientation::Horizontal => Orientation::Horizontal,
            SeparatorOrientation::Vertical => Orientation::Vertical,
        });
    }

    sep
}
