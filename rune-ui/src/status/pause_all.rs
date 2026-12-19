//! `PauseAll` toggle chip & confirmation popover (`pause_all_get` / `pause_all_set` RPCs).
//!
//! Port of `crates/desktop/ui/src/components/status/PauseAll.tsx`:
//! - Hidden when engine reports `METHOD_NOT_FOUND` (`snap.missing`).
//! - Active (`paused == true`): amber/warning `Automation paused · Resume` chip (one-click resume,
//!   showing `set_by` + relative duration when paused, and error popover if resume fails).
//! - Unknown (`unknown == true`): `Pause state unknown` trigger opening Retry + Pause everything popover.
//! - Idle (`paused == false`): `Pause` trigger opening confirmation popover with destructive
//!   `Pause everything` button.
//!
//! Lane: `status-bar`.

#![allow(dead_code)]

use rune::{Align, Cursor, Cx, El, LoopSpec, Side, TextStyle, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::status::StatusPopover;
use crate::status::model::paused_when;
use crate::status::parts::{popover_error_banner, status_text_style};
use crate::status::store::{self, PauseAllSnapshot};
use crate::theme::{font, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::popover::{PopoverProps, popover_with};

const POPOVER_KEY: &str = "status/pause-all";

/// True when the status bar background should carry the 18% `share_amber` paused tint.
#[inline]
pub fn is_paused_tint(s: &State) -> bool {
    store::pause_all_snapshot(s).paused
}

/// Render the `PauseAll` chip and popover (frozen signature).
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let (win_w, _) = cx.window_size();
    let narrow = win_w < 900.0;
    view_opt(s, cx, narrow).unwrap_or_else(|| el().size(0.0, 0.0).a11y_hidden())
}

/// Render the `PauseAll` chip, returning `None` when the connected engine lacks pause-all support.
pub fn view_opt(s: &State, cx: &mut Cx<State>, narrow: bool) -> Option<El> {
    let snap = store::pause_all_snapshot(s);
    if snap.missing {
        return None;
    }
    if snap.paused {
        Some(render_paused_chip(s, cx, &snap, narrow))
    } else if snap.unknown {
        Some(render_unknown_chip(s, cx, &snap))
    } else {
        Some(render_idle_chip(s, cx, &snap))
    }
}

fn render_paused_chip(s: &State, cx: &Cx<State>, snap: &PauseAllSnapshot, narrow: bool) -> El {
    let t = tok(cx);
    let now = now_ms();
    let when = paused_when(snap.since_ms, now);
    let detail_line = match (&snap.set_by, when.is_empty()) {
        (Some(by), false) => format!("Paused by {by} · {when}"),
        (Some(by), true) => format!("Paused by {by}"),
        (None, false) => format!("Paused {when}"),
        (None, true) => "Automation paused across all machines".to_string(),
    };

    let has_err = snap.error.is_some();
    let open = has_err || s.status.active_popover == Some(StatusPopover::PauseAll);

    let mut children: Vec<El> = Vec::with_capacity(4);
    if snap.pending {
        let mut spin = icons::loader_circle(10.0, t.status_warning_fg);
        if !cx.system_reduced_motion() && !rune::is_headless() {
            spin = spin.looping(LoopSpec::rotation(1.0).essential(true));
        }
        children.push(spin.shrink_by(0.0).a11y_hidden());
    } else {
        children.push(
            icons::pause(10.0, t.status_warning_fg)
                .shrink_by(0.0)
                .a11y_hidden(),
        );
    }

    if !narrow {
        children.push(
            text("Automation paused")
                .font(status_text_style(weight::MEDIUM))
                .color(t.status_warning_fg)
                .unselectable(),
        );
        children.push(
            text("·")
                .font(status_text_style(weight::NORMAL))
                .color(t.status_warning_fg.alpha(0.65))
                .unselectable(),
        );
    }

    children.push(
        text(if snap.pending { "Resuming…" } else { "Resume" })
            .font(status_text_style(weight::SEMIBOLD))
            .color(t.status_warning_fg)
            .unselectable(),
    );

    let pending = snap.pending;
    let trigger = row()
        .key("status/pause-all-active")
        .role("button")
        .label(format!("{detail_line}. Click to resume automation"))
        .h(16.0)
        .px(6.0)
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .radius(3.0)
        .fill(t.share_amber.alpha(0.24))
        .border(1.0, t.share_amber.alpha(0.45))
        .hover_fill(t.share_amber.alpha(0.34))
        .press_fill(t.share_amber.alpha(0.42))
        .cursor(if pending {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if !pending {
                store::pause_all_set(s, false);
            }
        })
        .children(children);

    let content = if open {
        let mut body_children: Vec<El> = Vec::with_capacity(4);
        body_children.push(
            text("Automation paused")
                .font(TextStyle::new(12.5, weight::SEMIBOLD).lh(17.0).family(font::SANS))
                .color(t.popover_foreground)
                .w_full()
                .wrap(),
        );
        body_children.push(
            text(detail_line)
                .font(TextStyle::new(11.5, weight::NORMAL).lh(16.0).family(font::SANS))
                .color(t.muted_foreground)
                .w_full()
                .wrap(),
        );
        if let Some(err) = &snap.error {
            body_children.push(popover_error_banner(cx, err));
        }
        body_children.push(
            row()
                .w_full()
                .gap(6.0)
                .pt(4.0)
                .items_center()
                .child(spacer())
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text(if snap.pending {
                            "Resuming…".to_string()
                        } else {
                            "Resume automation".to_string()
                        }),
                        ButtonProps::default()
                            .variant(ButtonVariant::Default)
                            .size(ButtonSize::Xs)
                            .disabled(snap.pending)
                            .key("status/pause-all-resume-btn"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        store::pause_all_set(s, false);
                    }),
                ),
        );
        col().w_full().gap(6.0).children(body_children)
    } else {
        el()
    };

    popover_with(
        cx,
        POPOVER_KEY,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::End)
            .side_offset(6.0)
            .width(Some(272.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Automation paused")
            .on_close(|s, _tx| {
                store::pause_all_clear_error();
                store::close_all_status_popovers(s);
            }),
    )
}

