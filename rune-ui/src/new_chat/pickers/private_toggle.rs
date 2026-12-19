//! Private session toggle, syncing notice, private retention notice, and full `CreateOptions` bar.
//!
//! Direct port of `CreateOptions` in `crates/desktop/ui/src/components/chat/NewChatPane.tsx`
//! (lines 1355–1477).

use rune::{Color, Cursor, Cx, El, LoopSpec, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::defaults::{NativeOnlyAction, session_caps};
use crate::new_chat::pickers::harness_picker::harness_picker;
use crate::new_chat::pickers::icon_picker_menu::row_sep;
use crate::new_chat::pickers::machine_picker::machine_picker;
use crate::new_chat::pickers::mode_info::mode_info;
use crate::new_chat::pickers::mode_picker::mode_picker;
use crate::new_chat::pickers::new_chat_profile_menu::new_chat_profile_menu;
use crate::new_chat::pickers::project_picker::project_picker;
use crate::theme;
use crate::ui;

const PRIVATE_BULLETS: [&str; 5] = [
    "theuth keeps this conversation, its artifacts and cost records in memory only; leaving or closing it deletes them.",
    "Scratch files it writes are real files in a temporary directory, removed on close (best effort: a crash or snapshot may keep them).",
    "This is not a sandbox: what a tool explicitly writes, sends or runs outside that directory is not undone.",
    "Model providers still see the request; their retention is not controlled by theuth.",
    "A reload or a lost connection longer than 30 s closes the session.",
];

/// Compact Private session switch + `HatGlasses` icon + `"Private"` tooltip (`NewChatPane.tsx` 1399–1412).
pub fn private_toggle(s: &State, cx: &mut Cx<State>) -> El {
    let caps = session_caps(s.pickers.harness.as_deref());
    if !caps.can(NativeOnlyAction::PrivateRetention) || !s.pickers.capabilities.private_supported {
        return el().hidden(true);
    }

    let t = theme::tok(cx);
    let dark = cx.system_dark();
    let r_md = (t.radius - 2.0).max(4.0);
    let priv_on = s.pickers.effective_private();
    let disabled = s.pickers.opening;
    let hover_bg = if dark {
        t.accent.alpha(0.5)
    } else {
        t.accent
    };
    let icon_color = if priv_on {
        t.foreground
    } else {
        t.fg_secondary
    };

    let mut sw = ui::switch(cx, "new-chat/private-switch", priv_on)
        .label("Private session")
        .w(24.0)
        .h(14.0);
    if disabled {
        sw = sw.disabled(true).dim(0.5);
    } else {
        sw = sw.on_press(|s: &mut State, _tx: &mut Tx| {
            let next = !s.pickers.effective_private();
            s.pickers.set_private(next);
        });
    }

    // `<label className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-md px-1
    //   text-fg-secondary hover:bg-accent hover:text-foreground">`
    let mut trigger = row()
        .key("new-chat/private-toggle")
        .h(28.0)
        .px(4.0)
        .gap(6.0)
        .items_center()
        .radius(r_md)
        .fill(Color::TRANSPARENT)
        .hover_group()
        .child(sw)
        .child(icons::hat_glasses(16.0, icon_color).group_color(t.foreground));

    if !disabled {
        trigger = trigger
            .cursor(Cursor::Pointer)
            .hover_fill(hover_bg)
            .press_fill(t.bg_layer_3)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                let next = !s.pickers.effective_private();
                s.pickers.set_private(next);
            });
    }

    ui::tooltip(cx, "new-chat/private-toggle/tip", trigger, "Private")
}

