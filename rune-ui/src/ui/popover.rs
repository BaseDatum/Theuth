//! Shadcn `Popover` primitive ported from `crates/desktop/ui/src/components/ui/popover.tsx`.
//!
//! # Public API
//!
//! - `pub enum PopoverAnchor { Trigger, Key(String), Rect([f32; 4]) }`
//! - `pub struct PopoverProps` (builder with `.side`, `.align`, `.side_offset`,
//!   `.collision_padding`, `.width`, `.max_width`, `.max_height`, `.padding`, `.modal`,
//!   `.a11y_label`, `.anchor`, `.wire_trigger_toggle`, `.on_close`)
//! - `pub fn popover(s: &State, cx: &Cx<State>, key: impl Into<String>, trigger: El, content: El) -> El`
//! - `pub fn popover_with(cx: &Cx<State>, key: impl Into<String>, open: bool, trigger: El, content: El, props: PopoverProps) -> El`
//! - `pub fn popover_portal(cx: &Cx<State>, key: impl Into<String>, open: bool, content: El, props: PopoverProps) -> El`
//! - `pub fn popover_header(children: Vec<El>) -> El`
//! - `pub fn popover_title(cx: &Cx<State>, title: impl Into<String>) -> El`
//! - `pub fn popover_description(cx: &Cx<State>, desc: impl Into<String>) -> El`

use std::rc::Rc;

use rune::{Align, Cx, El, EscapeBand, HasPopup, Side, Tx, col, el, text};

use crate::app::State;
use crate::theme::tok;
use crate::ui::{
    OVERLAY_POPOVERS, apply_shadow_md, popover_transition, radius_md, text_sm, text_sm_medium,
};

/// Where the popover surface anchors itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum PopoverAnchor {
    /// Anchor to the trigger element (default Radix `PopoverTrigger`).
    #[default]
    Trigger,
    /// Anchor to another keyed element (Radix `PopoverAnchor`).
    Key(String),
    /// Anchor to an explicit window-point rect `[x, y, w, h]` (e.g. virtual ref / text caret).
    Rect([f32; 4]),
}

/// Full configuration for [`popover_with`] and [`popover_portal`].
pub struct PopoverProps {
    pub side: Side,
    pub align: Align,
    pub side_offset: f32,
    pub collision_padding: f32,
    /// Explicit width in points (`Some(288.0)` = Tailwind `w-72` by default; `None` hugs content).
    pub width: Option<f32>,
    /// Optional explicit max width (clamped inside `window_w - 2 * collision_padding`).
    pub max_width: Option<f32>,
    /// Optional explicit max height (also bounded by `El::anchored_fit`).
    pub max_height: Option<f32>,
    /// Content padding in points (`16.0` = Tailwind `p-4` by default; pass `0.0` for `p-0`).
    pub padding: f32,
    /// Optional explicit corner radius override (defaults to `radius_md(t)`).
    pub radius: Option<f32>,
    /// When `true` (Radix `<Popover modal>`), traps focus and makes the background inert.
    pub modal: bool,
    /// Accessible name (`aria-label`) on the popover dialog surface.
    pub a11y_label: Option<String>,
    /// Anchor target (defaults to the trigger element).
    pub anchor: PopoverAnchor,
    /// When `true` (default), chains an `on_press` onto the trigger that calls `s.ui.toggle(&key)`.
    /// Set `false` if the caller manages open state completely in its own trigger handler.
    pub wire_trigger_toggle: bool,
    /// Optional callback invoked when the popover dismisses (Escape or outside click), in addition
    /// to calling `s.ui.close(&key)`.
    pub on_close: Option<Rc<dyn Fn(&mut State, &mut Tx)>>,
}

