//! Port of `NewChat` / `NewChatPane` and `CreateOptions` from
//! `crates/desktop/ui/src/components/chat/NewChatPane.tsx`.

use rune::{Align, Color, Cursor, Cx, El, LoopSpec, TextStyle, Tx, col, el, row, text};

use crate::app::State;
use crate::composer::{ComposerMode, composer};
use crate::icons;
use crate::new_chat::eclipse_mark::eclipse_mark;
use crate::new_chat::header::{header, is_compact, show_nav};
use crate::new_chat::header_menu::header_menu_popover;
use crate::new_chat::link_banner::link_banner;
use crate::new_chat::pickers::{
    harness_picker, machine_picker, mode_info, mode_picker, new_chat_profile_menu, project_picker,
};
use crate::new_chat::session_menu::session_menu_popover;
use crate::new_chat::unavailable::unavailable;
use crate::theme::tok;
use crate::wire::types::MemoryMode;

const PRIVATE_NOTICE_BULLETS: [&str; 5] = [
    "theuth keeps this conversation, its artifacts and cost records in memory only; leaving or closing it deletes them.",
    "Scratch files it writes are real files in a temporary directory, removed on close (best effort: a crash or snapshot may keep them).",
    "This is not a sandbox: what a tool explicitly writes, sends or runs outside that directory is not undone.",
    "Model providers still see the request; their retention is not controlled by theuth.",
    "A reload or a lost connection longer than 30 s closes the session.",
];

/// Vertical hairline separator between groups in the `CreateOptions` row
/// (`<span aria-hidden="true" className="mx-1.5 h-3.5 w-px shrink-0 bg-border" />`).
fn row_sep(cx: &Cx<State>) -> El {
    let t = tok(cx);
    el().mx(6.0)
        .h(14.0)
        .w(1.0)
        .fill(t.border)
        .a11y_hidden()
}

/// Compact Private session toggle (`<label>` with `Switch size="sm"` + `<HatGlasses />`).
/// Mirrors lines 1401-1409 of `NewChatPane.tsx` and `switch.tsx` (`h-3.5 w-6`, thumb `size-3`).
fn private_toggle(s: &State, cx: &Cx<State>, priv_on: bool) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let disabled = s.new_chat.opening;
    let hover_bg = if dark { t.accent.alpha(0.5) } else { t.accent };

    let track_fill = if priv_on {
        t.primary
    } else if dark {
        t.input.alpha(0.8)
    } else {
        t.input
    };
    let thumb_fill = if dark {
        if priv_on {
            t.primary_foreground
        } else {
            t.foreground
        }
    } else {
        t.background
    };
    // Track is 24×14, thumb is 12×12; 1px inset on unchecked, 11px left offset on checked.
    let thumb_left = if priv_on { 11.0 } else { 1.0 };

    let switch_el = row()
        .size(24.0, 14.0)
        .items_center()
        .radius(7.0)
        .fill(track_fill)
        .a11y_hidden()
        .child(
            el().ml(thumb_left)
                .size(12.0, 12.0)
                .radius(6.0)
                .fill(thumb_fill),
        );

    let hat_color = if priv_on {
        t.foreground
    } else {
        t.fg_secondary
    };

    let mut toggle = row()
        .key("new-chat/private-toggle")
        .role("switch")
        .label("Private session")
        .checked(priv_on)
        .help("Private")
        .h(28.0)
        .items_center()
        .gap(6.0)
        .px(4.0)
        .radius(t.radius - 2.0)
        .fill(Color::TRANSPARENT)
        .child(switch_el)
        .child(icons::hat_glasses(16.0, hat_color).group_color(t.foreground));

    if disabled {
        toggle = toggle.disabled(true).opacity(0.5);
    } else {
        toggle = toggle
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .hover_group()
            .cursor(Cursor::Pointer)
            .hover_fill(hover_bg)
            .press_fill(t.accent)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                let next = !s.pickers.effective_private();
                s.pickers.set_private(next);
                s.new_chat.private_session = next;
                if next {
                    s.meta.draft_advisor = None;
                }
                s.meta.sync_draft_target(
                    s.pickers.normalized_harness(),
                    s.pickers.engine.clone(),
                    s.pickers.effective_private(),
                );
            });
    }

    toggle
}

