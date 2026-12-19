//! Refresh interval picker popover (`components/decks/DeckIntervalPicker.tsx`).
//!
//! Owned by lane `deck-view`.

use std::rc::Rc;

use rune::{Align, Cursor, Cx, El, InputMode, Side, Tx, col, el, row, text};

use crate::app::State;
use crate::deck::deck_view::format_cadence;
use crate::icons;
use crate::theme::{radius, text_px, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, InputProps, PopoverProps, button_with,
    input_with, popover_with,
};
use crate::wire::methods;

/// Curated refresh interval presets matching `INTERVAL_PRESETS` + daily cadence.
pub const INTERVAL_PRESETS: &[(&str, u64)] = &[
    ("5 s", 5),
    ("15 s", 15),
    ("30 s", 30),
    ("1 min", 60),
    ("5 min", 300),
    ("15 min", 900),
    ("1 h", 3600),
    ("Daily", 86400),
];

/// Frozen seam: renders the interval picker bound to `deck_id`'s schedule via `DeckScheduleSet`.
pub fn view(s: &State, cx: &mut Cx<State>, deck_id: &str) -> El {
    let entry = s.deck.open.get(deck_id);
    let summary = entry.and_then(|e| e.detail.as_ref()).map(|d| &d.runtime_summary);
    let interval_secs = summary.and_then(|r| r.interval_secs);
    let cron = summary.and_then(|r| r.cron.as_deref());
    let has_active_script = entry
        .and_then(|e| e.detail.as_ref())
        .is_some_and(|d| d.active_script.is_some());
    let is_viewer = entry
        .and_then(|e| e.detail.as_ref())
        .and_then(|d| d.runtime.mesh.as_ref())
        .is_some_and(|m| !m.is_home);
    let disabled = !has_active_script || is_viewer || s.deck.view.interval_busy;

    let did = deck_id.to_string();
    let on_select: Rc<dyn Fn(&mut State, Option<u64>, &mut Tx)> = Rc::new(move |st, secs, tx| {
        let deck_id_req = did.clone();
        st.deck.view.interval_busy = true;
        st.deck.view.interval_error = None;
        let deck_id_cb = deck_id_req.clone();
        st.rpc.call::<methods::DeckScheduleSet>(
            (deck_id_req, secs, None),
            move |st2, res, _tx2| {
                st2.deck.view.interval_busy = false;
                match res {
                    Ok(summary) => {
                        if let Some(entry) = st2.deck.open.get_mut(&deck_id_cb) {
                            if let Some(ref mut detail) = entry.detail {
                                detail.runtime_summary = summary;
                            }
                        }
                        st2.ui.close(&format!("deck/interval-popover/{deck_id_cb}"));
                    }
                    Err(err) => {
                        st2.deck.view.interval_error = Some(err.to_string());
                    }
                }
            },
        );
        let _ = tx;
    });

    view_with(
        s,
        cx,
        &format!("deck/interval-popover/{deck_id}"),
        interval_secs,
        cron,
        disabled,
        on_select,
    )
}

