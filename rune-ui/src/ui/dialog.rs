//! Shadcn `Dialog` primitive ported from `crates/desktop/ui/src/components/ui/dialog.tsx`.
//!
//! # Public API
//!
//! - `pub struct DialogProps` (builder with `.max_width`, `.max_height`, `.padding`, `.gap`,
//!   `.show_close_button`, `.close_on_outside_click`, `.trigger_key`, `.title_key`,
//!   `.description_key`, `.a11y_label`, `.on_close`)
//! - `pub struct DialogFooterProps` (builder with `.show_close_button`, `.close_dialog_key`, `.on_close`)
//! - `pub fn dialog(cx: &Cx<State>, key: impl Into<String>, open: bool, content: El) -> El`
//! - `pub fn dialog_with(cx: &Cx<State>, key: impl Into<String>, open: bool, content: El, props: DialogProps) -> El`
//! - `pub fn dialog_header(children: Vec<El>) -> El`
//! - `pub fn dialog_title(cx: &Cx<State>, key: Option<&str>, title: impl Into<String>) -> El`
//! - `pub fn dialog_description(cx: &Cx<State>, key: Option<&str>, desc: impl Into<String>) -> El`
//! - `pub fn dialog_footer(cx: &Cx<State>, children: Vec<El>, props: DialogFooterProps) -> El`

use std::rc::Rc;

