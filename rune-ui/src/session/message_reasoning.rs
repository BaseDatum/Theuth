//! Collapsible reasoning/thinking disclosure (`MessageReasoning.tsx`).
//!
//! Lane: `session-transcript-messages`.
//! React source: `crates/desktop/ui/src/components/chat/MessageReasoning.tsx`.

#![allow(dead_code, unused_variables)]

use rune::{Cursor, Cx, El, LoopSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, chrome};
use crate::sidebar::indicators;
use crate::theme::{radius, text_sm, text_xs, tok, weight};

/// Renders a reasoning / thinking entry:
/// - Collapsed: single interactive line with chevron (`ChevronRight` / `ChevronDown`),
///   either pulsing `Thinking…` (+ latest reasoning line preview) while `streaming == true`,
///   or `Thought` / `Thought for 4s` when finished.
/// - Expanded: muted italic reasoning text inside a `2 px` left-bordered disclosure.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Reasoning {
        text: body,
        streaming,
        duration_ms,
    } = &entry.kind
    else {
        return el().key(format!(
            "session/{}/reasoning-wrong/{}",
            ctx.session_id, entry.id
        ));
    };

    let t = tok(cx);
    let disc_key = format!("reasoning/{}", entry.id);
    let open = chrome::is_expanded(s, ctx.session_id, &disc_key);
    let sid = ctx.session_id.to_string();
    let k_toggle = disc_key.clone();

    let summary_label = if *streaming {
        "Thinking…".to_string()
    } else if let Some(ms) = duration_ms {
        let dur = chrome::fmt_thought(*ms);
        if dur.is_empty() {
            "Thought".to_string()
        } else {
            format!("Thought for {dur}")
        }
    } else {
        "Thought".to_string()
    };

    let latest_line = if *streaming && !open {
        body.lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(str::to_string)
    } else {
        None
    };

    let label_el = {
        let lbl = text(summary_label.clone())
            .font(text_xs(weight::MEDIUM))
            .color(if *streaming {
                t.fg_secondary
            } else {
                t.fg_tertiary
            });
        if *streaming && !rune::is_headless() {
            lbl.looping(LoopSpec::opacity(1.8, 0.0, 0.5, 1.0))
        } else {
            lbl
        }
    };

    let mut trigger = row()
        .key(format!(
            "session/{}/reasoning-btn/{}",
            ctx.session_id, entry.id
        ))
        .role("button")
        .label(format!("{summary_label} (toggle reasoning)"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .py(3.0)
        .px(4.0)
        .radius(radius::SM)
        .hover_fill(t.bg_layer_2.alpha(0.45))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .child(if open {
            icons::chevron_down(13.0, t.fg_tertiary)
        } else {
            icons::chevron_right(13.0, t.fg_tertiary)
        });

    if *streaming {
        trigger = trigger.child(indicators::thinking_indicator(12.0, t.fg_accent));
    }

    trigger = trigger.child(label_el);

    if let Some(preview) = latest_line {
        trigger = trigger.child(
            text(format!("· {preview}"))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary.alpha(0.8))
                .truncate()
                .min_w(0.0)
                .grow(1.0),
        );
    }

    trigger = trigger.on_press(move |st: &mut State, _tx: &mut Tx| {
        chrome::toggle_key(st, &sid, &k_toggle);
    });

    let mut root = col()
        .key(format!("session/{}/reasoning/{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .my(2.0)
        .child(trigger);

    if open {
        let trimmed = body.trim();
        let display = if trimmed.is_empty() {
            if *streaming {
                "Waiting for thoughts…"
            } else {
                "(No reasoning text recorded)"
            }
        } else {
            trimmed
        };

        root = root.child(
            el()
                .key(format!(
                    "session/{}/reasoning-body/{}",
                    ctx.session_id, entry.id
                ))
                .w_full()
                .min_w(0.0)
                .mt(4.0)
                .ml(6.0)
                .pl(12.0)
                .py(4.0)
                .border_sides([0.0, 0.0, 0.0, 2.0], t.border_subtle)
                .child(
                    text(display)
                        .font(text_sm(weight::NORMAL).lh(22.0).italic())
                        .color(t.fg_tertiary)
                        .wrap()
                        .wrap_anywhere()
                        .selectable(true),
                ),
        );
    }

    root
}