fn render_unknown_chip(s: &State, cx: &Cx<State>, snap: &PauseAllSnapshot) -> El {
    let t = tok(cx);
    let open = s.status.active_popover == Some(StatusPopover::PauseAll);

    let mut icon_el = if snap.retrying {
        let mut sp = icons::loader_circle(10.0, t.warning);
        if !cx.system_reduced_motion() && !rune::is_headless() {
            sp = sp.looping(LoopSpec::rotation(1.0).essential(true));
        }
        sp
    } else {
        icons::pause(10.0, t.warning)
    };
    icon_el = icon_el.shrink_by(0.0).a11y_hidden();

    let label = if snap.retrying {
        "Checking pause…"
    } else {
        "Pause state unknown"
    };

    let trigger = row()
        .key("status/pause-all-unknown")
        .role("button")
        .label(label)
        .h(16.0)
        .px(5.0)
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .radius(3.0)
        .fill(if open {
            t.warning_bg
        } else {
            rune::Color::TRANSPARENT
        })
        .hover_fill(t.warning_bg)
        .press_fill(t.warning.alpha(0.22))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            store::toggle_popover(s, StatusPopover::PauseAll);
        })
        .child(icon_el)
        .child(
            text(label)
                .font(status_text_style(weight::MEDIUM))
                .color(t.warning)
                .unselectable(),
        );

    let content = if open {
        let mut body: Vec<El> = Vec::with_capacity(4);
        body.push(
            text("Pause state unknown")
                .font(TextStyle::new(12.5, weight::SEMIBOLD).lh(17.0).family(font::SANS))
                .color(t.popover_foreground)
                .w_full()
                .wrap(),
        );
        body.push(
            text("Couldn't read whether agent automation is paused on this engine. Retry or pause everything anyway.")
                .font(TextStyle::new(11.5, weight::NORMAL).lh(16.0).family(font::SANS))
                .color(t.muted_foreground)
                .w_full()
                .wrap(),
        );
        if let Some(err) = &snap.error {
            body.push(popover_error_banner(cx, err));
        }
        body.push(
            row()
                .w_full()
                .gap(6.0)
                .pt(4.0)
                .items_center()
                .child(spacer())
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text(if snap.retrying {
                            "Checking…".to_string()
                        } else {
                            "Retry".to_string()
                        }),
                        ButtonProps::default()
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .disabled(snap.retrying)
                            .key("status/pause-all-retry"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        store::pause_all_retry(s);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text(if snap.pending {
                            "Pausing…".to_string()
                        } else {
                            "Pause everything".to_string()
                        }),
                        ButtonProps::default()
                            .variant(ButtonVariant::Destructive)
                            .size(ButtonSize::Xs)
                            .disabled(snap.pending)
                            .key("status/pause-all-confirm-unknown"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        store::pause_all_set(s, true);
                    }),
                ),
        );
        col().w_full().gap(6.0).children(body)
    } else {
        el()
    };

    popover_with(
        cx,
        POPOVER_KEY,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::End)
            .side_offset(6.0)
            .width(Some(280.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Pause state unknown")
            .on_close(|s, _tx| {
                store::pause_all_clear_error();
                store::close_all_status_popovers(s);
            }),
    )
}

