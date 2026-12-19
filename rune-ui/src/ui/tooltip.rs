//! Shadcn `Tooltip` primitive ported from `crates/desktop/ui/src/components/ui/tooltip.tsx`.
//!
//! # Public API
//!
//! - `pub struct TooltipOptions` (builder with `.side`, `.side_offset`, `.delay_secs`,
//!   `.force_open`, `.when_truncated`, `.keys`)
//! - `pub fn tooltip_look(cx: &Cx<State>) -> HelpLook`
//! - `pub fn tooltip(trigger: El, text_content: impl Into<String>) -> El`
//! - `pub fn tooltip_with(trigger: El, text_content: impl Into<String>, opts: TooltipOptions) -> El`
//! - `pub fn tooltip_rich(s: &State, cx: &Cx<State>, key: impl Into<String>, trigger: El, content: El, opts: TooltipOptions) -> El`

use std::time::Duration;

use rune::{
    Align, Color, Cx, El, EscapeBand, HelpKey, HelpLook, Side, Spring, SpringPair, Transition, Tx,
    col,
};

use crate::app::State;
use crate::theme::tok;
use crate::ui::{OVERLAY_TOOLTIPS, radius_md, text_xs};

/// Placement and timing options matching `TooltipProvider` / `TooltipContent` in `tooltip.tsx`.
#[derive(Clone, Debug)]
pub struct TooltipOptions {
    /// Preferred side of the trigger (Radix default: `Side::Top`).
    pub side: Side,
    /// Offset in points from the trigger (`sideOffset`, shadcn default: `0.0`).
    pub side_offset: f32,
    /// Hover delay in seconds (`TooltipProvider delayDuration`, shadcn/theuth default: `0.0`).
    pub delay_secs: f64,
    /// Keeps the tooltip visible regardless of pointer state (e.g. "Copied!" feedback).
    pub force_open: bool,
    /// Shows only when the trigger text is truncated.
    pub when_truncated: bool,
    /// Optional shortcut keycaps appended after the tooltip label.
    pub keys: Vec<String>,
}

impl Default for TooltipOptions {
    fn default() -> Self {
        Self {
            side: Side::Top,
            side_offset: 0.0,
            delay_secs: 0.0,
            force_open: false,
            when_truncated: false,
            keys: Vec::new(),
        }
    }
}

impl TooltipOptions {
    pub fn side(mut self, side: Side) -> Self {
        self.side = side;
        self
    }

    pub fn side_offset(mut self, offset: f32) -> Self {
        self.side_offset = offset;
        self
    }

    pub fn delay_secs(mut self, secs: f64) -> Self {
        self.delay_secs = secs.max(0.0);
        self
    }

    pub fn force_open(mut self, open: bool) -> Self {
        self.force_open = open;
        self
    }

    pub fn when_truncated(mut self, only_when_truncated: bool) -> Self {
        self.when_truncated = only_when_truncated;
        self
    }

    pub fn keys<I, S>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.keys = keys.into_iter().map(Into::into).collect();
        self
    }
}

/// Builds Rune's [`HelpLook`] matching `TooltipContent` in `tooltip.tsx`:
/// `rounded-md bg-foreground px-3 py-1.5 text-xs text-background` + 5 px pointer arrow +
/// `delayDuration = 0`, `on_focus(true)`, `fade-in-0 zoom-in-95` / `fade-out-0 zoom-out-95`.
///
/// Installed on `cx` by [`crate::ui::configure_cx`].
pub fn tooltip_look(cx: &Cx<State>) -> HelpLook {
    let dark = cx.system_dark();
    let t = tok(cx);
    HelpLook::system(dark)
        .fill(t.foreground)
        .ink(t.background)
        .ring(0.0, Color::TRANSPARENT)
        .radius(radius_md(t))
        .padding(12.0, 6.0)
        .font(text_xs())
        .max_width(Some(320.0))
        .gap(0.0)
        .arrow(5.0)
        .margin(8.0)
        .side(Side::Top)
        .delay(0.0)
        .skip_delay(0.3)
        .on_focus(true)
        .fade(0.15, 0.10, 0.95)
        .keycap_icon(HelpKey::modifier_icon)
}