/// Reusable cadence picker shared by `DeckView` header and `FrontPageSettingsPanel`.
pub fn view_with(
    s: &State,
    cx: &mut Cx<State>,
    popover_key: &str,
    interval_secs: Option<u64>,
    cron: Option<&str>,
    disabled: bool,
    on_select: Rc<dyn Fn(&mut State, Option<u64>, &mut Tx)>,
) -> El {
    let t = tok(cx);
    let open = s.ui.is_open(popover_key) && !disabled;
    let busy = s.deck.view.interval_busy;
    let label = format_cadence(interval_secs, cron);

    let trigger_key = format!("{popover_key}/trigger");
    let pop_key_open = popover_key.to_string();
    let cur_secs = interval_secs;

    let mut trigger = row()
        .key(trigger_key)
        .items_center()
        .gap(5.0)
        .h(26.0)
        .px(8.0)
        .radius(radius::SM)
        .fill(if open { t.bg_layer_3 } else { t.bg_layer_2 })
        .border(1.0, if open { t.border_strong } else { t.border_subtle })
        .hover_fill(t.bg_layer_3)
        .cursor(if disabled {
            Cursor::NotAllowed
        } else {
            Cursor::Pointer
        })
        .focusable(true)
        .press_on_return()
        .child(icons::clock(12.0, t.fg_secondary))
        .child(
            text(label)
                .font(text_px(11.5, 14.0, weight::MEDIUM))
                .color(if disabled {
                    t.fg_tertiary
                } else {
                    t.fg_primary
                }),
        )
        .child(icons::chevron_down(11.0, t.fg_tertiary));

    if disabled {
        trigger = trigger.disabled(true).dim(0.55);
    } else {
        trigger = trigger.on_press(move |st: &mut State, _tx: &mut Tx| {
            let was_open = st.ui.is_open(&pop_key_open);
            st.ui.toggle(&pop_key_open);
            if !was_open {
                st.deck.view.interval_error = None;
                st.deck.view.interval_loaded_key = Some(pop_key_open.clone());
                let seed = cur_secs.map(|v| v.to_string()).unwrap_or_default();
                st.deck.view.interval_custom = rune::TextEdit::new(seed);
            }
        });
    }

    // Build popover content
    let mut content = col().w_full().gap(10.0);

    // Header
    content = content.child(
        row()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                text("Update interval")
                    .font(text_xs(weight::SEMIBOLD))
                    .color(t.fg_primary),
            )
            .child(
                text(if cron.is_some() {
                    "Cron active"
                } else if interval_secs.is_some() {
                    "Auto-refresh"
                } else {
                    "Manual"
                })
                .font(text_px(10.5, 13.0, weight::NORMAL))
                .color(t.fg_tertiary),
            ),
    );

    // Preset grid (2 rows of 4 buttons via flex_wrap)
    let mut preset_wrap = row().w_full().flex_wrap().gap(5.0);
    for &(preset_label, secs) in INTERVAL_PRESETS {
        let selected = interval_secs == Some(secs) && cron.is_none();
        let cb = Rc::clone(&on_select);
        let pkey = popover_key.to_string();
        preset_wrap = preset_wrap.child(
            row()
                .key(format!("{popover_key}/preset/{secs}"))
                .items_center()
                .justify_center()
                .h(26.0)
                .px(8.0)
                .min_w(54.0)
                .radius(radius::SM)
                .fill(if selected {
                    t.fg_accent.alpha(0.16)
                } else {
                    t.bg_layer_2
                })
                .border(
                    1.0,
                    if selected {
                        t.fg_accent.alpha(0.55)
                    } else {
                        t.border_subtle
                    },
                )
                .hover_fill(if selected {
                    t.fg_accent.alpha(0.22)
                } else {
                    t.bg_layer_3
                })
                .cursor(if busy {
                    Cursor::NotAllowed
                } else {
                    Cursor::Pointer
                })
                .focusable(true)
                .press_on_return()
                .child(
                    text(preset_label)
                        .font(text_px(11.5, 14.0, weight::MEDIUM))
                        .color(if selected {
                            t.fg_accent
                        } else {
                            t.fg_primary
                        }),
                )
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    if st.deck.view.interval_busy {
                        return;
                    }
                    st.ui.close(&pkey);
                    cb(st, Some(secs), tx);
                }),
        );
    }
    content = content.child(preset_wrap);

    // Manual only button
    let manual_selected = interval_secs.is_none() && cron.is_none();
    let cb_manual = Rc::clone(&on_select);
    let pkey_manual = popover_key.to_string();
    content = content.child(
        row()
            .key(format!("{popover_key}/manual"))
            .w_full()
            .items_center()
            .justify_between()
            .h(28.0)
            .px(9.0)
            .radius(radius::SM)
            .fill(if manual_selected {
                t.fg_accent.alpha(0.14)
            } else {
                t.bg_layer_2
            })
            .border(
                1.0,
                if manual_selected {
                    t.fg_accent.alpha(0.5)
                } else {
                    t.border_subtle
                },
            )
            .hover_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .child(
                text("Manual only")
                    .font(text_xs(weight::MEDIUM))
                    .color(if manual_selected {
                        t.fg_accent
                    } else {
                        t.fg_primary
                    }),
            )
            .child(if manual_selected {
                icons::check(12.0, t.fg_accent)
            } else {
                el().w(12.0).h(12.0)
            })
            .on_press(move |st: &mut State, tx: &mut Tx| {
                if st.deck.view.interval_busy {
                    return;
                }
                st.ui.close(&pkey_manual);
                cb_manual(st, None, tx);
            }),
    );

    // Divider
    content = content.child(el().w_full().h(1.0).fill(t.border_subtle));

    // Custom seconds input + Set button
    let cb_custom_submit = Rc::clone(&on_select);
    let pkey_custom_submit = popover_key.to_string();
    let cb_custom_btn = Rc::clone(&on_select);
    let pkey_custom_btn = popover_key.to_string();

    let apply_custom = move |st: &mut State, cb: &Rc<dyn Fn(&mut State, Option<u64>, &mut Tx)>, pkey: &str, tx: &mut Tx| {
        let raw = st.deck.view.interval_custom.text.trim().to_string();
        match raw.parse::<u64>() {
            Ok(secs) if (5..=86400).contains(&secs) => {
                st.deck.view.interval_error = None;
                st.ui.close(pkey);
                cb(st, Some(secs), tx);
            }
            _ => {
                st.deck.view.interval_error =
                    Some("Enter a whole number between 5 and 86400 seconds.".to_string());
            }
        }
    };

    let custom_input = input_with(
        cx,
        format!("{popover_key}/custom-input"),
        &s.deck.view.interval_custom,
        InputProps::default()
            .placeholder("Seconds (5–86400)")
            .input_mode(InputMode::Numeric)
            .disabled(busy),
    )
    .h(28.0)
    .grow(1.0)
    .on_edit(|st: &mut State| &mut st.deck.view.interval_custom)
    .on_input_change(|st: &mut State, _tx: &mut Tx| {
        st.deck.view.interval_error = None;
    })
    .on_submit(move |st: &mut State, tx: &mut Tx| {
        apply_custom(st, &cb_custom_submit, &pkey_custom_submit, tx);
    });

    let set_btn = button_with(
        cx,
        ButtonContent::from("Set"),
        ButtonProps::new(ButtonVariant::Secondary, ButtonSize::Xs)
            .key(format!("{popover_key}/custom-set"))
            .disabled(busy),
    )
    .h(28.0)
    .on_press(move |st: &mut State, tx: &mut Tx| {
        let raw = st.deck.view.interval_custom.text.trim().to_string();
        match raw.parse::<u64>() {
            Ok(secs) if (5..=86400).contains(&secs) => {
                st.deck.view.interval_error = None;
                st.ui.close(&pkey_custom_btn);
                cb_custom_btn(st, Some(secs), tx);
            }
            _ => {
                st.deck.view.interval_error =
                    Some("Enter a whole number between 5 and 86400 seconds.".to_string());
            }
        }
    });

    content = content.child(
        col()
            .w_full()
            .gap(5.0)
            .child(
                text("Custom (seconds)")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(custom_input)
                    .child(set_btn),
            ),
    );

    if let Some(ref err) = s.deck.view.interval_error {
        content = content.child(
            text(err.clone())
                .font(text_px(11.0, 14.5, weight::NORMAL))
                .color(t.status_danger_fg)
                .wrap(),
        );
    }

    popover_with(
        cx,
        popover_key,
        open,
        trigger,
        content,
        PopoverProps::default()
            .side(Side::Bottom)
            .align(Align::Start)
            .width(Some(268.0))
            .padding(12.0)
            .wire_trigger_toggle(false)
            .a11y_label("Update interval"),
    )
}