impl Default for PopoverProps {
    fn default() -> Self {
        Self {
            side: Side::Bottom,
            align: Align::Center,
            side_offset: 4.0,
            collision_padding: 8.0,
            width: Some(288.0), // Tailwind w-72
            max_width: None,
            max_height: None,
            padding: 16.0, // Tailwind p-4
            radius: None,
            modal: false,
            a11y_label: None,
            anchor: PopoverAnchor::Trigger,
            wire_trigger_toggle: true,
            on_close: None,
        }
    }
}

impl PopoverProps {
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

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = Some(radius);
        self
    }

    pub fn modal(mut self, modal: bool) -> Self {
        self.modal = modal;
        self
    }

    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }

    pub fn anchor(mut self, anchor: PopoverAnchor) -> Self {
        self.anchor = anchor;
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

/// Renders a shadcn `Popover` reading open state from `s.ui.is_open(&key)`.
///
/// Clicking `trigger` toggles `s.ui.toggle(&key)`. Escape and outside clicks close it and return
/// focus to the trigger.
pub fn popover(
    s: &State,
    cx: &Cx<State>,
    key: impl Into<String>,
    trigger: El,
    content: El,
) -> El {
    let key = key.into();
    let open = s.ui.is_open(&key);
    popover_with(cx, key, open, trigger, content, PopoverProps::default())
}

/// Renders a shadcn `Popover` with explicit `open` state and full [`PopoverProps`].
///
/// Uses Rune's inline portal (`OVERLAY_POPOVERS`), `El::anchored_fit` (automatic side/align flip
/// + viewport clamping + available-room sizing), `EscapeBand::POPOVER`, focus return, and
/// Radix-style modal/non-modal outside-click dismissal.
pub fn popover_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    open: bool,
    trigger: El,
    content: El,
    props: PopoverProps,
) -> El {
    let key = key.into();
    let trigger_key = trigger
        .key_ref()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{key}/trigger"));
    let content_key = format!("{key}/content");

    let mut trig = trigger
        .key(trigger_key.clone())
        .has_popup(HasPopup::Dialog)
        .expanded(open)
        .controls(content_key.clone());

    if props.wire_trigger_toggle {
        let toggle_key = key.clone();
        trig = trig.chain_on_press(move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(toggle_key.clone());
        });
    }

    if !open {
        return trig;
    }

    let (scrim_opt, surface) =
        build_popover_layers(cx, &key, Some(&trigger_key), content_key, content, props);

    if let Some(scrim) = scrim_opt {
        trig = trig.portal(OVERLAY_POPOVERS, scrim);
    }
    trig.portal(OVERLAY_POPOVERS, surface)
}

/// Renders a triggerless portaled `Popover` anchored to `props.anchor` (`PopoverAnchor::Key` or
/// `PopoverAnchor::Rect`), such as `AttachPicker`'s virtual-ref popover.
///
/// Returns an empty zero-size host `El` that carries the portal while `open` is `true`.
pub fn popover_portal(
    cx: &Cx<State>,
    key: impl Into<String>,
    open: bool,
    content: El,
    props: PopoverProps,
) -> El {
    let key = key.into();
    let host = el().key(format!("{key}/host")).size(0.0, 0.0);
    if !open {
        return host;
    }
    let content_key = format!("{key}/content");
    let (scrim_opt, surface) =
        build_popover_layers(cx, &key, None, content_key, content, props);
    let mut host = host;
    if let Some(scrim) = scrim_opt {
        host = host.portal(OVERLAY_POPOVERS, scrim);
    }
    host.portal(OVERLAY_POPOVERS, surface)
}

