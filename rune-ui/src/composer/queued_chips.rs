//! Port of `crates/desktop/ui/src/components/chat/QueuedChips.tsx`.
//!
//! Renders steers queued behind a running turn above the composer box:
//! - Live steers: `rounded-full bg-layer-2`, click withdraws into the editor, `×` withdraws.
//!   The last live steer carries a muted `"queued"` hint; deferred items show `"next turn"`.
//! - Held steers (parked by "Stop and hold queue"): dashed `border-border-strong`, `"Held"`
//!   tag outside the truncating button, plus `"Send now"` and `"Discard"` buttons.
//! - When 2+ steers are held: adds a group row (`"{n} held"`, `"Send all"`, `"Discard all"`).

use rune::{Color, Cx, Cursor, El, TextStyle, col, el, row, text};

use crate::app::State;
use crate::composer::drafts::QueuedInputItem;
use crate::composer::send::{discard_held_queue, release_held_queue, withdraw_queued};
use crate::icons;
use crate::theme::tok;

pub fn queued_chips(s: &State, cx: &mut Cx<State>, session: &str) -> Option<El> {
    if s.composer.queued.is_empty() {
        return None;
    }

    let t = tok(cx);
    let busy = s.composer.queue_busy;
    let held_count = s.composer.queued.iter().filter(|q| q.held).count();
    let last_live_id = s
        .composer
        .queued
        .iter()
        .rfind(|q| !q.held)
        .map(|q| q.id.clone());

    let mut wrap = row()
        .key("composer/queued-chips")
        .w_full()
        .mb(8.0)
        .flex_wrap()
        .gap(8.0);

    for q in &s.composer.queued {
        let is_last_live = last_live_id.as_deref() == Some(q.id.as_str());
        wrap = wrap.child(queued_chip_row(
            cx,
            session.to_string(),
            q,
            is_last_live,
            busy,
        ));
    }

    if held_count > 1 {
        let sid_send = session.to_string();
        let sid_discard = session.to_string();
        wrap = wrap.child(
            row()
                .key("composer/queued-held-group")
                .w_full()
                .flex_wrap()
                .items_center()
                .gap(4.0)
                .child(
                    text(format!("{held_count} held"))
                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                        .color(t.fg_tertiary),
                )
                .child(
                    held_action_button(cx, "composer/queued-send-all", "Send all", busy)
                        .on_press(move |s: &mut State| {
                            release_held_queue(s, sid_send.clone(), None);
                        }),
                )
                .child(
                    held_action_button(cx, "composer/queued-discard-all", "Discard all", busy)
                        .on_press(move |s: &mut State| {
                            discard_held_queue(s, sid_discard.clone(), None);
                        }),
                ),
        );
    }

    if let Some(ref err) = s.composer.queue_error {
        wrap = wrap.child(
            text(err.clone())
                .key("composer/queued-error")
                .role("alert")
                .w_full()
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.status_danger_fg)
                .wrap(),
        );
    }

    Some(wrap)
}