fn render_idle_chip(s: &State, cx: &Cx<State>, snap: &PauseAllSnapshot) -> El {
    let t = tok(cx);
    let open = s.status.active_popover == Some(StatusPopover::PauseAll);

    let trigger = row()
        .key("status/pause-all-trigger")
        .role("button")
        .label("Pause agent automation")
        .h(16.0)
        .px(5.0)
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .radius(3.0)
        .fill(if open {
            t.accent
        } else {
            rune::Color::TRANSPARENT
        })
        .hover_fill(t.accent.alpha(0.75))
        .press_fill(t.accent)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .focus_ring(1.5, 0.0, t.ring)
        .on_press(|s: &mut State, _tx: &mut Tx| {
            store::pause_all_clear_error();
            store::toggle_popover(s, StatusPopover::PauseAll);
        })
        .child(
            icons::pause(10.0, if open { t.fg_primary } else { t.fg_tertiary })
                .shrink_by(0.0)
                .a11y_hidden(),
        )
        .child(
            text("Pause")
                .font(status_text_style(weight::NORMAL))
                .color(if open { t.fg_primary } else { t.fg_tertiary })
                .unselectable(),
        );

    let content = if open {
        let mut body: Vec<El> = Vec::with_capacity(4);
        body.push(
            text("Pause agent automation on all your machines?")
                .font(TextStyle::new(12.5, weight::SEMIBOLD).lh(17.0).family(font::SANS))
                .color(t.popover_foreground)
                .w_full()
                .wrap(),
        );
        body.push(
            text("Running routines and autonomous agent turns will stop at their next safe point until you resume.")
                .font(TextStyle::new(11.5, weight::NORMAL).lh(16.0).family(font::SANS))
                .color(t.muted_foreground)
                .w_full()
                .wrap(),
        );
        if let Some(err) = &snap.error {
            body.push(popover_error_banner(cx, err));
        }
        body.push(
            row()
                .w_full()
                .gap(6.0)
                .pt(4.0)
                .items_center()
                .child(spacer())
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text("Cancel".to_string()),
                        ButtonProps::default()
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .key("status/pause-all-cancel"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        store::pause_all_clear_error();
                        store::close_all_status_popovers(s);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::Text(if snap.pending {
                            "Pausing…".to_string()
                        } else {
                            "Pause everything".to_string()
                        }),
                        ButtonProps::default()
                            .variant(ButtonVariant::Destructive)
                            .size(ButtonSize::Xs)
                            .disabled(snap.pending)
                            .key("status/pause-all-confirm"),
                    )
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        store::pause_all_set(s, true);
                    }),
                ),
        );
        col().w_full().gap(6.0).children(body)
    } else {
        el()
    };

    popover_with(
        cx,
        POPOVER_KEY,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Top)
            .align(Align::End)
            .side_offset(6.0)
            .width(Some(272.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Pause agent automation")
            .on_close(|s, _tx| {
                store::pause_all_clear_error();
                store::close_all_status_popovers(s);
            }),
    )
}
