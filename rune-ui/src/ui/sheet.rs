//! Shadcn `Sheet` primitive ported from `crates/desktop/ui/src/components/ui/sheet.tsx`.
//!
//! # Public API
//!
//! - `pub enum SheetSide { Top, Right, Bottom, Left }`
//! - `pub struct SheetProps` (builder with `.side`, `.width`, `.max_height`, `.gap`,
//!   `.show_close_button`, `.close_on_outside_click`, `.trigger_key`, `.title_key`,
//!   `.description_key`, `.a11y_label`, `.on_close`)
//! - `pub fn sheet(cx: &Cx<State>, key: impl Into<String>, open: bool, side: SheetSide, content: El) -> El`
//! - `pub fn sheet_with(cx: &Cx<State>, key: impl Into<String>, open: bool, content: El, props: SheetProps) -> El`
//! - `pub fn sheet_header(children: Vec<El>) -> El`
//! - `pub fn sheet_footer(children: Vec<El>) -> El`
//! - `pub fn sheet_title(cx: &Cx<State>, key: Option<&str>, title: impl Into<String>) -> El`
//! - `pub fn sheet_description(cx: &Cx<State>, key: Option<&str>, desc: impl Into<String>) -> El`

use std::rc::Rc;

use rune::{
    Curve, Cursor, Cx, Easing, Edge, El, EscapeBand, Transition, Tx, col, el, spacer, text,
};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::ui::{
    OVERLAY_MODALS, apply_shadow_lg, overlay_fade_transition, radius_xs, scrim_color,
    text_base_semibold, text_sm,
};

/// Edge from which the sheet slides in (`sheet.tsx`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SheetSide {
    Top,
    #[default]
    Right,
    Bottom,
    Left,
}

/// Full configuration for [`sheet_with`].
pub struct SheetProps {
    pub side: SheetSide,
    /// Panel width for `Left`/`Right` sheets (`384.0` = Tailwind `sm:max-w-sm` by default).
    pub width: f32,
    /// Optional max height for `Top`/`Bottom` sheets.
    pub max_height: Option<f32>,
    /// Gap between sheet children (`16.0` = Tailwind `gap-4` by default).
    pub gap: f32,
    /// Renders the top-right `X` close button (`true` by default).
    pub show_close_button: bool,
    pub close_on_outside_click: bool,
    pub trigger_key: Option<String>,
    pub title_key: Option<String>,
    pub description_key: Option<String>,
    pub a11y_label: Option<String>,
    pub on_close: Option<Rc<dyn Fn(&mut State, &mut Tx)>>,
}

impl Default for SheetProps {
    fn default() -> Self {
        Self {
            side: SheetSide::Right,
            width: 384.0, // Tailwind sm:max-w-sm (24rem)
            max_height: None,
            gap: 16.0, // Tailwind gap-4
            show_close_button: true,
            close_on_outside_click: true,
            trigger_key: None,
            title_key: None,
            description_key: None,
            a11y_label: None,
            on_close: None,
        }
    }
}

impl SheetProps {
    pub fn side(mut self, side: SheetSide) -> Self {
        self.side = side;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub fn max_height(mut self, h: f32) -> Self {
        self.max_height = Some(h);
        self
    }

    pub fn gap(mut self, g: f32) -> Self {
        self.gap = g;
        self
    }

    pub fn show_close_button(mut self, show: bool) -> Self {
        self.show_close_button = show;
        self
    }

    pub fn close_on_outside_click(mut self, close: bool) -> Self {
        self.close_on_outside_click = close;
        self
    }

    pub fn trigger_key(mut self, key: impl Into<String>) -> Self {
        self.trigger_key = Some(key.into());
        self
    }

    pub fn title_key(mut self, key: impl Into<String>) -> Self {
        self.title_key = Some(key.into());
        self
    }

    pub fn description_key(mut self, key: impl Into<String>) -> Self {
        self.description_key = Some(key.into());
        self
    }

    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }

