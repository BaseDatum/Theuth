//! Shadcn `Select` primitive ported from `crates/desktop/ui/src/components/ui/select.tsx`.
//!
//! # Public API
//!
//! - `pub enum SelectSize { Default, Sm }`
//! - `pub struct SelectOption` (`value`, `label`, `disabled`, `leading`)
//! - `pub enum SelectEntry { Option(SelectOption), Label(String), Separator }`
//! - `pub struct SelectProps` (builder with `.size`, `.placeholder`, `.disabled`, `.invalid`,
//!   `.width`, `.min_popup_width`, `.max_popup_height`, `.side`, `.align`, `.side_offset`,
//!   `.a11y_label`)
//! - `pub fn select(s: &State, cx: &Cx<State>, key: impl Into<String>, value: Option<&str>, options: Vec<SelectOption>, on_change: impl Fn(&mut State, String, &mut Tx) + 'static) -> El`
//! - `pub fn select_with(s: &State, cx: &Cx<State>, key: impl Into<String>, value: Option<&str>, entries: Vec<SelectEntry>, props: SelectProps, on_change: impl Fn(&mut State, String, &mut Tx) + 'static) -> El`
//! - `pub fn select_label(cx: &Cx<State>, title: impl Into<String>) -> El`
//! - `pub fn select_separator(cx: &Cx<State>) -> El`

use std::rc::Rc;

use rune::{
    Align, Color, Cursor, Cx, El, EscapeBand, FocusGroupAxis, HasPopup, Key, KeyEvent, Orientation,
    ScrollSpec, Side, Tx, col, el, row, text,
};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::ui::{
    OVERLAY_POPOVERS, apply_shadow_md, control_ring_color, popover_transition, radius_md,
    radius_sm, shadow_xs, text_sm, text_xs,
};

/// Trigger size matching `SelectTrigger` in `select.tsx` (`default`: `h-9` 36 px, `sm`: `h-8` 32 px).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SelectSize {
    #[default]
    Default,
    Sm,
}

/// One selectable option inside a [`select`] / [`select_with`].
pub struct SelectOption {
    pub value: String,
    pub label: String,
    pub disabled: bool,
    pub leading: Option<El>,
}

impl SelectOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            disabled: false,
            leading: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn leading(mut self, icon: El) -> Self {
        self.leading = Some(icon);
        self
    }
}

/// Entry inside a `SelectContent` listbox.
pub enum SelectEntry {
    Option(SelectOption),
    Label(String),
    Separator,
}

impl From<SelectOption> for SelectEntry {
    fn from(opt: SelectOption) -> Self {
        Self::Option(opt)
    }
}

/// Full configuration for [`select_with`].
#[derive(Clone, Debug)]
pub struct SelectProps {
    pub size: SelectSize,
    pub placeholder: String,
    pub disabled: bool,
    pub invalid: bool,
    /// Optional explicit trigger width (`None` = `w-fit`).
    pub width: Option<f32>,
    /// Minimum popup width (`128.0` = `min-w-[8rem]` by default).
    pub min_popup_width: f32,
    pub max_popup_height: Option<f32>,
    pub side: Side,
    pub align: Align,
    pub side_offset: f32,
    pub a11y_label: Option<String>,
}

impl Default for SelectProps {
    fn default() -> Self {
        Self {
            size: SelectSize::Default,
            placeholder: String::new(),
            disabled: false,
            invalid: false,
            width: None,
            min_popup_width: 128.0, // min-w-[8rem]
            max_popup_height: None,
            side: Side::Bottom,
            align: Align::Start,
            side_offset: 4.0,
            a11y_label: None,
        }
    }
}

impl SelectProps {
    pub fn size(mut self, size: SelectSize) -> Self {
        self.size = size;
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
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

    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }

    pub fn min_popup_width(mut self, w: f32) -> Self {
        self.min_popup_width = w;
        self
    }

    pub fn max_popup_height(mut self, h: f32) -> Self {
        self.max_popup_height = Some(h);
        self
    }

    pub fn side(mut self, side: Side) -> Self {
        self.side = side;
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    pub fn side_offset(mut self, offset: f32) -> Self {
        self.side_offset = offset;
        self
    }

    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }
}