/// Inline waiting banner when the draft's target machine is bootstrapping mesh history
/// (`NewChatPane.tsx` lines 1447–1452).
pub fn syncing_note(s: &State, cx: &mut Cx<State>) -> El {
    let Some(note) = s.pickers.syncing_note() else {
        return el().hidden(true);
    };
    let t = theme::tok(cx);
    let r_xl = t.radius + 4.0;

    // `mt-3 flex items-center gap-2 rounded-xl border border-warning-border/40 bg-warning-bg/60
    //  px-3 py-2 text-xs text-fg-secondary`
    row()
        .key("new-chat/syncing-note")
        .role("status")
        .w_full()
        .mt(12.0)
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .radius(r_xl)
        .fill(t.status_warning_bg.alpha(0.6))
        .border(1.0, t.status_warning_border.alpha(0.4))
        .child(
            icons::loader_2(14.0, t.status_warning_fg)
                .looping(LoopSpec::rotation(1.0).essential(true)),
        )
        .child(
            text(note)
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_secondary)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

/// Private session retention warning card with 5 bullets and the "I understand" acknowledgement checkbox
/// (`NewChatPane.tsx` lines 1453–1474).
pub fn private_notice(s: &State, cx: &mut Cx<State>) -> El {
    let caps = session_caps(s.pickers.harness.as_deref());
    if !caps.can(NativeOnlyAction::PrivateRetention) || !s.pickers.effective_private() {
        return el().hidden(true);
    }

    let t = theme::tok(cx);
    let r_xl = t.radius + 4.0;
    let ack = s.pickers.private_acknowledged;

    let mut bullets = col().w_full().mt(4.0).pl(8.0).gap(2.0);
    for (idx, line) in PRIVATE_BULLETS.iter().enumerate() {
        bullets = bullets.child(
            row()
                .key(format!("new-chat/private-notice/bullet-{idx}"))
                .w_full()
                .items_start()
                .gap(8.0)
                .child(
                    el().a11y_hidden()
                        .mt(8.0)
                        .size(4.0, 4.0)
                        .radius(2.0)
                        .fill(t.fg_secondary),
                )
                .child(
                    text(*line)
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(t.fg_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    // `<label className="mt-2 flex items-center gap-2"><input type="checkbox" className="size-4" ... /><span>I understand</span></label>`
    let mut checkbox_box = el()
        .a11y_hidden()
        .size(16.0, 16.0)
        .center()
        .radius(4.0)
        .fill(if ack { t.primary } else { Color::TRANSPARENT })
        .border(1.0, if ack { t.primary } else { t.border_strong });
    if ack {
        checkbox_box = checkbox_box.child(icons::check(12.0, t.primary_foreground));
    }

    let mut ack_row = row()
        .key("new-chat/private-notice/ack")
        .role("checkbox")
        .label("I understand")
        .checked(ack)
        .focusable(!ack)
        .press_on_return()
        .mt(8.0)
        .w_fit()
        .items_center()
        .gap(8.0)
        .child(checkbox_box)
        .child(
            text("I understand")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.foreground),
        );

    if ack {
        ack_row = ack_row.disabled(true).dim(0.6);
    } else {
        ack_row = ack_row
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.pickers.private_acknowledged = true;
            });
    }

    // `mt-3 rounded-xl border border-warning-border/40 bg-warning-bg p-3`
    col()
        .key("new-chat/private-notice")
        .w_full()
        .mt(12.0)
        .padding(12.0)
        .radius(r_xl)
        .fill(t.status_warning_bg)
        .border(1.0, t.status_warning_border.alpha(0.4))
        .child(
            text("Private session")
                .font(TextStyle::new(14.0, 500.0).lh(20.0))
                .color(t.foreground),
        )
        .child(bullets)
        .child(ack_row)
}

/// Complete `CreateOptions` assembly under the new-chat composer (`NewChatPane.tsx` lines 1396–1476).
///
/// `crate::new_chat` may place either this whole bar or the individual pickers
/// (`mode_picker`, `mode_info`, `project_picker`, `machine_picker`, `new_chat_profile_menu`).
pub fn create_options(s: &State, cx: &mut Cx<State>) -> El {
    let caps = session_caps(s.pickers.harness.as_deref());
    let show_private =
        caps.can(NativeOnlyAction::PrivateRetention) && s.pickers.capabilities.private_supported;
    let show_memory =
        caps.can(NativeOnlyAction::SessionMemory) && s.pickers.capabilities.endless_supported;

    let mut controls = row()
        .key("new-chat/create-options/row")
        .w_full()
        .min_h(28.0)
        .flex_wrap()
        .items_center()
        .justify_center()
        .gap(4.0);

    if show_private {
        controls = controls
            .child(private_toggle(s, cx))
            .child(row_sep(cx));
    }
    if show_memory {
        controls = controls
            .child(mode_picker(s, cx))
            .child(row_sep(cx));
    }

    controls = controls
        .child(project_picker(s, cx))
        .child(harness_picker(s, cx))
        .child(machine_picker(s, cx))
        .child(new_chat_profile_menu(s, cx));

    // `mx-auto mt-2 w-full max-w-[768px] px-4 text-sm`
    col()
        .key("new-chat/create-options")
        .w_full()
        .max_w(768.0)
        .mt(8.0)
        .px(16.0)
        .items_center()
        .child(controls)
        .child(mode_info(s, cx))
        .child(syncing_note(s, cx))
        .child(private_notice(s, cx))
}
