//! Center Chat column inside a notebook (`ChatColumn.tsx`).
//!
//! Renders:
//! - Header (`h-10`): `Chat · this notebook`, `MemoryBadge` (for an existing session) or segmented
//!   `Epochs | Endless | Log` mode picker (for a new chat), `Chats · N ▾` thread switcher dropdown,
//!   `New chat` button, and `Open in the chat list` link when a thread is active
//! - Collapsible `MemoryPanel` when toggled open on an active session
//! - `Transcript` (`crate::session::transcript::view`) or empty prompt copy
//! - Bottom composer dock: `ContextLine` (`in context: ...` + clickable omitted badge), new-chat
//!   mode hint, attached notebook chip (`title · S sources · N notes`), `PauseAllBanner` when
//!   paused, and inline composer (`Enter` sends, `Shift+Enter` newline, `/ask <q>` opens AskDialog,
//!   `Stop` cancels active turn)
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use rune::{Align, Color, Cursor, Cx, El, Side, Tx, col, el, row, text};

use crate::app::{Route, State};
use crate::icons;
use crate::library::router::ViewHost;
use crate::session::{CardCtx, memory_panel, transcript};
use crate::sidebar::workspaces::active_lens;
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, dropdown_menu_item,
    dropdown_menu_with,
};
use crate::ui::textarea::{TextareaProps, textarea_scroll_box, textarea_with};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::viewers::notebooks::store;
use crate::wire::types::{ContextStatus, ItemKind, MemoryMode};

const CHAT_INPUT_KEY: &str = "notebooks/chat/composer-input";

/// Frozen contract signature: renders the Chat column for `notebook_id`.
pub fn view(s: &State, cx: &mut Cx<State>, notebook_id: &str) -> El {
    view_with_host(s, cx, notebook_id, &ViewHost::FullWindow)
}