/// Renders a shadcn `Select` with default [`SelectProps`].
pub fn select(
    s: &State,
    cx: &Cx<State>,
    key: impl Into<String>,
    value: Option<&str>,
    options: Vec<SelectOption>,
    on_change: impl Fn(&mut State, String, &mut Tx) + 'static,
) -> El {
    let entries = options.into_iter().map(SelectEntry::Option).collect();
    select_with(s, cx, key, value, entries, SelectProps::default(), on_change)
}

/// Renders a shadcn `Select` (`SelectTrigger` + portaled `SelectContent` listbox) with full
/// [`SelectProps`].
///
/// Exact Tailwind metrics from `select.tsx`:
/// - `SelectTrigger`: `h-9` (36 px) / `h-8` (32 px), `px-3 py-2 gap-2 rounded-md border border-input
///   bg-transparent dark:bg-input/30 dark:hover:bg-input/50 text-sm shadow-xs`, trailing chevron
/// - `SelectContent`: `min-w-[8rem] rounded-md border bg-popover text-popover-foreground shadow-md p-1`
/// - `SelectItem`: `py-1.5 pr-8 pl-2 text-sm rounded-sm`, trailing check indicator at `right-2`
pub fn select_with(
    s: &State,
    cx: &Cx<State>,
    key: impl Into<String>,
    value: Option<&str>,
    entries: Vec<SelectEntry>,
    props: SelectProps,
    on_change: impl Fn(&mut State, String, &mut Tx) + 'static,
) -> El {
    let dark = cx.system_dark();
    let t = tok(cx);
    let key = key.into();
    let trigger_key = format!("{key}/trigger");
    let content_key = format!("{key}/content");
    let open = !props.disabled && s.ui.is_open(&key);

    // Resolve display label from the currently selected option.
    let selected_label: Option<&str> = value.and_then(|v| {
        entries.iter().find_map(|e| match e {
            SelectEntry::Option(opt) if opt.value == v => Some(opt.label.as_str()),
            _ => None,
        })
    });
    let is_placeholder = selected_label.is_none();
    let display_text = selected_label
        .map(str::to_owned)
        .unwrap_or_else(|| props.placeholder.clone());

    let h = match props.size {
        SelectSize::Default => 36.0, // h-9
        SelectSize::Sm => 32.0,      // h-8
    };
    let bg = if dark {
        t.input.alpha(0.3)
    } else {
        Color::TRANSPARENT
    };
    let hover_bg = if dark {
        t.input.alpha(0.5)
    } else {
        Color::TRANSPARENT
    };
    let border_color = if props.invalid { t.destructive } else { t.input };
    let focus_border = if props.invalid { t.destructive } else { t.ring };
    let ring_color = control_ring_color(t, dark, props.invalid);

    let mut trigger = row()
        .key(trigger_key.clone())
        .role("combobox")
        .has_popup(HasPopup::Listbox)
        .expanded(open)
        .controls(content_key.clone())
        .h(h)
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .justify_between()
        .radius(radius_md(t))
        .fill(bg)
        .border(1.0, border_color)
        .box_shadow(shadow_xs())
        .focus_border(focus_border)
        .focus_ring(3.0, 0.0, ring_color)
        .unselectable();

    if let Some(w) = props.width {
        trigger = trigger.w(w);
    } else {
        trigger = trigger.w_fit();
    }
    if let Some(lbl) = props.a11y_label.clone() {
        trigger = trigger.label(lbl);
    }
    if props.invalid {
        trigger = trigger.invalid(true);
    }

    trigger = trigger
        .child(
            text(display_text)
                .font(text_sm())
                .color(if is_placeholder {
                    t.muted_foreground
                } else {
                    t.foreground
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(icons::chevron_down(16.0, t.muted_foreground.alpha(0.5)));

    if props.disabled {
        return trigger.disabled(true).cursor(Cursor::NotAllowed).dim(0.5);
    }

    let toggle_key = key.clone();
    let key_open = key.clone();
    trigger = trigger
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .hover_fill(hover_bg)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(toggle_key.clone());
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if !s.ui.is_open(&key_open) && matches!(ev.key, Key::Down | Key::Up) {
                s.ui.open(key_open.clone());
                true
            } else {
                false
            }
        });

    if !open {
        return trigger;
    }

    let (win_w, win_h) = cx.window_size();
    let max_w = (win_w - 16.0).max(128.0);
    let max_h = props
        .max_popup_height
        .unwrap_or_else(|| (win_h - 32.0).max(120.0));

    let on_change: Rc<dyn Fn(&mut State, String, &mut Tx)> = Rc::new(on_change);
    let mut rows = Vec::with_capacity(entries.len());

    for (idx, entry) in entries.into_iter().enumerate() {
        match entry {
            SelectEntry::Label(title) => rows.push(select_label(cx, title)),
            SelectEntry::Separator => rows.push(select_separator(cx)),
            SelectEntry::Option(opt) => {
                let is_selected = value == Some(opt.value.as_str());
                let opt_key = format!("{key}/opt/{idx}");
                let indicator = el()
                    .pin(None, None, Some(8.0), None)
                    .self_center()
                    .size(14.0, 14.0)
                    .center()
                    .a11y_hidden();
                let indicator = if is_selected {
                    indicator.child(icons::check(16.0, t.popover_foreground))
                } else {
                    indicator
                };

                let mut item = row()
                    .key(opt_key)
                    .role("option")
                    .label(opt.label.clone())
                    .focus_selected(is_selected)
                    .checked(is_selected)
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .pl(8.0)
                    .pr(32.0)
                    .py(6.0)
                    .radius(radius_sm(t))
                    .no_focus_ring()
                    .unselectable();

                if let Some(leading) = opt.leading {
                    item = item.child(leading);
                }

                item = item
                    .child(
                        text(opt.label)
                            .font(text_sm())
                            .color(t.popover_foreground)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(indicator);

                if opt.disabled {
                    item = item.disabled(true).cursor(Cursor::Default).dim(0.5);
                } else {
                    let cb = Rc::clone(&on_change);
                    let val = opt.value;
                    let k = key.clone();
                    item = item
                        .focusable(true)
                        .focus_highlight(t.accent)
                        .press_on_return()
                        .cursor(Cursor::Default)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            cb(s, val.clone(), tx);
                            s.ui.close(&k);
                        });
                }
                rows.push(item);
            }
        }
    }

    let close_key_modal = key.clone();
    let close_key_esc = key.clone();
    let viewport = col()
        .key(format!("{key}/viewport"))
        .w_full()
        .padding(4.0) // p-1
        .children(rows);

    let scroll = col()
        .key(format!("{key}/scroll"))
        .w_full()
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .child(viewport);

    let min_w = props
        .width
        .map_or(props.min_popup_width, |w| w.max(props.min_popup_width));

    let mut surface = col()
        .key(content_key)
        .role("listbox")
        .orientation(Orientation::Vertical)
        .focus_group()
        .focus_group_axis(FocusGroupAxis::Vertical)
        .focus_group_wrap(false)
        .no_focus_follows()
        .min_w(min_w)
        .max_w(max_w)
        .max_h(max_h)
        .min_h(0.0)
        .radius(radius_md(t))
        .fill(t.popover)
        .border(1.0, t.border)
        .no_focus_ring()
        .anchored_fit(
            trigger_key.clone(),
            props.side,
            props.align,
            props.side_offset,
        )
        .anchored_margin(8.0)
        .anchored_round()
        .escape_band(EscapeBand::POPOVER)
        .modal_tx(true, move |s: &mut State, _tx: &mut Tx| {
            s.ui.close(&close_key_modal);
        })
        .modal_wheel_outside(true)
        .on_escape(move |s: &mut State, _tx: &mut Tx| {
            s.ui.close(&close_key_esc);
        })
        .focus_return(trigger_key)
        .transition(popover_transition(props.side))
        .child(scroll);

    if let Some(lbl) = props.a11y_label {
        surface = surface.label(lbl);
    }
    surface = apply_shadow_md(surface);

    trigger.portal(OVERLAY_POPOVERS, surface)
}

/// Renders `SelectLabel` (`px-2 py-1.5 text-xs text-muted-foreground`).
pub fn select_label(cx: &Cx<State>, title: impl Into<String>) -> El {
    let t = tok(cx);
    row()
        .w_full()
        .px(8.0)
        .py(6.0)
        .child(text(title.into()).font(text_xs()).color(t.muted_foreground))
}

/// Renders `SelectSeparator` (`my-1 h-px bg-border`).
pub fn select_separator(cx: &Cx<State>) -> El {
    let t = tok(cx);
    el().w_full().my(4.0).h(1.0).fill(t.border).a11y_hidden()
}