use rune::{Cursor, Cx, El, EscapeBand, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::tok;
use crate::ui::button::{ButtonSize, ButtonVariant, button};
use crate::ui::{
    OVERLAY_MODALS, apply_shadow_lg, dialog_transition, overlay_fade_transition, radius_lg,
    radius_xs, scrim_color, text_lg_leading_none_semibold, text_sm,
};

/// Full configuration for [`dialog_with`].
pub struct DialogProps {
    /// Maximum dialog width (`512.0` = Tailwind `sm:max-w-lg` by default; clamped to `100vw - 2rem`).
    pub max_width: f32,
    /// Optional explicit max height override (defaults to `100dvh - 1.5rem` = `window_h - 24`).
    pub max_height: Option<f32>,
    /// Dialog inner padding (`24.0` = Tailwind `p-6` by default; pass `0.0` for `p-0`).
    pub padding: f32,
    /// Vertical gap between dialog children (`16.0` = Tailwind `gap-4` by default).
    pub gap: f32,
    /// Renders the top-right `X` close button (`true` by default, matching `dialog.tsx`).
    pub show_close_button: bool,
    /// Clicking the dimmed overlay backdrop closes the dialog (`true` by default).
    pub close_on_outside_click: bool,
    /// Key of the trigger control that opened the dialog, for automatic focus return on close.
    pub trigger_key: Option<String>,
    /// Key of the `DialogTitle` element (`aria-labelledby`).
    pub title_key: Option<String>,
    /// Key of the `DialogDescription` element (`aria-describedby`).
    pub description_key: Option<String>,
    /// Fallback `aria-label` when no `title_key` is provided.
    pub a11y_label: Option<String>,
    /// Optional callback invoked when the dialog closes (Escape, backdrop click, or X button),
    /// in addition to calling `s.ui.close(&key)`.
    pub on_close: Option<Rc<dyn Fn(&mut State, &mut Tx)>>,
}

impl Default for DialogProps {
    fn default() -> Self {
        Self {
            max_width: 512.0, // Tailwind sm:max-w-lg (32rem)
            max_height: None,
            padding: 24.0, // Tailwind p-6
            gap: 16.0,     // Tailwind gap-4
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

impl DialogProps {
    pub fn max_width(mut self, w: f32) -> Self {
        self.max_width = w;
        self
    }

    pub fn max_height(mut self, h: f32) -> Self {
        self.max_height = Some(h);
        self
    }

    pub fn padding(mut self, p: f32) -> Self {
        self.padding = p;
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

/// Configuration for [`dialog_footer`].
#[derive(Default)]
pub struct DialogFooterProps {
    /// Mirrors `DialogFooter showCloseButton` (renders an `Outline` "Close" button).
    pub show_close_button: bool,
    /// Dialog key to close in `s.ui` when the built-in Close button is pressed.
    pub close_dialog_key: Option<String>,
    /// Optional custom close handler for the built-in Close button.
    pub on_close: Option<Rc<dyn Fn(&mut State, &mut Tx)>>,
}

impl DialogFooterProps {
    pub fn show_close_button(mut self, show: bool) -> Self {
        self.show_close_button = show;
        self
    }

    pub fn close_dialog_key(mut self, key: impl Into<String>) -> Self {
        self.close_dialog_key = Some(key.into());
        self
    }

    pub fn on_close(mut self, f: impl Fn(&mut State, &mut Tx) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

/// Renders a portaled modal shadcn `Dialog` when `open` is `true` (empty zero-size host when closed).
///
/// Handles focus trapping, background inertness, Escape dismiss, outside-click dismiss, and
/// fade + scale(0.95) entrance/exit transitions via Rune's modal & portal primitives.
pub fn dialog(cx: &Cx<State>, key: impl Into<String>, open: bool, content: El) -> El {
    dialog_with(cx, key, open, content, DialogProps::default())
}

/// Renders a portaled modal shadcn `Dialog` with full [`DialogProps`].
pub fn dialog_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    open: bool,
    content: El,
    props: DialogProps,
) -> El {
    let key = key.into();
    let host = el().key(format!("{key}/host")).size(0.0, 0.0);
    if !open {
        return host;
    }

    let t = tok(cx);
    let (win_w, win_h) = cx.window_size();
    let avail_w = (win_w - 32.0).max(200.0); // max-w-[calc(100%-2rem)]
    let dialog_w = props.max_width.min(avail_w);
    let max_h = props
        .max_height
        .unwrap_or_else(|| (win_h - 24.0).max(160.0)); // max-h-[calc(100dvh-1.5rem)]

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

    // Scrollable inner body when dialog content exceeds max-h
    let body = col()
        .key(format!("{key}/body"))
        .w_full()
        .min_h(0.0)
        .max_h(max_h)
        .padding(props.padding)
        .gap(props.gap)
        .scroll(ScrollSpec::default())
        .child(content);

    // DialogContent: rounded-lg border bg-background shadow-lg outline-none
    let mut panel = col()
        .key(format!("{key}/content"))
        .role("dialog")
        .w(dialog_w)
        .max_w(avail_w)
        .max_h(max_h)
        .radius(radius_lg(t))
        .fill(t.background)
        .border(1.0, t.border)
        .no_focus_ring()
        .escape_band(EscapeBand::MODAL)
        .modal_tx(props.close_on_outside_click, make_close())
        .on_escape(make_close())
        .transition(dialog_transition())
        .child(body);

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
        // absolute top-4 right-4 rounded-xs opacity-70 hover:opacity-100 focus:ring-2 focus:ring-ring focus:ring-offset-2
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

    // DialogOverlay: fixed inset-0 z-50 bg-black/50
    let overlay = el()
        .key(format!("{key}/overlay"))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(scrim_color())
        .transition(overlay_fade_transition())
        .child(panel);

    host.portal(OVERLAY_MODALS, overlay)
}

/// Renders `DialogHeader` (`flex flex-col gap-2 text-left`).
pub fn dialog_header(children: Vec<El>) -> El {
    col().w_full().gap(8.0).children(children)
}

/// Renders `DialogTitle` (`text-lg leading-none font-semibold`, `role="heading"`, `level=2`).
pub fn dialog_title(cx: &Cx<State>, key: Option<&str>, title: impl Into<String>) -> El {
    let t = tok(cx);
    let mut e = text(title.into())
        .role("heading")
        .level(2)
        .font(text_lg_leading_none_semibold())
        .color(t.foreground)
        .wrap();
    if let Some(k) = key {
        e = e.key(k);
    }
    e
}

/// Renders `DialogDescription` (`text-sm text-muted-foreground`).
pub fn dialog_description(cx: &Cx<State>, key: Option<&str>, desc: impl Into<String>) -> El {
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

/// Renders `DialogFooter` (`flex flex-row justify-end gap-2`, desktop layout).
pub fn dialog_footer(cx: &Cx<State>, children: Vec<El>, props: DialogFooterProps) -> El {
    let mut footer = row().w_full().items_center().justify_end().gap(8.0).children(children);

    if props.show_close_button {
        let k = props.close_dialog_key;
        let cb = props.on_close;
        let close_btn = button(cx, "Close", ButtonVariant::Outline, ButtonSize::Default).on_press(
            move |s: &mut State, tx: &mut Tx| {
                if let Some(ref k) = k {
                    s.ui.close(k);
                }
                if let Some(ref cb) = cb {
                    cb(s, tx);
                }
            },
        );
        footer = footer.child(close_btn);
    }

    footer
}