fn queued_chip_row(
    cx: &mut Cx<State>,
    session: String,
    q: &QueuedInputItem,
    is_last_live: bool,
    busy: bool,
) -> El {
    let t = tok(cx);
    let qid = q.id.clone();
    let files = q.files.clone();
    let sid_edit = session.clone();
    let qid_edit = qid.clone();
    let files_edit = files.clone();
    let sid_drop = session.clone();
    let qid_drop = qid.clone();

    let display = format!("\u{25C7} {}", q.text.trim());

    let mut label_row = row()
        .key(format!("composer/queued-edit-{qid}"))
        .role("button")
        .label(if q.held {
            format!("Held: {}", q.text.trim())
        } else {
            q.text.trim().to_string()
        })
        .help("Edit")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .py(4.0)
        .items_center()
        .gap(4.0)
        .shrink()
        .min_w(0.0)
        .on_press(move |s: &mut State| {
            withdraw_queued(s, sid_edit.clone(), qid_edit.clone(), files_edit.clone(), true);
        })
        .child(
            text(display)
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.fg_secondary)
                .truncate()
                .shrink()
                .min_w(0.0),
        );

    if q.defer {
        label_row = label_row.child(
            text("next turn")
                .ml(4.0)
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_tertiary),
        );
    }
    if is_last_live {
        label_row = label_row.child(
            text("queued")
                .ml(4.0)
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_tertiary),
        );
    }

    let withdraw_btn = el()
        .key(format!("composer/queued-withdraw-{qid}"))
        .role("button")
        .label("Withdraw")
        .help("Withdraw")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(22.0, 22.0)
        .center()
        .radius(999.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.bg_layer_3)
        .press_fill(t.bg_layer_3)
        .on_press(move |s: &mut State| {
            withdraw_queued(s, sid_drop.clone(), qid_drop.clone(), Vec::new(), false);
        })
        .child(icons::x(14.0, t.fg_secondary));

    let mut chip = row()
        .max_w_full()
        .items_center()
        .gap(4.0)
        .pl(12.0)
        .pr(4.0)
        .radius(999.0)
        .fill(if q.held {
            Color::TRANSPARENT
        } else {
            t.bg_layer_2
        })
        .child(label_row);

    if q.held {
        chip = chip
            .border(1.0, t.border_strong)
            .border_dash(4.0, 3.0)
            .child(
                text("Held")
                    .font(TextStyle::new(12.0, 500.0).lh(16.0))
                    .color(t.fg_secondary)
                    .a11y_hidden(),
            );
    }
    chip = chip.child(withdraw_btn);

    let mut outer = row()
        .key(format!("composer/queued-{qid}"))
        .max_w_full()
        .flex_wrap()
        .items_center()
        .gap(4.0)
        .child(chip);

    if q.held {
        let sid_now = session.clone();
        let qid_now = qid.clone();
        let sid_disc = session;
        let qid_disc = qid.clone();
        outer = outer
            .child(
                held_action_button(
                    cx,
                    format!("composer/queued-send-now-{qid}"),
                    "Send now",
                    busy,
                )
                .on_press(move |s: &mut State| {
                    release_held_queue(s, sid_now.clone(), Some(vec![qid_now.clone()]));
                }),
            )
            .child(
                held_action_button(
                    cx,
                    format!("composer/queued-discard-{qid}"),
                    "Discard",
                    busy,
                )
                .on_press(move |s: &mut State| {
                    discard_held_queue(s, sid_disc.clone(), Some(vec![qid_disc.clone()]));
                }),
            );
    }

    if !q.files.is_empty() {
        let mut with_files = col()
            .key(format!("composer/queued-col-{qid}"))
            .max_w_full()
            .items_start()
            .gap(4.0);
        let mut file_chips = row().flex_wrap().gap(4.0);
        for (idx, path) in q.files.iter().enumerate() {
            let name = path.rsplit('/').next().unwrap_or(path).to_string();
            file_chips = file_chips.child(
                row()
                    .key(format!("composer/queued-file-{qid}-{idx}"))
                    .px(8.0)
                    .py(2.0)
                    .radius(8.0)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .items_center()
                    .gap(4.0)
                    .child(icons::paperclip(12.0, t.fg_secondary))
                    .child(
                        text(name)
                            .font(TextStyle::new(11.0, 400.0).lh(14.0))
                            .color(t.fg_secondary),
                    ),
            );
        }
        with_files = with_files.child(file_chips).child(outer);
        return with_files;
    }

    outer
}

fn held_action_button(cx: &mut Cx<State>, key: impl Into<String>, label: &'static str, disabled: bool) -> El {
    let t = tok(cx);
    el().key(key.into())
        .role("button")
        .label(label)
        .focusable(!disabled)
        .disabled(disabled)
        .press_on_return()
        .cursor(if disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .px(10.0)
        .py(4.0)
        .radius(999.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(if disabled {
            Color::TRANSPARENT
        } else {
            t.bg_layer_3
        })
        .opacity(if disabled { 0.50 } else { 1.0 })
        .child(
            text(label)
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_secondary),
        )
}
