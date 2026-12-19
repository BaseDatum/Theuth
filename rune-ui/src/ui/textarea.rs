//! Shadcn `Textarea` primitive ported from `crates/desktop/ui/src/components/ui/textarea.tsx`.
//!
//! # Public API
//!
//! - `pub struct TextareaProps` (builder with `.placeholder`, `.one_line`, `.plain`,
//!   `.return_inserts_newline`, `.min_height`, `.max_height`, `.disabled`, `.read_only`,
//!   `.invalid`, `.autofocus`, `.a11y_label`, `.described_by`, `.max_len`)
//! - `pub fn textarea(cx: &Cx<State>, key: impl Into<String>, edit: &TextEdit, on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static) -> El`
//! - `pub fn textarea_with(cx: &Cx<State>, key: impl Into<String>, edit: &TextEdit, props: TextareaProps) -> El`
//! - `pub fn textarea_scroll_box(cx: &Cx<State>, key: impl Into<String>, field: El, props: &TextareaProps) -> El`

use rune::{Color, Cursor, Cx, El, ScrollSpec, TextEdit, col, text_input};

use crate::app::State;
use crate::theme::tok;
use crate::ui::{control_ring_color, radius_md, shadow_xs, text_sm};

/// Full configuration for [`textarea_with`] and [`textarea_scroll_box`].
#[derive(Clone, Debug)]
pub struct TextareaProps {
    pub placeholder: Option<String>,
    /// Matches `textarea.tsx`'s `oneLine`: `min-h-8` (32 px), `max-h-[200px]`, `py-[5px]` (desktop).
    pub one_line: bool,
    /// Strips outer border/background/shadow/ring (for borderless composer embeds).
    pub plain: bool,
    /// When `true` (default, matching HTML `<textarea>`), plain Return inserts `\n` and
    /// `Cmd/Ctrl+Return` submits. Set `false` for chat composers where plain Return submits.
    pub return_inserts_newline: bool,
    pub min_height: Option<f32>,
    pub max_height: Option<f32>,
    pub disabled: bool,
    pub read_only: bool,
    pub invalid: bool,
    pub autofocus: bool,
    pub a11y_label: Option<String>,
    pub described_by: Option<String>,
    pub max_len: Option<usize>,
}

impl Default for TextareaProps {
    fn default() -> Self {
        Self {
            placeholder: None,
            one_line: false,
            plain: false,
            return_inserts_newline: true,
            min_height: None,
            max_height: None,
            disabled: false,
            read_only: false,
            invalid: false,
            autofocus: false,
            a11y_label: None,
            described_by: None,
            max_len: None,
        }
    }
}

impl TextareaProps {
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn one_line(mut self, one_line: bool) -> Self {
        self.one_line = one_line;
        self
    }

    pub fn plain(mut self, plain: bool) -> Self {
        self.plain = plain;
        self
    }

    pub fn return_inserts_newline(mut self, inserts_newline: bool) -> Self {
        self.return_inserts_newline = inserts_newline;
        self
    }

    pub fn min_height(mut self, h: f32) -> Self {
        self.min_height = Some(h);
        self
    }

