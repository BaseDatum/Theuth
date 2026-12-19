//! Shadcn `ResponsivePopover` primitive (desktop behaviour) ported from
//! `crates/desktop/ui/src/components/ui/responsive-popover.tsx`.
//!
//! On desktop (`>= 768px`), `ResponsivePopover` renders a portaled `Popover` with defaults
//! `side = Top`, `align = Start`, `side_offset = 8.0`, `collision_padding = 8.0`, and
//! `aria-label = title`.
//!
//! # Public API
//!
//! - `pub struct ResponsivePopoverProps` (builder with `.title`, `.side`, `.align`,
//!   `.side_offset`, `.collision_padding`, `.width`, `.max_width`, `.max_height`, `.padding`,
//!   `.modal`, `.wire_trigger_toggle`, `.on_close`)
//! - `pub fn responsive_popover(s: &State, cx: &Cx<State>, key: impl Into<String>, title: impl Into<String>, trigger: El, content: El) -> El`
//! - `pub fn responsive_popover_with(cx: &Cx<State>, key: impl Into<String>, open: bool, trigger: El, content: El, props: ResponsivePopoverProps) -> El`

use std::rc::Rc;

use rune::{Align, Cx, El, Side, Tx};

use crate::app::State;
use crate::ui::popover::{PopoverAnchor, PopoverProps, popover_with};

/// Configuration for [`responsive_popover_with`] matching `ResponsivePopoverProps` on desktop.
pub struct ResponsivePopoverProps {
    /// Accessible title (`aria-label`) for the popover surface.
    pub title: String,
    pub side: Side,
    pub align: Align,
    pub side_offset: f32,
    pub collision_padding: f32,
    /// Optional fixed width (`Some(288.0)` by default, matching `PopoverContent`'s `w-72`; `None` hugs content).
    pub width: Option<f32>,
    pub max_width: Option<f32>,
    pub max_height: Option<f32>,
    /// Content padding (`16.0` = `p-4` by default; pass `0.0` for `p-0`).
    pub padding: f32,
    pub modal: bool,
    pub wire_trigger_toggle: bool,
    pub on_close: Option<Rc<dyn Fn(&mut State, &mut Tx)>>,
}

impl Default for ResponsivePopoverProps {
    fn default() -> Self {
        Self {
            title: String::new(),
            side: Side::Top,
            align: Align::Start,
            side_offset: 8.0,
            collision_padding: 8.0,
            width: Some(288.0),
            max_width: None,
            max_height: None,
            padding: 16.0,
            modal: false,
            wire_trigger_toggle: true,
            on_close: None,
        }
    }
}

impl ResponsivePopoverProps {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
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

    pub fn collision_padding(mut self, pad: f32) -> Self {
        self.collision_padding = pad;
        self
    }

    pub fn width(mut self, width: Option<f32>) -> Self {
        self.width = width;
        self
    }

    pub fn max_width(mut self, max_width: f32) -> Self {
        self.max_width = Some(max_width);
        self
    }

    pub fn max_height(mut self, max_height: f32) -> Self {
        self.max_height = Some(max_height);
        self
    }

    pub fn padding(mut self, padding: f32) -> Self {
        self.padding = padding;
        self
    }

    pub fn modal(mut self, modal: bool) -> Self {
        self.modal = modal;
        self
    }

    pub fn wire_trigger_toggle(mut self, wire: bool) -> Self {
        self.wire_trigger_toggle = wire;
        self
    }

    pub fn on_close(mut self, f: impl Fn(&mut State, &mut Tx) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

/// Renders a desktop `ResponsivePopover` reading open state from `s.ui.is_open(&key)`.
pub fn responsive_popover(
    s: &State,
    cx: &Cx<State>,
    key: impl Into<String>,
    title: impl Into<String>,
    trigger: El,
    content: El,
) -> El {
    let key = key.into();
    let open = s.ui.is_open(&key);
    responsive_popover_with(
        cx,
        key,
        open,
        trigger,
        content,
        ResponsivePopoverProps::new(title),
    )
}

/// Renders a desktop `ResponsivePopover` with explicit `open` state and [`ResponsivePopoverProps`].
pub fn responsive_popover_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    open: bool,
    trigger: El,
    content: El,
    props: ResponsivePopoverProps,
) -> El {
    let pop = PopoverProps {
        side: props.side,
        align: props.align,
        side_offset: props.side_offset,
        collision_padding: props.collision_padding,
        width: props.width,
        max_width: props.max_width,
        max_height: props.max_height,
        padding: props.padding,
        radius: None,
        modal: props.modal,
        a11y_label: (!props.title.is_empty()).then_some(props.title),
        anchor: PopoverAnchor::Trigger,
        wire_trigger_toggle: props.wire_trigger_toggle,
        on_close: props.on_close,
    };
    popover_with(cx, key, open, trigger, content, pop)
}