    pub fn on_close(mut self, f: impl Fn(&mut State, &mut Tx) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

/// Renders a portaled modal shadcn `Sheet` sliding from `side` when `open` is `true`.
pub fn sheet(
    cx: &Cx<State>,
    key: impl Into<String>,
    open: bool,
    side: SheetSide,
    content: El,
) -> El {
    sheet_with(cx, key, open, content, SheetProps::default().side(side))
}

/// Renders a portaled modal shadcn `Sheet` with full [`SheetProps`].
///
/// Exact Tailwind classes from `sheet.tsx`:
/// - `SheetOverlay`: `fixed inset-0 z-50 bg-black/50 fade-in-0/fade-out-0`
/// - `SheetContent`: `fixed z-50 flex flex-col gap-4 bg-background shadow-lg`
///   with `duration-500` open / `duration-300` close edge slide and directional 1px border.
pub fn sheet_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    open: bool,
    content: El,
    props: SheetProps,
) -> El {
    let key = key.into();
    let host = el().key(format!("{key}/host")).size(0.0, 0.0);
    if !open {
        return host;
    }

    let t = tok(cx);
    let (win_w, win_h) = cx.window_size();

    let close_key = key.clone();
    let on_close = props.on_close.clone();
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

    let (edge, border_sides) = match props.side {
        SheetSide::Right => (Edge::Trailing, [0.0, 0.0, 0.0, 1.0]), // border-l
        SheetSide::Left => (Edge::Leading, [0.0, 1.0, 0.0, 0.0]),   // border-r
        SheetSide::Top => (Edge::Top, [0.0, 0.0, 1.0, 0.0]),        // border-b
        SheetSide::Bottom => (Edge::Bottom, [1.0, 0.0, 0.0, 0.0]),  // border-t
    };

    let mut panel = col()
        .key(format!("{key}/content"))
        .role("dialog")
        .min_h(0.0)
        .gap(props.gap)
        .fill(t.background)
        .border_sides(border_sides, t.border)
        .no_focus_ring()
        .escape_band(EscapeBand::MODAL)
        .modal_tx(props.close_on_outside_click, make_close())
        .on_escape(make_close())
        .transition(Transition::move_edge(edge))
        .transition_motion(
            Curve::tween(0.5, Easing::EASE_IN_OUT),
            Curve::tween(0.3, Easing::EASE_IN_OUT),
        )
        .child(content);

    panel = match props.side {
        SheetSide::Right => panel
            .pin(None, Some(0.0), Some(0.0), Some(0.0))
            .w(props.width.min(win_w))
            .h_full(),
        SheetSide::Left => panel
            .pin(Some(0.0), Some(0.0), None, Some(0.0))
            .w(props.width.min(win_w))
            .h_full(),
        SheetSide::Top => {
            let p = panel.pin(Some(0.0), Some(0.0), Some(0.0), None).w_full();
            if let Some(mh) = props.max_height {
                p.max_h(mh.min(win_h))
            } else {
                p.max_h(win_h)
            }
        }
        SheetSide::Bottom => {
            let p = panel.pin(Some(0.0), None, Some(0.0), Some(0.0)).w_full();
            if let Some(mh) = props.max_height {
                p.max_h(mh.min(win_h))
            } else {
                p.max_h(win_h)
            }
        }
    };

    panel = apply_shadow_lg(panel);

    if let Some(tk) = props.trigger_key {
        panel = panel.focus_return(tk);
    }
    if let Some(title_k) = props.title_key {
        panel = panel.labelled_by(title_k);
    }
    if let Some(desc_k) = props.description_key {
        panel = panel.described_by(desc_k);
    }
    if let Some(lbl) = props.a11y_label {
        panel = panel.label(lbl);
    }

    if props.show_close_button {
        let close_btn = el()
            .key(format!("{key}/close"))
            .role("button")
            .label("Close")
            .pin(None, Some(16.0), Some(16.0), None)
            .size(20.0, 20.0)
            .center()
            .radius(radius_xs())
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_group()
            .focus_ring(2.0, 2.0, t.ring)
            .on_press(make_close())
            .child(
                el().center()
                    .group_opacity(0.7, 1.0)
                    .child(icons::x(16.0, t.foreground)),
            );
        panel = panel.child(close_btn);
    }

    let overlay = el()
        .key(format!("{key}/overlay"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(scrim_color())
        .transition(overlay_fade_transition())
        .child(panel);

    host.portal(OVERLAY_MODALS, overlay)
}

/// Renders `SheetHeader` (`flex flex-col gap-1.5 p-4`).
pub fn sheet_header(children: Vec<El>) -> El {
    col().w_full().gap(6.0).padding(16.0).children(children)
}

/// Renders `SheetFooter` (`mt-auto flex flex-col gap-2 p-4`).
///
/// Includes a leading spacer to push itself to the bottom of the sheet column when placed as a
/// direct child of a full-height sheet.
pub fn sheet_footer(children: Vec<El>) -> El {
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(spacer())
        .child(col().w_full().gap(8.0).padding(16.0).children(children))
}

/// Renders `SheetTitle` (`font-semibold text-foreground`, `role="heading"`, `level=2`).
pub fn sheet_title(cx: &Cx<State>, key: Option<&str>, title: impl Into<String>) -> El {
    let t = tok(cx);
    let mut e = text(title.into())
        .role("heading")
        .level(2)
        .font(text_base_semibold())
        .color(t.foreground)
        .wrap();
    if let Some(k) = key {
        e = e.key(k);
    }
    e
}

/// Renders `SheetDescription` (`text-sm text-muted-foreground`).
pub fn sheet_description(cx: &Cx<State>, key: Option<&str>, desc: impl Into<String>) -> El {
    let t = tok(cx);
    let mut e = text(desc.into())
        .font(text_sm())
        .color(t.muted_foreground)
        .wrap();
    if let Some(k) = key {
        e = e.key(k);
    }
    e
}