/// Private session caution card rendered beneath `ModeInfo` when Private mode is toggled on.
/// Mirrors lines 1453-1474 of `NewChatPane.tsx`.
fn private_notice_card(s: &State, cx: &Cx<State>) -> El {
    let t = tok(cx);
    let acked = s.pickers.private_acknowledged || s.new_chat.private_acknowledged;

    let mut list = col().w_full().mt(4.0).gap(2.0).pl(8.0);
    for (idx, item) in PRIVATE_NOTICE_BULLETS.iter().enumerate() {
        list = list.child(
            row()
                .key(format!("new-chat/private-bullet-{idx}"))
                .w_full()
                .items_start()
                .gap(8.0)
                .child(
                    el().mt(8.0)
                        .size(4.0, 4.0)
                        .radius(2.0)
                        .fill(t.fg_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text(*item)
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(t.fg_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                ),
        );
    }

    let box_fill = if acked { t.primary } else { Color::TRANSPARENT };
    let box_border = if acked {
        t.primary
    } else {
        t.foreground.alpha(0.35)
    };
    let mut check_box = el()
        .size(16.0, 16.0)
        .center()
        .radius(4.0)
        .fill(box_fill)
        .border(1.0, box_border)
        .a11y_hidden();
    if acked {
        check_box = check_box.child(icons::check(12.0, t.primary_foreground));
    }

    let mut ack_row = row()
        .key("new-chat/private-ack")
        .role("checkbox")
        .label("I understand")
        .checked(acked)
        .mt(8.0)
        .w_fit()
        .items_center()
        .gap(8.0)
        .child(check_box)
        .child(
            text("I understand")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.foreground),
        );

    if acked {
        ack_row = ack_row.disabled(true).opacity(0.6);
    } else {
        ack_row = ack_row
            .focusable(true)
            .focus_on_press()
            .press_on_return()
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.pickers.private_acknowledged = true;
                s.new_chat.private_acknowledged = true;
            });
    }

    col()
        .key("new-chat/private-notice")
        .w_full()
        .mt(12.0)
        .radius(t.radius + 4.0)
        .border(1.0, t.status_warning_border.alpha(0.4))
        .fill(t.status_warning_bg)
        .padding(12.0)
        .child(
            text("Private session")
                .font(TextStyle::new(14.0, 500.0).lh(20.0))
                .color(t.foreground),
        )
        .child(list)
        .child(ack_row)
}