/// Renders the Chat column with explicit `ViewHost`.
pub fn view_with_host(
    s: &State,
    cx: &mut Cx<State>,
    notebook_id: &str,
    _host: &ViewHost,
) -> El {
    let t = tok(cx);
    let nb = &s.viewers.notebooks;
    let lens = active_lens(s);
    let nb_id = notebook_id.to_owned();

    let session_id = store::notebook_session(s, notebook_id);
    let chats = nb
        .chats_by_notebook
        .get(notebook_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let is_running = session_id
        .as_deref()
        .and_then(|sid| s.session.slices.get(sid))
        .is_some_and(|sl| sl.running);

    let nb_row = store::notebook_row(s, notebook_id);
    let nb_title = nb_row
        .map(|n| n.doc.title.clone())
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Untitled notebook".to_owned());

    let items = store::notebook_items(s, notebook_id);
    let source_count = items
        .iter()
        .filter(|i| i.kind == ItemKind::Source && i.removed_ms.is_none())
        .count();
    let note_count = items
        .iter()
        .filter(|i| i.kind == ItemKind::Note && i.removed_ms.is_none())
        .count();
    let (chip_sources, chip_notes) = if !items.is_empty() {
        (source_count, note_count)
    } else if let Some(row) = nb_row {
        (row.sources as usize, row.notes as usize)
    } else {
        (0, 0)
    };

    // ---- Header (`Chat · this notebook` | MemoryBadge or ModePicker | Chats dropdown | New chat | ExternalLink) ----
    let mut header = row()
        .key(format!("notebooks/{notebook_id}/chat/header"))
        .w_full()
        .h(40.0)
        .px(12.0)
        .gap(6.0)
        .items_center()
        .shrink_by(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .clip_soft(0.0)
        .child(
            text("Chat · this notebook")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_secondary)
                .min_w(0.0)
                .shrink()
                .truncate(),
        )
        .child(el().grow(1.0).min_w(0.0));

    if let Some(ref sid) = session_id {
        if let Some(badge) = memory_panel::view_memory_badge(s, cx, sid) {
            let sid_toggle = sid.clone();
            header = header.child(
                row()
                    .key(format!("notebooks/{notebook_id}/chat/mem-badge/{sid}"))
                    .cursor(Cursor::Pointer)
                    .child(badge)
                    .on_press(move |st: &mut State, _tx: &mut Tx| {
                        let entry = st
                            .viewers
                            .notebooks
                            .memory_panel_open
                            .entry(sid_toggle.clone())
                            .or_insert(false);
                        *entry = !*entry;
                    }),
            );
        }
    } else {
        let draft_mode = store::draft_memory_mode(s, notebook_id);
        header = header.child(new_chat_mode_picker(t, notebook_id, draft_mode));
    }

    // Chats switcher dropdown (`Chats · N ▾`)
    if !chats.is_empty() {
        let menu_key = format!("notebooks/{notebook_id}/chat/threads-menu");
        let menu_open = s.ui.is_open(&menu_key);
        let trigger = button_with(
            cx,
            ButtonContent::Children(vec![
                text(format!("Chats · {}", chats.len()))
                    .font(text_xs(crate::theme::weight::NORMAL))
                    .color(t.fg_primary),
                icons::chevron_down(13.0, t.fg_tertiary),
            ]),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("notebooks/{notebook_id}/chat/threads-trigger"))
                .a11y_label("Switch notebook chat"),
        );

        let mut entries: Vec<DropdownEntry> = Vec::with_capacity(chats.len());
        for chat in chats {
            let cid = chat.id.clone();
            let active = session_id.as_deref() == Some(cid.as_str());
            let title = if chat.title.trim().is_empty() {
                "Untitled chat".to_owned()
            } else {
                chat.title.clone()
            };
            let out_of_space = !store::in_lens(&lens, chat.project.as_deref());
            let ago_str = store::format_ago_iso(&chat.updated_at);
            let trailing_text = if out_of_space {
                format!("out of space · {ago_str}")
            } else {
                ago_str
            };

            let mut props = DropdownMenuItemProps::default().trailing(
                text(trailing_text)
                    .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                    .color(t.fg_tertiary),
            );
            if active {
                props = props.icon(icons::check(13.0, t.fg_accent));
            }
            let nb_pick = nb_id.clone();
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                format!("{menu_key}/{cid}"),
                title,
                props,
                move |st: &mut State, _tx: &mut Tx| {
                    store::set_open_thread(st, &nb_pick, Some(cid.clone()));
                },
            )));
        }

        header = header.child(dropdown_menu_with(
            cx,
            menu_key,
            menu_open,
            trigger,
            entries,
            DropdownMenuProps::default()
                .side(Side::Bottom)
                .align(Align::End)
                .min_width(240.0)
                .max_height(320.0)
                .a11y_label("Notebook chats"),
        ));
    }

    // New chat button
    let nb_new = nb_id.clone();
    header = header.child(
        button_with(
            cx,
            ButtonContent::Children(vec![
                icons::square_pen(13.0, t.fg_secondary),
                text("New chat").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_primary),
            ]),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("notebooks/{notebook_id}/chat/new-chat"))
                .a11y_label("Start a new chat"),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            store::set_open_thread(st, &nb_new, None);
        }),
    );

    // Open in main chat list button
    if let Some(ref sid) = session_id {
        let sid_open = sid.clone();
        header = header.child(tooltip_with(
            button_with(
                cx,
                icons::external_link(13.5, t.fg_secondary),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("notebooks/{notebook_id}/chat/open-session/{sid}"))
                    .a11y_label("Open in the chat list"),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                crate::app::navigate(st, Route::Session(sid_open.clone()), tx);
            }),
            "Open in the chat list",
            TooltipOptions::default().side(Side::Bottom),
        ));
    }

    let col_key = format!("notebooks/{notebook_id}/chat-col");
    let sources_w = if nb.collapsed_sources {
        store::RAIL_PX
    } else {
        store::SIDE_PX
    };
    let page_w = (cx.window_width() - 256.0).max(600.0);
    let notes_w = if nb.collapsed_notes {
        store::RAIL_PX
    } else {
        store::clamp_notes_width(nb.notes_width, page_w, sources_w)
    };
    let measured_pane_w = cx
        .layout_size(&col_key)
        .or_else(|| cx.layout_size(&format!("notebooks/{notebook_id}/center-col")))
        .map(|[w, _]| w)
        .filter(|w| *w > 0.0)
        .unwrap_or_else(|| (page_w - sources_w - notes_w - 8.0).max(240.0));

    let mut column = col()
        .key(col_key)
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .clip_soft(0.0)
        .child(header);

    // ---- Optional MemoryPanel drawer ----
    if let Some(ref sid) = session_id {
        if nb.memory_panel_open.get(sid).copied().unwrap_or(false) {
            column = column.child(
                col()
                    .key(format!("notebooks/{notebook_id}/chat/mem-panel/{sid}"))
                    .w_full()
                    .max_h(260.0)
                    .shrink_by(0.0)
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                    .fill(t.layer_1)
                    .child(memory_panel::view(s, cx, sid)),
            );
        }
    }

    // ---- Transcript or Empty state ----
    let transcript_area = if let Some(ref sid) = session_id {
        let card_ctx = CardCtx {
            session_id: sid.as_str(),
            pane_leaf: "notebook-chat",
            read_only: false,
            compact: true,
            wide: false,
            pane_width: measured_pane_w,
        };
        col()
            .key(format!("notebooks/{notebook_id}/chat/transcript/{sid}"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .clip_soft(0.0)
            .child(transcript::view(s, cx, &card_ctx))
    } else {
        col()
            .key(format!("notebooks/{notebook_id}/chat/empty"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .items_center()
            .justify_center()
            .px(24.0)
            .gap(8.0)
            .child(icons::message_square_more(24.0, t.fg_tertiary))
            .child(
                text("Ask theuth about this notebook — the first message starts a chat with it attached.")
                    .font(text_sm(crate::theme::weight::NORMAL))
                    .color(t.fg_secondary)
                    .wrap(),
            )
            .child(
                text("Tip: type /ask <question> to search across multiple notebooks.")
                    .font(text_xs(crate::theme::weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            )
    };

    column = column.child(transcript_area);

    // ---- Bottom composer dock ----
    let estimate = nb.estimate_by_notebook.get(notebook_id);
    let ctx_summary = match estimate {
        Some(e) => format!("in context: {}", store::context_line(e).join(" · ")),
        None => "in context: estimating…".to_owned(),
    };
    let omitted_count = estimate
        .map(|e| {
            e.items
                .iter()
                .filter(|ci| ci.status == ContextStatus::Omitted)
                .count()
        })
        .unwrap_or(0);

    let mut dock = col()
        .key(format!("notebooks/{notebook_id}/chat/dock"))
        .w_full()
        .shrink_by(0.0)
        .px(12.0)
        .py(10.0)
        .gap(7.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

    // Context budget summary line
    let mut ctx_row = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .child(
            text(ctx_summary)
                .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                .color(t.fg_tertiary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    if omitted_count > 0 {
        let omitted_label = format!("{omitted_count} omitted");
        ctx_row = ctx_row.child(
            row()
                .key(format!("notebooks/{notebook_id}/chat/omitted-pill"))
                .px(6.0)
                .py(1.5)
                .radius(radius::FULL)
                .fill(t.danger_bg)
                .border(1.0, t.danger_border)
                .cursor(Cursor::Pointer)
                .child(text(omitted_label).font(text_px(10.5, 14.7, crate::theme::weight::NORMAL)).color(t.danger))
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    store::notify_info(
                        st,
                        format!(
                            "{omitted_count} item(s) omitted to fit the context budget — lower other items' dials to include them"
                        ),
                        tx,
                    );
                }),
        );
    }
    dock = dock.child(ctx_row);

    // New-chat memory mode hint
    if session_id.is_none() {
        let draft_mode = store::draft_memory_mode(s, notebook_id);
        let hint = match draft_mode {
            MemoryMode::Endless => Some("Endless mode compacts older turns automatically."),
            MemoryMode::Log => Some("Log mode keeps every turn verbatim without compaction."),
            MemoryMode::Epochs => None,
        };
        if let Some(hint_txt) = hint {
            dock = dock.child(text(hint_txt).font(text_px(11.0, 15.4, crate::theme::weight::NORMAL)).color(t.fg_tertiary));
        }
    }

    // Pinned notebook chip
    let chip_label = format!(
        "{nb_title} · {chip_sources} {} · {chip_notes} {}",
        if chip_sources == 1 { "source" } else { "sources" },
        if chip_notes == 1 { "note" } else { "notes" }
    );
    let nb_chip = row()
        .items_center()
        .gap(5.0)
        .px(8.0)
        .py(3.0)
        .radius(radius::FULL)
        .fill(t.layer_2)
        .border(1.0, t.border_subtle)
        .child(icons::notebook(12.0, t.fg_secondary))
        .child(
            text(chip_label)
                .font(text_px(11.0, 15.4, crate::theme::weight::NORMAL))
                .color(t.fg_secondary)
                .truncate(),
        );
    dock = dock.child(row().w_full().items_center().child(nb_chip));

    // Pause-all banner when background agents are paused
    if s.status.pause_all {
        dock = dock.child(crate::session::banners::view_pause_all_banner(
            s,
            cx,
            session_id.as_deref().unwrap_or(notebook_id),
        ));
    }

    // Composer input + Send / Stop button
    let nb_submit = nb_id.clone();
    let nb_title_submit = nb_title.clone();
    let textarea_props = TextareaProps::default()
        .one_line(true)
        .plain(true)
        .return_inserts_newline(false)
        .min_height(32.0)
        .max_height(140.0)
        .placeholder("Ask about this notebook… (or /ask across notebooks)")
        .a11y_label("Notebook chat message");

    let field = textarea_with(cx, CHAT_INPUT_KEY, &nb.chat_draft_edit, textarea_props.clone())
        .on_edit(|st: &mut State| &mut st.viewers.notebooks.chat_draft_edit)
        .on_input_change(|st: &mut State, _tx: &mut Tx| {
            st.viewers.notebooks.chat_draft = st.viewers.notebooks.chat_draft_edit.text.clone();
        })
        .on_submit(move |st: &mut State, tx: &mut Tx| {
            store::submit_notebook_chat(st, nb_submit.clone(), nb_title_submit.clone(), tx);
        });

    let field_box = el()
        .grow(1.0)
        .min_w(0.0)
        .child(textarea_scroll_box(
            cx,
            "notebooks/chat/composer-scroll",
            field,
            &textarea_props,
        ));

    let action_btn = if is_running {
        let sid_stop = session_id.clone().unwrap_or_default();
        button_with(
            cx,
            "Stop",
            ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
                .key(format!("notebooks/{notebook_id}/chat/stop"))
                .a11y_label("Stop generation"),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            if !sid_stop.is_empty() {
                store::cancel_session_turn(st, sid_stop.clone());
            }
        })
    } else {
        let can_send = !nb.chat_draft_edit.text.trim().is_empty() && !nb.chat_sending;
        let nb_send = nb_id.clone();
        let nb_title_send = nb_title.clone();
        button_with(
            cx,
            icons::arrow_right(14.0, t.primary_foreground),
            ButtonProps::new(ButtonVariant::Default, ButtonSize::IconSm)
                .key(format!("notebooks/{notebook_id}/chat/send"))
                .disabled(!can_send)
                .a11y_label("Send message"),
        )
        .on_press(move |st: &mut State, tx: &mut Tx| {
            store::submit_notebook_chat(st, nb_send.clone(), nb_title_send.clone(), tx);
        })
    };

    let composer_box = row()
        .w_full()
        .items_end()
        .gap(8.0)
        .px(10.0)
        .py(6.0)
        .radius(radius::LG)
        .fill(t.layer_1)
        .border(1.0, t.border_default)
        .child(field_box)
        .child(action_btn);

    dock = dock.child(composer_box);

    column.child(dock)
}

fn new_chat_mode_picker(t: &Tok, notebook_id: &str, current: MemoryMode) -> El {
    let modes = [
        (MemoryMode::Epochs, "Epochs"),
        (MemoryMode::Endless, "Endless"),
        (MemoryMode::Log, "Log"),
    ];
    let mut bar = row()
        .items_center()
        .radius(radius::SM)
        .border(1.0, t.border_subtle)
        .fill(t.layer_1)
        .padding(1.5)
        .gap(1.0);

    for (mode, label) in modes {
        let active = current == mode;
        let nb_set = notebook_id.to_owned();
        bar = bar.child(
            row()
                .key(format!("notebooks/{notebook_id}/chat/mode/{label}"))
                .px(6.0)
                .py(2.0)
                .radius(3.0)
                .cursor(Cursor::Pointer)
                .fill(if active { t.layer_3 } else { Color::TRANSPARENT })
                .hover_fill(if active { t.layer_3 } else { t.layer_2 })
                .child(
                    text(label)
                        .font(text_px(10.5, 14.7, if active {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(if active {
                            t.fg_primary
                        } else {
                            t.fg_tertiary
                        }),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.viewers
                        .notebooks
                        .draft_memory
                        .insert(nb_set.clone(), mode);
                }),
        );
    }

    bar
}
