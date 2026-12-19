//! Port of the `+` "Add to message" popover and its inner `TerminalAttachMenu`
//! from `crates/desktop/ui/src/components/chat/Composer.tsx` (lines 2138-2284, 2540-2575).

use rune::{Align, Color, Cx, Cursor, El, ScrollSpec, Side, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::composer::attach;
use crate::composer::composer_icons::{COMPOSER_ICON_PX, icon_box_px};
use crate::composer::voice_hold::VoiceStage;
use crate::icons;
use crate::theme::tok;

/// Active sub-step inside the `+` popover (`Composer.tsx` lines 694-702).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AddMenuStep {
    #[default]
    Root,
    Terminal,
    Skills,
    Prompts,
}

/// Renders the `+` trigger button and (when open) the anchored "Add to message" popover.
pub fn add_menu(s: &State, cx: &mut Cx<State>, tight: bool) -> El {
    let t = tok(cx);
    let box_px = icon_box_px(tight);
    let hidden = s.composer.voice.stage != VoiceStage::Idle;
    let open = s.composer.add_menu_open;
    let step = s.composer.add_menu_step;

    let trigger = el()
        .key("composer/add")
        .role("button")
        .label("Add")
        .help("Add to message")
        .focusable(!hidden)
        .press_on_return()
        .hidden(hidden)
        .cursor(Cursor::Pointer)
        .size(box_px, box_px)
        .center()
        .radius(999.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .on_press(|s: &mut State| {
            let next = !s.composer.add_menu_open;
            s.composer.add_menu_open = next;
            if !next {
                s.composer.add_menu_step = AddMenuStep::Root;
            }
        })
        .child(icons::plus(COMPOSER_ICON_PX, t.fg_secondary));

    let mut host = row().key("composer/add-wrap").items_center().child(trigger);

    if open && !hidden {
        let width = match step {
            AddMenuStep::Skills => 288.0,   // w-72
            AddMenuStep::Terminal => 256.0, // w-64
            AddMenuStep::Root | AddMenuStep::Prompts => 208.0, // w-52
        };

        let content = match step {
            AddMenuStep::Root => root_items(cx),
            AddMenuStep::Terminal => terminal_attach_menu(cx),
            AddMenuStep::Skills => sub_placeholder(cx, "Skills", "Select a skill with /skill:<name>."),
            AddMenuStep::Prompts => sub_placeholder(cx, "Prompts", "No saved prompt suffixes yet."),
        };

        let popover = col()
            .key("composer/add-popover")
            .role("menu")
            .label("Add to message")
            .anchored("composer/add", Side::Top, Align::Start, 8.0)
            .raise()
            .w(width)
            .px(4.0)
            .py(4.0)
            .radius(t.radius)
            .fill(t.popover)
            .border(1.0, t.border_subtle)
            .shadow(6.0, 20.0, t.fg_primary.alpha(0.16))
            .on_escape(|s: &mut State, tx: &mut Tx| {
                s.composer.add_menu_open = false;
                s.composer.add_menu_step = AddMenuStep::Root;
                tx.focus("composer/add", true);
            })
            .child(content);

        host = host.child(popover);
    }

    host
}

fn root_items(cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    col()
        .key("composer/add-root")
        .w_full()
        .gap(1.0)
        .child(
            menu_row(
                cx,
                "composer/add-attach-picker",
                icons::paperclip(16.0, t.fg_secondary),
                "Attach\u{2026}",
                false,
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                s.composer.add_menu_open = false;
                s.composer.add_menu_step = AddMenuStep::Root;
                attach::attach_picker::open_menu_and_load(s, tx);
            }),
        )
        .child(
            menu_row(
                cx,
                "composer/add-attach-file",
                icons::file_up(16.0, t.fg_secondary),
                "Attach file",
                false,
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                s.composer.add_menu_open = false;
                s.composer.add_menu_step = AddMenuStep::Root;
                attach::pick_files_native(tx);
            }),
        )
        .child(
            menu_row(
                cx,
                "composer/add-terminal",
                icons::terminal(16.0, t.fg_secondary),
                "Terminal",
                true,
            )
            .on_press(|s: &mut State| {
                s.composer.add_menu_step = AddMenuStep::Terminal;
            }),
        )
        .child(
            menu_row(
                cx,
                "composer/add-new-note",
                icons::sticky_note(16.0, t.fg_secondary),
                "New note",
                false,
            )
            .on_press(|s: &mut State| {
                s.composer.add_menu_open = false;
                s.composer.add_menu_step = AddMenuStep::Root;
                s.composer.status_notice =
                    Some("New note creation is part of a later port surface.".to_string());
            }),
        )
        .child(
            menu_row(
                cx,
                "composer/add-skills",
                icons::sparkles(16.0, t.fg_secondary),
                "Skills",
                true,
            )
            .on_press(|s: &mut State| {
                s.composer.add_menu_step = AddMenuStep::Skills;
            }),
        )
        .child(
            menu_row(
                cx,
                "composer/add-prompts",
                icons::message_square_plus(16.0, t.fg_secondary),
                "Prompts",
                true,
            )
            .on_press(|s: &mut State| {
                s.composer.add_menu_step = AddMenuStep::Prompts;
            }),
        )
}

/// Port of `TerminalAttachMenu` (`Composer.tsx` lines 2541-2574).
pub fn terminal_attach_menu(cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    col()
        .key("composer/add-terminal-step")
        .role("menu")
        .label("Terminal")
        .w_full()
        .gap(2.0)
        .child(back_row(cx, "composer/add-terminal-back", "Terminal"))
        .child(
            col()
                .w_full()
                .max_h(288.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text("No terminals created yet.")
                        .px(12.0)
                        .py(6.0)
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(t.fg_tertiary),
                ),
        )
}

fn sub_placeholder(cx: &mut Cx<State>, title: &'static str, empty: &'static str) -> El {
    let t = tok(cx);
    col()
        .key(format!("composer/add-step-{title}"))
        .w_full()
        .gap(2.0)
        .child(back_row(cx, "composer/add-step-back", title))
        .child(
            text(empty)
                .px(12.0)
                .py(6.0)
                .font(TextStyle::new(13.0, 400.0).lh(18.0))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        )
}

fn back_row(cx: &mut Cx<State>, key: &'static str, title: &'static str) -> El {
    let t = tok(cx);
    row()
        .key(key)
        .role("button")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .w_full()
        .h(36.0)
        .px(10.0)
        .items_center()
        .gap(8.0)
        .radius((t.radius - 2.0).max(4.0))
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .on_press(|s: &mut State| {
            s.composer.add_menu_step = AddMenuStep::Root;
        })
        .child(icons::chevron_left(16.0, t.fg_secondary))
        .child(
            text(title)
                .font(TextStyle::new(14.0, 500.0).lh(20.0))
                .color(t.fg_secondary),
        )
}

fn menu_row(
    cx: &mut Cx<State>,
    key: &'static str,
    icon: El,
    label: &'static str,
    has_chevron: bool,
) -> El {
    let t = tok(cx);
    let mut r = row()
        .key(key)
        .role("menuitem")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .w_full()
        .h(36.0)
        .px(10.0)
        .items_center()
        .gap(8.0)
        .radius((t.radius - 2.0).max(4.0))
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.bg_layer_3)
        .child(icon)
        .child(
            text(label)
                .font(TextStyle::new(14.0, 500.0).lh(20.0))
                .color(t.popover_foreground)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if has_chevron {
        r = r.child(icons::chevron_right(16.0, t.fg_secondary));
    }
    r
}