fn build_popover_layers(
    cx: &Cx<State>,
    key: &str,
    trigger_key: Option<&str>,
    content_key: String,
    content: El,
    props: PopoverProps,
) -> (Option<El>, El) {
    let t = tok(cx);
    let (win_w, _) = cx.window_size();
    let vp_max_w = (win_w - 16.0).max(120.0);
    let max_w = props.max_width.map_or(vp_max_w, |m| m.min(vp_max_w));

    let close_key = key.to_owned();
    let on_close = props.on_close;
    let make_close = move || {
        let k = close_key.clone();
        let cb = on_close.clone();
        move |s: &mut State, tx: &mut Tx| {
            s.ui.close(&k);
            if let Some(cb) = &cb {
                cb(s, tx);
            }
        }
    };

    // z-50 w-72 max-w-[calc(100vw-1rem)] rounded-md border bg-popover p-4 text-popover-foreground shadow-md outline-hidden
    let mut surface = col()
        .key(content_key)
        .role("dialog")
        .min_h(0.0)
        .max_w(max_w)
        .radius(props.radius.unwrap_or_else(|| radius_md(t)))
        .fill(t.popover)
        .border(1.0, t.border)
        .no_focus_ring();

    if let Some(w) = props.width {
        surface = surface.w(w.min(max_w));
    }
    if let Some(mh) = props.max_height {
        surface = surface.max_h(mh);
    }
    if props.padding > 0.0 {
        surface = surface.padding(props.padding);
    }
    if let Some(label) = props.a11y_label {
        surface = surface.label(label);
    }

    surface = apply_shadow_md(surface)
        .transition(popover_transition(props.side))
        .escape_band(EscapeBand::POPOVER)
        .on_escape(make_close())
        .child(content);

    if let Some(tk) = trigger_key {
        surface = surface.focus_return(tk);
    }

    // Anchor placement with automatic collision flip, align flip, and viewport fit clamping
    let anchor_scope_key: Option<String> = match props.anchor {
        PopoverAnchor::Trigger => {
            if let Some(tk) = trigger_key {
                surface = surface
                    .anchored_fit(tk, props.side, props.align, props.side_offset)
                    .anchored_margin(props.collision_padding)
                    .anchored_round();
                Some(tk.to_owned())
            } else {
                None
            }
        }
        PopoverAnchor::Key(ref ak) => {
            surface = surface
                .anchored_fit(ak.clone(), props.side, props.align, props.side_offset)
                .anchored_margin(props.collision_padding)
                .anchored_round();
            Some(ak.clone())
        }
        PopoverAnchor::Rect(rect) => {
            surface = surface
                .anchored_rect_fit(rect, props.side, props.align, props.side_offset)
                .anchored_margin(props.collision_padding)
                .anchored_round();
            if let Some(tk) = trigger_key {
                surface = surface.anchored_scope(tk);
                Some(tk.to_owned())
            } else {
                None
            }
        }
    };

    let scrim_opt = if props.modal {
        surface = surface.modal_tx(true, make_close()).modal_wheel_outside(true);
        None
    } else {
        // Non-modal outside-press dismiss scrim: lets hover pass through and dismisses on click/wheel outside.
        let mut scrim = el()
            .key(format!("{key}/scrim"))
            .role("popover")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .hover_passes_below()
            .press_focuses_below()
            .wheel_dismiss_below(true)
            .on_background_press(make_close())
            .a11y_hidden();
        if let Some(ak) = anchor_scope_key {
            scrim = scrim.anchored_backdrop(ak);
        }
        Some(scrim)
    };

    (scrim_opt, surface)
}

/// Renders `PopoverHeader` (`flex flex-col gap-1 text-sm`).
pub fn popover_header(children: Vec<El>) -> El {
    col().w_full().gap(4.0).children(children)
}

/// Renders `PopoverTitle` (`font-medium text-sm`).
pub fn popover_title(cx: &Cx<State>, title: impl Into<String>) -> El {
    let t = tok(cx);
    text(title.into())
        .font(text_sm_medium())
        .color(t.popover_foreground)
        .wrap()
}

/// Renders `PopoverDescription` (`text-sm text-muted-foreground`).
pub fn popover_description(cx: &Cx<State>, desc: impl Into<String>) -> El {
    let t = tok(cx);
    text(desc.into())
        .font(text_sm())
        .color(t.muted_foreground)
        .wrap()
}
