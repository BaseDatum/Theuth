//! Shadcn `Switch` primitive ported from `crates/desktop/ui/src/components/ui/switch.tsx`.
//!
//! # Public API
//!
//! - `pub enum SwitchSize { Default, Sm }`
//! - `pub struct SwitchProps` (builder with `.size`, `.disabled`, `.a11y_label`, `.described_by`)
//! - `pub fn switch(cx: &Cx<State>, key: impl Into<String>, checked: bool) -> El`
//! - `pub fn switch_with(cx: &Cx<State>, key: impl Into<String>, checked: bool, props: SwitchProps) -> El`

use rune::{Color, Cursor, Cx, El, Spring, el};

use crate::app::State;
use crate::theme::tok;
use crate::ui::{control_ring_color, shadow_xs};

/// Size variants matching `Switch` in `switch.tsx` (`default`: 32 × 18.4 px, `sm`: 24 × 14 px).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SwitchSize {
    #[default]
    Default,
    Sm,
}

/// Full configuration for [`switch_with`].
#[derive(Clone, Debug, Default)]
pub struct SwitchProps {
    pub size: SwitchSize,
    pub disabled: bool,
    pub a11y_label: Option<String>,
    pub described_by: Option<String>,
}

impl SwitchProps {
    pub fn size(mut self, size: SwitchSize) -> Self {
        self.size = size;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }

    pub fn described_by(mut self, key: impl Into<String>) -> Self {
        self.described_by = Some(key.into());
        self
    }
}

/// Renders a shadcn `Switch` (`role="switch"`, default size).
///
/// Chain `.on_press(|s: &mut State| ...)` directly on the returned `El` to toggle state.
pub fn switch(cx: &Cx<State>, key: impl Into<String>, checked: bool) -> El {
    switch_with(cx, key, checked, SwitchProps::default())
}

/// Renders a shadcn `Switch` with full [`SwitchProps`].
///
/// Exact Tailwind metrics from `switch.tsx`:
/// - `default`: `h-[1.15rem]` (18.4 px) × `w-8` (32 px), thumb `size-4` (16 px),
///   checked `translate-x-[calc(100%-2px)]` (14 px travel inside 1 px border)
/// - `sm`: `h-3.5` (14 px) × `w-6` (24 px), thumb `size-3` (12 px),
///   checked `translate-x-[calc(100%-2px)]` (10 px travel inside 1 px border)
pub fn switch_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    checked: bool,
    props: SwitchProps,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);

    let (track_w, track_h, thumb_d) = match props.size {
        SwitchSize::Default => (32.0_f32, 18.4_f32, 16.0_f32),
        SwitchSize::Sm => (24.0_f32, 14.0_f32, 12.0_f32),
    };

    // Inside the 1px transparent border:
    // unchecked: x = 1.0 (translate-x-0)
    // checked:   x = 1.0 + (thumb_d - 2.0) = track_w - 1.0 - thumb_d
    let thumb_x = if checked {
        (track_w - 1.0 - thumb_d).max(1.0)
    } else {
        1.0
    };
    let thumb_y = ((track_h - thumb_d) * 0.5).max(0.0);

    let track_fill = if checked {
        t.primary
    } else if dark {
        t.input.alpha(0.8)
    } else {
        t.input
    };

    let thumb_fill = if dark {
        if checked {
            t.primary_foreground
        } else {
            t.foreground
        }
    } else {
        t.background
    };

    let spring = Spring::new(0.18, 0.0);

    let thumb = el()
        .key("thumb")
        .size(thumb_d, thumb_d)
        .absolute(thumb_x, thumb_y)
        .radius(9999.0)
        .fill(thumb_fill)
        .motion(spring)
        .a11y_hidden();

    let mut root = el()
        .key(key.into())
        .role("switch")
        .checked(checked)
        .size(track_w, track_h)
        .radius(9999.0)
        .fill(track_fill)
        .border(1.0, Color::TRANSPARENT)
        .box_shadow(shadow_xs())
        .focus_border(t.ring)
        .focus_ring(3.0, 0.0, control_ring_color(t, dark, false))
        .motion(spring)
        .child(thumb);

    if let Some(label) = props.a11y_label {
        root = root.label(label);
    }
    if let Some(desc) = props.described_by {
        root = root.described_by(desc);
    }

    if props.disabled {
        root = root.disabled(true).cursor(Cursor::NotAllowed).dim(0.5);
    } else {
        root = root
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer);
    }

    root
}