/// Inline status banner shown while the selected target machine is still applying its initial
/// mesh history snapshot. Mirrors lines 1447-1452 of `NewChatPane.tsx`.
fn syncing_note_banner(note: String, cx: &Cx<State>) -> El {
    let t = tok(cx);
    row()
        .key("new-chat/syncing-note")
        .role("status")
        .w_full()
        .mt(12.0)
        .items_center()
        .gap(8.0)
        .radius(t.radius + 4.0)
        .border(1.0, t.status_warning_border.alpha(0.4))
        .fill(t.status_warning_bg.alpha(0.6))
        .px(12.0)
        .py(8.0)
        .child(
            icons::loader_2(14.0, t.status_warning_fg)
                .key("new-chat/syncing-spinner")
                .looping(LoopSpec::rotation(1.0).essential(true))
                .a11y_hidden(),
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

/// Create options block rendered beneath the composer (`CreateOptions` in `NewChatPane.tsx`).
fn create_options(
    s: &State,
    cx: &mut Cx<State>,
    native: bool,
    priv_on: bool,
    syncing_note: Option<String>,
) -> El {
    let allow_private = native && s.new_chat.private_supported;
    let allow_memory = native && s.new_chat.endless_supported;
    let allow_profiles = native;

    let build = |cx: &mut Cx<State>, syncing_note: Option<String>| -> El {
        let mut opts_row = row()
            .key("new-chat/options-row")
            .w_full()
            .min_h(28.0)
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(4.0);

        if allow_private {
            opts_row = opts_row
                .child(private_toggle(s, cx, priv_on))
                .child(row_sep(cx));
        }

        if allow_memory {
            opts_row = opts_row.child(mode_picker(s, cx)).child(row_sep(cx));
        }

        opts_row = opts_row
            .child(project_picker(s, cx))
            .child(harness_picker(s, cx))
            .child(machine_picker(s, cx));

        if allow_profiles {
            opts_row = opts_row.child(new_chat_profile_menu(s, cx));
        }

        let mut block = col()
            .w_full()
            .max_w(768.0)
            .px(16.0)
            .mt(8.0)
            .child(opts_row);

        if allow_memory {
            block = block.child(mode_info(s, cx));
        }

        if let Some(note) = syncing_note {
            block = block.child(syncing_note_banner(note, cx));
        }

        if allow_private && priv_on {
            block = block.child(private_notice_card(s, cx));
        }

        block
    };

    if rune::is_headless() {
        return build(cx, syncing_note).key("new-chat/create-options");
    }

    let any_transient = s.pickers.create_project_open
        || s.pickers.style_dialog_project.is_some()
        || s.pickers.browse_open
        || s.pickers.mode_info_open
        || s.ui.is_open(crate::new_chat::pickers::PROJECT_MENU_KEY)
        || s.ui.is_open(crate::new_chat::pickers::HARNESS_MENU_KEY)
        || s.ui.is_open(crate::new_chat::pickers::NODE_MENU_KEY)
        || s.ui.is_open(crate::new_chat::pickers::FOLDER_MENU_KEY)
        || s.ui.is_open(crate::new_chat::pickers::PROFILE_MENU_KEY);

    let memo_ver: u64 = if any_transient {
        use std::sync::atomic::{AtomicU64, Ordering};
        static CREATE_OPTS_NONCE: AtomicU64 = AtomicU64::new(1);
        CREATE_OPTS_NONCE.fetch_add(1, Ordering::Relaxed)
    } else {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        0xC8EA_7E09u64.hash(&mut h);
        cx.system_dark().hash(&mut h);
        native.hash(&mut h);
        priv_on.hash(&mut h);
        allow_private.hash(&mut h);
        allow_memory.hash(&mut h);
        allow_profiles.hash(&mut h);
        syncing_note.hash(&mut h);
        s.new_chat.opening.hash(&mut h);
        s.new_chat.private_acknowledged.hash(&mut h);
        s.pickers.private_acknowledged.hash(&mut h);
        s.pickers.opening.hash(&mut h);
        s.pickers.project_override.hash(&mut h);
        s.pickers.preset_project.hash(&mut h);
        s.pickers.memory_override.hash(&mut h);
        s.pickers.harness.hash(&mut h);
        s.pickers.profiles.hash(&mut h);
        s.pickers.engine.hash(&mut h);
        s.pickers.cwd.hash(&mut h);
        s.pickers.local_engine_mode.hash(&mut h);
        s.pickers.active_lens_id.hash(&mut h);
        s.pickers.projects.len().hash(&mut h);
        s.pickers.projects_loaded.hash(&mut h);
        s.pickers.project_styles.len().hash(&mut h);
        s.pickers.acp_entries.len().hash(&mut h);
        s.pickers.mesh_loaded.hash(&mut h);
        s.pickers.mesh.as_ref().map(|m| m.peers.len()).hash(&mut h);
        s.pickers.peer_sync.len().hash(&mut h);
        s.pickers.capabilities.endless_supported.hash(&mut h);
        s.pickers.capabilities.log_supported.hash(&mut h);
        s.pickers.capabilities.private_supported.hash(&mut h);
        s.pickers.compactor_label().hash(&mut h);
        s.ui.version().hash(&mut h);
        h.finish() | (1u64 << 63)
    };

    rune::memo("new-chat/create-options", memo_ver, || {
        build(cx, syncing_note)
    })
}

/// Whole new-chat route view (`NewChat` / `NewChatPane` in `NewChatPane.tsx`).
///
/// Layout mirrors the React DOM exactly:
/// - 52 px `Header`
/// - Optional `LinkBanner` (`NodeUpdateBanner` + `LinkFailureBanner` / `"Reconnecting…"`)
/// - Vertically centered `flex-1 min-h-0 flex-col justify-center pb-24` column containing:
///   - `EclipseMark` (`size-16 mb-5`, 24 s eclipse cycle)
///   - `h1` `"Where should we begin?"` (`mb-6 text-[28px] leading-9 font-semibold`)
///   - `Composer(ComposerMode::NewChat)` (or `Unavailable` when a selected mode/retention lacks
///     engine support)
///   - `CreateOptions` (`mx-auto mt-2 w-full max-w-[768px] px-4`)
pub fn new_chat_pane(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);

    let sel = s.pickers.selection();
    let harness = sel
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty());
    let native = harness.is_none();

    let priv_on = sel.private;
    let mode = sel.effective_mode;

    let is_unavailable = (priv_on && !s.new_chat.private_supported)
        || (matches!(mode, MemoryMode::Endless) && !s.new_chat.endless_supported)
        || (matches!(mode, MemoryMode::Log) && !s.new_chat.log_supported);

    let syncing_note = s
        .new_chat
        .syncing_target_note(sel.engine.as_deref(), priv_on);

    let compact = is_compact(s, cx);
    let hero = rune::memo(
        "new-chat/hero",
        (cx.system_dark(), compact, cx.is_reduced_motion()),
        || {
            col()
                .w_full()
                .items_center()
                .child(eclipse_mark(cx, 64.0, 24.0).mb(20.0))
                .child(
                    text("Where should we begin?")
                        .key("new-chat/headline")
                        .role("heading")
                        .level(1)
                        .font(TextStyle::new(28.0, 600.0).lh(36.0))
                        .color(t.foreground)
                        .align(Align::Center)
                        .w_full()
                        .max_w(768.0)
                        .px(16.0)
                        .wrap()
                        .mb(24.0),
                )
        },
    );

    let center_body = col()
        .key("new-chat/body")
        .role("main")
        .label("New chat")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .justify_center()
        .items_center()
        .pb(96.0)
        .child(hero)
        .child(if is_unavailable {
            unavailable(cx)
        } else {
            composer(s, cx, ComposerMode::NewChat)
        })
        .child(create_options(s, cx, native, priv_on, syncing_note));

    let mut root = col()
        .key("new-chat/root")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(header(s, cx));

    if let Some(banner) = link_banner(s, cx) {
        root = root.child(banner);
    }

    root = root.child(center_body);

    // Mount header overlays at the new-chat root so they escape the 52px header bounds.
    if compact {
        let nav = show_nav(s, cx);
        if let Some(pop) = header_menu_popover(s, cx, nav) {
            root = root.child(pop);
        }
    }
    if let Some(pop) = session_menu_popover(s, cx) {
        root = root.child(pop);
    }

    root
}