/// Attaches a zero-commit shadcn `Tooltip` to `trigger` using Rune's native [`El::help`] layer.
///
/// Opens above the trigger with 0 ms delay (matching `TooltipProvider delayDuration={0}`),
/// opens on keyboard focus, flips automatically on collision, and renders above every surface.
pub fn tooltip(trigger: El, text_content: impl Into<String>) -> El {
    tooltip_with(trigger, text_content, TooltipOptions::default())
}

/// Attaches a shadcn `Tooltip` with custom [`TooltipOptions`] (side, delay, shortcut keycaps,
/// forced open, or truncation-only display).
pub fn tooltip_with(
    trigger: El,
    text_content: impl Into<String>,
    opts: TooltipOptions,
) -> El {
    let text_content = text_content.into();
    if text_content.is_empty() {
        return trigger;
    }

    let mut el = if opts.when_truncated {
        trigger.help_when_truncated(text_content)
    } else {
        trigger.help(text_content)
    };

    if !opts.keys.is_empty() {
        el = el.help_keys(opts.keys);
    }

    el = el
        .help_side(opts.side)
        .help_delay(opts.delay_secs);

    if opts.force_open {
        el = el.help_open(true);
    }

    el
}

/// Portaled rich-content `Tooltip` for cases where tooltip content is an arbitrary `El` subtree
/// rather than plain text.
///
/// Tracks open state in `s.ui` keyed by `key`, respects hover delay and keyboard focus, closes
/// on `Escape` (`EscapeBand::TOOLTIP`), and flips/clamps within the viewport via `El::anchored`.
pub fn tooltip_rich(
    s: &State,
    cx: &Cx<State>,
    key: impl Into<String>,
    trigger: El,
    content: El,
    opts: TooltipOptions,
) -> El {
    let key = key.into();
    let trigger_key = format!("{key}/trigger");
    let content_key = format!("{key}/content");
    let open = opts.force_open || s.ui.is_tooltip_open(&key);

    let hover_key = key.clone();
    let focus_key = key.clone();
    let mut trig = trigger
        .key(trigger_key.clone())
        .hover_delays(Duration::from_secs_f64(opts.delay_secs), Duration::ZERO)
        .on_hover_change(move |st: &mut State, inside: bool, tx: &mut Tx| {
            if st.ui.is_tooltip_open(&hover_key) == inside {
                tx.live_only();
                return;
            }
            st.ui.set_tooltip_open(hover_key.clone(), inside);
        })
        .on_focus_change(move |st: &mut State, focused: bool, tx: &mut Tx| {
            let next = focused && tx.focus_visible();
            if st.ui.is_tooltip_open(&focus_key) == next {
                tx.live_only();
                return;
            }
            st.ui.set_tooltip_open(focus_key.clone(), next);
        });

    if open {
        let t = tok(cx);
        let esc_key = key.clone();
        let (dx, dy) = match opts.side {
            Side::Bottom => (0.0, -8.0),
            Side::Top => (0.0, 8.0),
            Side::Left => (8.0, 0.0),
            Side::Right => (-8.0, 0.0),
        };
        let transition = Transition::asymmetric(
            Transition::scale(0.95).combined(Transition::offset(dx, dy)),
            Transition::scale(0.95),
        )
        .springs(SpringPair::new(
            Spring::new(0.15, 0.0),
            Spring::new(0.10, 0.0),
        ));

        let surface = col()
            .key(content_key)
            .role("tooltip")
            .w_fit()
            .max_w(320.0)
            .px(12.0)
            .py(6.0)
            .radius(radius_md(t))
            .fill(t.foreground)
            .inert()
            .anchored(trigger_key, opts.side, Align::Center, opts.side_offset + 6.0)
            .anchored_margin(8.0)
            .anchored_round()
            .escape_band(EscapeBand::TOOLTIP)
            .on_escape(move |st: &mut State, tx: &mut Tx| {
                if !st.ui.is_tooltip_open(&esc_key) {
                    tx.live_only();
                    return;
                }
                st.ui.set_tooltip_open(esc_key.clone(), false);
            })
            .transition(transition)
            .child(content);

        trig = trig.portal(OVERLAY_TOOLTIPS, surface);
    }

    trig
}