    pub fn max_height(mut self, h: f32) -> Self {
        self.max_height = Some(h);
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

    pub fn max_len(mut self, max_len: usize) -> Self {
        self.max_len = Some(max_len);
        self
    }
}

/// Renders a controlled shadcn multi-line `Textarea` bound to `edit` via `on_edit`.
pub fn textarea(
    cx: &Cx<State>,
    key: impl Into<String>,
    edit: &TextEdit,
    on_edit: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static,
) -> El {
    textarea_with(cx, key, edit, TextareaProps::default()).on_edit(on_edit)
}

/// Renders the styled shadcn `Textarea` `text_input` element directly so callers can chain
/// `.on_edit(..)`, `.on_input_change(..)`, `.on_submit(..)`, and `.on_input_key(..)`.
///
/// Exact Tailwind metrics from `textarea.tsx`:
/// - default: `min-h-16` (64 px) `w-full rounded-md border border-input bg-transparent
///   dark:bg-input/30 px-3 py-2 text-sm shadow-xs`
/// - `one_line`: `min-h-8` (32 px) `max-h-[200px]` `py-[5px]` (`[overflow-wrap:anywhere]`)
///
/// For bounded vertical scrolling inside a card/composer, attach edit handlers to the returned
/// `El` and wrap it with [`textarea_scroll_box`] (or `rune::auto_grow`).
pub fn textarea_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    edit: &TextEdit,
    props: TextareaProps,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);

    let min_h = props
        .min_height
        .unwrap_or(if props.one_line { 32.0 } else { 64.0 });
    let py = if props.one_line { 5.0 } else { 8.0 };

    let mut field = text_input(edit, text_sm())
        .key(key.into())
        .w_full()
        .min_w(0.0)
        .min_h(min_h)
        .shrink()
        .return_inserts_newline(props.return_inserts_newline)
        .reveal_caret_on_focus(true)
        .color(t.foreground)
        .caret(t.foreground, t.primary.alpha(0.25));

    if props.one_line {
        field = field.wrap_anywhere();
    }

    if !props.plain {
        let bg = if dark {
            t.input.alpha(0.3)
        } else {
            Color::TRANSPARENT
        };
        let border_color = if props.invalid { t.destructive } else { t.input };
        let focus_border = if props.invalid { t.destructive } else { t.ring };
        let ring_color = control_ring_color(t, dark, props.invalid);

        field = field
            .px(12.0)
            .py(py)
            .radius(radius_md(t))
            .fill(bg)
            .border(1.0, border_color)
            .box_shadow(shadow_xs())
            .focus_border(focus_border)
            .focus_ring(3.0, 0.0, ring_color)
            .focus_ring_always();
    } else {
        field = field.no_focus_ring();
    }

    if let Some(max_h) = props
        .max_height
        .or(if props.one_line { Some(200.0) } else { None })
    {
        field = field.max_h(max_h);
    }

    if let Some(ph) = props.placeholder {
        field = field.placeholder(ph, t.muted_foreground);
    }
    if let Some(label) = props.a11y_label {
        field = field.label(label);
    }
    if let Some(desc) = props.described_by {
        field = field.described_by(desc);
    }
    if let Some(max_len) = props.max_len {
        field = field.max_len(max_len);
    }
    if props.invalid {
        field = field.invalid(true);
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

/// Wraps a borderless `textarea_with(..., props.plain(true))` field inside a styled, vertically
/// scrolling shadcn textarea box whose focus ring illuminates via `:focus-within`.
///
/// Use this when you need `max_height` scrolling with the shadcn border + focus ring staying
/// stationary around the scroll viewport.
pub fn textarea_scroll_box(
    cx: &Cx<State>,
    key: impl Into<String>,
    field: El,
    props: &TextareaProps,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);

    let min_h = props
        .min_height
        .unwrap_or(if props.one_line { 32.0 } else { 64.0 });
    let max_h = props
        .max_height
        .unwrap_or(if props.one_line { 200.0 } else { 320.0 });
    let py = if props.one_line { 5.0 } else { 8.0 };

    let bg = if dark {
        t.input.alpha(0.3)
    } else {
        Color::TRANSPARENT
    };
    let border_color = if props.invalid { t.destructive } else { t.input };
    let ring_color = control_ring_color(t, dark, props.invalid);

    let scroll = col()
        .key(format!("{}/scroll", key.into()))
        .w_full()
        .min_h(min_h)
        .max_h(max_h)
        .px(12.0)
        .py(py)
        .scroll(ScrollSpec::default())
        .child(field);

    let mut box_el = col()
        .w_full()
        .min_w(0.0)
        .shrink()
        .radius(radius_md(t))
        .fill(bg)
        .border(1.0, border_color)
        .box_shadow(shadow_xs())
        .focus_within_ring(3.0, 0.0, ring_color)
        .child(scroll);

    if props.disabled {
        box_el = box_el.dim(0.5);
    }

    box_el
}
