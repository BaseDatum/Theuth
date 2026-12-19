//! Shadcn `Input` primitive ported from `crates/desktop/ui/src/components/ui/input.tsx`.
//!
//! # Public API
//!
//! - `pub struct InputProps` (builder with `.placeholder`, `.disabled`, `.read_only`, `.invalid`,
//!   `.secure`, `.autofocus`, `.a11y_label`, `.described_by`, `.input_mode`, `.max_len`)
//! - `pub fn input(cx: &Cx<State>, key: impl Into<String>, edit: &TextEdit, on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static) -> El`
//! - `pub fn input_with(cx: &Cx<State>, key: impl Into<String>, edit: &TextEdit, props: InputProps) -> El`

use rune::{Align, Color, Cursor, Cx, El, InputMode, TextEdit, text_input};

use crate::app::State;
use crate::theme::tok;
use crate::ui::{control_ring_color, radius_md, shadow_xs, text_sm};

/// Full configuration for [`input_with`].
#[derive(Clone, Debug, Default)]
pub struct InputProps {
    pub placeholder: Option<String>,
    pub disabled: bool,
    pub read_only: bool,
    pub invalid: bool,
    pub secure: bool,
    pub autofocus: bool,
    pub a11y_label: Option<String>,
    pub described_by: Option<String>,
    pub input_mode: Option<InputMode>,
    pub max_len: Option<usize>,
}

impl InputProps {
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub fn secure(mut self, secure: bool) -> Self {
        self.secure = secure;
        self
    }

    pub fn autofocus(mut self, autofocus: bool) -> Self {
        self.autofocus = autofocus;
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

    pub fn input_mode(mut self, mode: InputMode) -> Self {
        self.input_mode = Some(mode);
        self
    }

    pub fn max_len(mut self, max_len: usize) -> Self {
        self.max_len = Some(max_len);
        self
    }
}

/// Renders a controlled shadcn single-line `Input` bound to `edit` via `on_edit`.
///
/// Chain `.placeholder(..)`, `.on_input_change(..)`, `.on_submit(..)`, `.autofocus()` etc. on the returned `El`.
pub fn input(
    cx: &Cx<State>,
    key: impl Into<String>,
    edit: &TextEdit,
    on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static,
) -> El {
    input_with(cx, key, edit, InputProps::default()).on_edit(on_edit)
}

/// Renders a shadcn single-line `Input` with full [`InputProps`].
///
/// Exact Tailwind metrics from `input.tsx`:
/// `h-9` (36 px) `w-full min-w-0 rounded-md border border-input bg-transparent dark:bg-input/30
/// px-3 py-1 text-sm shadow-xs focus-visible:border-ring focus-visible:ring-[3px] focus-visible:ring-ring/50`.
///
/// Chain `.on_edit(|s: &mut State| &mut s.field)` (and optional `.on_input_change`, `.on_submit`,
/// `.on_input_key`) directly on the returned `El`.
pub fn input_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    edit: &TextEdit,
    props: InputProps,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);

    let bg = if dark {
        t.input.alpha(0.3)
    } else {
        Color::TRANSPARENT
    };
    let border_color = if props.invalid { t.destructive } else { t.input };
    let focus_border = if props.invalid { t.destructive } else { t.ring };
    let ring_color = control_ring_color(t, dark, props.invalid);

    let mut field = text_input(edit, text_sm())
        .key(key.into())
        .single_line()
        .align_y(Align::Center)
        .h(36.0)
        .w_full()
        .min_w(0.0)
        .shrink()
        .px(12.0)
        .py(4.0)
        .radius(radius_md(t))
        .fill(bg)
        .border(1.0, border_color)
        .box_shadow(shadow_xs())
        .color(t.foreground)
        .caret(t.foreground, t.primary.alpha(0.25))
        .focus_border(focus_border)
        .focus_ring(3.0, 0.0, ring_color)
        .focus_ring_always();

    if let Some(ph) = props.placeholder {
        field = field.placeholder(ph, t.muted_foreground);
    }
    if let Some(label) = props.a11y_label {
        field = field.label(label);
    }
    if let Some(desc) = props.described_by {
        field = field.described_by(desc);
    }
    if let Some(mode) = props.input_mode {
        field = field.input_mode(mode);
    }
    if let Some(max_len) = props.max_len {
        field = field.max_len(max_len);
    }
    if props.invalid {
        field = field.invalid(true);
    }
    if props.secure {
        field = field.secure();
    }
    if props.read_only {
        field = field.read_only(true);
    }
    if props.autofocus && !props.disabled {
        field = field.autofocus();
    }
    if props.disabled {
        field = field.disabled(true).cursor(Cursor::NotAllowed).dim(0.5);
    }

    field
}
