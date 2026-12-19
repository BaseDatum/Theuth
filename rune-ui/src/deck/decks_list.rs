//! `/decks` index view (`components/decks/DecksList.tsx` + `routes/decks.tsx`).
//!
//! Owned by lane `deck-view`.

use rune::{
    Align, Color, Cursor, Cx, El, GridTrack, Key, KeyEvent, ScrollSpec, Side, TextEdit, Tx, col,
    el, row, spacer, text,
};

use crate::app::State;
use crate::deck::deck_view::{format_relative_ms, push_toast_info};
use crate::deck::pin_dialog;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::new_chat::pickers::defaults::Lens;
use crate::new_chat::pickers::project_style::resolve_color_key;
use crate::panes::{DropEdge, PopoutTarget, TileKind, lib_popout};
use crate::sidebar::pinned_decks::{DEFAULT_DECK_PIN_ICON, sort_pinned_decks};
use crate::sidebar::workspaces::active_lens;
use crate::theme::{Tok, radius, text_base, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownItemVariant,
    DropdownMenuItemProps, DropdownMenuProps, InputProps, button_with as ui_button_with,
    dropdown_menu_item, dropdown_menu_with, input_with, tooltip,
};
use crate::wire::methods;
use crate::wire::types::{DeckDetail, DeckSummary, DecksRuntimeState};

fn button_with(
    cx: &Cx<State>,
    key: impl Into<String>,
    content: impl Into<ButtonContent>,
    props: ButtonProps,
) -> El {
    ui_button_with(cx, content, props.key(key))
}

fn btn_icon_label(icon: El, label: impl Into<String>) -> ButtonContent {
    ButtonContent::IconText {
        icon,
        text: label.into(),
    }
}

const DECKS_BLURB: &str = "Decks are live workspaces backed by scripts, cards, and interactive views. Start from a blank Deck, try the Workspace Pulse example, or launch a daily Front page.";

fn deck_in_lens(lens: &Lens, project: Option<&str>) -> bool {
    match &lens.projects {
        None => true,
        Some(allowed) => match project {
            Some(p) => allowed.iter().any(|a| a == p),
            None => false,
        },
    }
}

fn default_project_for_lens(lens: &Lens) -> Option<String> {
    lens.projects
        .as_ref()
        .and_then(|ps| if ps.len() == 1 { ps.first().cloned() } else { None })
}

fn runtime_pill_meta(t: &Tok, state: DecksRuntimeState) -> (&'static str, Color, Color) {
    match state {
        DecksRuntimeState::Streaming | DecksRuntimeState::Starting => {
            ("Live", t.status_success_fg, t.status_success_fg.alpha(0.12))
        }
        DecksRuntimeState::Paused => ("Paused", t.share_amber, t.share_amber.alpha(0.12)),
        DecksRuntimeState::ScheduledIdle => ("Scheduled", t.fg_accent, t.fg_accent.alpha(0.12)),
        DecksRuntimeState::WaitingApproval => {
            ("Awaiting approval", t.share_amber, t.share_amber.alpha(0.12))
        }
        DecksRuntimeState::Error => ("Error", t.status_danger_fg, t.status_danger_fg.alpha(0.12)),
        DecksRuntimeState::Stopped => ("Stopped", t.fg_tertiary, t.bg_layer_2),
    }
}

fn trigger_create_deck(
    s: &mut State,
    title: Option<String>,
    example: Option<bool>,
    template: Option<String>,
    host: ViewHost,
    tx: &mut Tx,
) {
    if s.deck.view.list_creating {
        return;
    }
    let lens = active_lens(s);
    let project = default_project_for_lens(&lens);
    s.deck.view.list_creating = true;
    s.deck.view.list_error = None;
    let host_cb = host.clone();
    s.rpc.call::<methods::DeckCreate>(
        (title, None, example, project, template),
        move |st, res, tx2| {
            st.deck.view.list_creating = false;
            match res {
                Ok(detail) => {
                    let doc_id = detail.doc.doc_id.clone();
                    upsert_summary_from_detail(st, &detail);
                    st.deck.open.entry(doc_id.clone()).or_default().detail = Some(detail);
                    navigate_in_host(st, &host_cb, &format!("/decks/{doc_id}"), tx2);
                }
                Err(err) => {
                    st.deck.view.list_error = Some(err.to_string());
                }
            }
        },
    );
    let _ = tx;
}

fn upsert_summary_from_detail(s: &mut State, detail: &DeckDetail) {
    let id = detail.doc.doc_id.clone();
    let existing_pin = s
        .deck
        .list
        .iter()
        .find(|d| d.id == id)
        .and_then(|d| d.pin.clone());
    let summary = DeckSummary {
        id: id.clone(),
        title: detail.doc.title.clone(),
        description: detail.doc.description.clone(),
        section_count: detail.doc.sections.len() as u64,
        session_id: detail.runtime.session_id.clone(),
        state: detail.runtime.state,
        stale: false,
        trusted: detail.trust.trusted,
        active_rev: detail.runtime.active_rev,
        pending_rev: detail.runtime.pending_rev,
        home_engine_id: detail.runtime.mesh.as_ref().map(|m| m.home_engine_id.clone()),
        pin: existing_pin,
        project: None,
        updated_ms: crate::deck::deck_view::now_unix_ms(),
    };
    if let Some(slot) = s.deck.list.iter_mut().find(|d| d.id == id) {
        *slot = summary;
    } else {
        s.deck.list.insert(0, summary);
    }
}

fn open_deck_split(s: &mut State, deck: &DeckSummary, host: &ViewHost, tx: &mut Tx) {
    let host_session = host.host_session().unwrap_or_default().to_string();
    let title = if deck.title.trim().is_empty() {
        "Deck".to_string()
    } else {
        deck.title.clone()
    };
    crate::panes::open_tile(
        s,
        TileKind::Deck,
        host_session,
        Some(format!("deck:{}", deck.id)),
        title,
        serde_json::json!({ "deckId": deck.id, "path": format!("/decks/{}", deck.id) }),
        Some(DropEdge::Right),
        tx,
    );
}

fn popout_deck(s: &mut State, deck: &DeckSummary, host: &ViewHost, tx: &mut Tx) {
    let host_session = host.host_session().unwrap_or_default().to_string();
    let title = if deck.title.trim().is_empty() {
        "Deck".to_string()
    } else {
        deck.title.clone()
    };
    let tile_id = crate::panes::open_tile(
        s,
        TileKind::Deck,
        host_session,
        Some(format!("deck:{}", deck.id)),
        title,
        serde_json::json!({ "deckId": deck.id, "path": format!("/decks/{}", deck.id) }),
        None,
        tx,
    );
    lib_popout::pop_out_and_close(s, PopoutTarget::Tile(tile_id), None, tx);
}

fn mini_sparkline(cx: &Cx<State>, deck_id: &str, state: DecksRuntimeState) -> El {
    let t = tok(cx);
    let bar_color = match state {
        DecksRuntimeState::Streaming | DecksRuntimeState::Starting => t.status_success_fg.alpha(0.75),
        DecksRuntimeState::ScheduledIdle => t.fg_accent.alpha(0.65),
        DecksRuntimeState::Paused | DecksRuntimeState::WaitingApproval => t.share_amber.alpha(0.65),
        DecksRuntimeState::Error => t.status_danger_fg.alpha(0.70),
        DecksRuntimeState::Stopped => t.fg_tertiary.alpha(0.35),
    };

    // Deterministic gentle heights seeded from deck_id so cards stay visually distinct without flicker.
    let mut seed: u64 = 14695981039346656037;
    for b in deck_id.as_bytes() {
        seed ^= u64::from(*b);
        seed = seed.wrapping_mul(1099511628211);
    }

    let mut bars = row().items_end().gap(2.0).h(16.0);
    for i in 0..8u32 {
        let v = ((seed >> (i * 5)) & 0xF) as f32;
        let h = if state == DecksRuntimeState::Stopped {
            3.0 + (v / 15.0) * 5.0
        } else {
            4.0 + (v / 15.0) * 12.0
        };
        bars = bars.child(
            el().key(format!("spark/{deck_id}/{i}"))
                .w(2.5)
                .h(h)
                .radius(1.5)
                .fill(bar_color),
        );
    }
    bars
}

fn deck_card(
    s: &State,
    cx: &mut Cx<State>,
    deck: &DeckSummary,
    host: &ViewHost,
    section_prefix: &str,
) -> El {
    let t = tok(cx);
    let is_renaming = s.deck.view.list_renaming_id.as_deref() == Some(deck.id.as_str());
    let is_deleting = s.deck.view.list_deleting_id.as_deref() == Some(deck.id.as_str());
    let (state_label, state_fg, state_bg) = runtime_pill_meta(t, deck.state);

    let pin_color = deck
        .pin
        .as_ref()
        .and_then(|p| p.color.as_deref())
        .and_then(|c| resolve_color_key(Some(c)))
        .map(|k| k.token_color(t));

    let card_icon = if let Some(ref pin) = deck.pin {
        let key = if pin.icon.is_empty() {
            DEFAULT_DECK_PIN_ICON
        } else {
            pin.icon.as_str()
        };
        icons::deck_pin_icon(key, 15.0, pin_color.unwrap_or(t.fg_accent))
    } else {
        icons::layers(15.0, t.fg_secondary)
    };

    let display_title = if deck.title.trim().is_empty() {
        "Untitled Deck".to_string()
    } else {
        deck.title.clone()
    };

    let menu_key = format!("deck/list-menu/{section_prefix}/{}", deck.id);
    let menu_open = s.ui.is_open(&menu_key);

    // Build overflow dropdown entries
    let mut entries: Vec<DropdownEntry> = Vec::new();
    {
        let did = deck.id.clone();
        let host_open = host.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "open",
                "Open",
                DropdownMenuItemProps::default().icon(icons::layers(13.0, t.fg_secondary)),
                move |st, tx| {
                    navigate_in_host(st, &host_open, &format!("/decks/{did}"), tx);
                },
            )
            .into(),
        );
    }
    {
        let deck_split = deck.clone();
        let host_split = host.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "split",
                "Open in split pane",
                DropdownMenuItemProps::default().icon(icons::columns_2(13.0, t.fg_secondary)),
                move |st, tx| {
                    open_deck_split(st, &deck_split, &host_split, tx);
                },
            )
            .into(),
        );
    }
    {
        let deck_pop = deck.clone();
        let host_pop = host.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "popout",
                "Pop out window",
                DropdownMenuItemProps::default().icon(icons::external_link(13.0, t.fg_secondary)),
                move |st, tx| {
                    popout_deck(st, &deck_pop, &host_pop, tx);
                },
            )
            .into(),
        );
    }
    entries.push(DropdownEntry::Separator);
    {
        let did_pin = deck.id.clone();
        let pin_label = if deck.pin.is_some() {
            "Customize pin…"
        } else {
            "Pin to sidebar…"
        };
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "pin",
                pin_label,
                DropdownMenuItemProps::default().icon(icons::pin(13.0, t.fg_secondary)),
                move |st, _tx| {
                    pin_dialog::open_for_deck(st, &did_pin);
                },
            )
            .into(),
        );
    }
    if deck.pin.is_some() {
        let did_unpin = deck.id.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "unpin",
                "Unpin from sidebar",
                DropdownMenuItemProps::default().icon(icons::pin_off(13.0, t.fg_secondary)),
                move |st, _tx| {
                    let id_cb = did_unpin.clone();
                    st.rpc.call::<methods::DeckPinSet>(
                        (did_unpin.clone(), false, None, None, None, None),
                        move |st2, res, _tx2| {
                            if let Ok(updated) = res {
                                if let Some(slot) =
                                    st2.deck.list.iter_mut().find(|d| d.id == id_cb)
                                {
                                    *slot = updated;
                                }
                            }
                        },
                    );
                },
            )
            .into(),
        );
    }
    {
        let did_ren = deck.id.clone();
        let cur_title = display_title.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "rename",
                "Rename",
                DropdownMenuItemProps::default().icon(icons::pencil(13.0, t.fg_secondary)),
                move |st, _tx| {
                    st.deck.view.list_renaming_id = Some(did_ren.clone());
                    st.deck.view.list_rename_draft = TextEdit::new(cur_title.clone());
                },
            )
            .into(),
        );
    }
    {
        let did_copy = deck.id.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "copy-id",
                "Copy Deck ID",
                DropdownMenuItemProps::default().icon(icons::copy(13.0, t.fg_secondary)),
                move |st, tx| {
                    tx.copy(did_copy.clone());
                    push_toast_info(st, "Copied Deck ID");
                },
            )
            .into(),
        );
    }
    entries.push(DropdownEntry::Separator);
    {
        let did_del = deck.id.clone();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "delete",
                if is_deleting { "Deleting…" } else { "Delete Deck" },
                DropdownMenuItemProps::default()
                    .variant(DropdownItemVariant::Destructive)
                    .disabled(is_deleting)
                    .icon(icons::trash_2(13.0, t.status_danger_fg)),
                move |st, _tx| {
                    st.deck.view.list_deleting_id = Some(did_del.clone());
                    st.deck.view.list_error = None;
                    let id_cb = did_del.clone();
                    st.rpc.call::<methods::DocDelete>(
                        (did_del.clone(),),
                        move |st2, res, _tx2| {
                            st2.deck.view.list_deleting_id = None;
                            match res {
                                Ok(()) => {
                                    st2.deck.list.retain(|d| d.id != id_cb);
                                    st2.deck.open.remove(&id_cb);
                                }
                                Err(err) => {
                                    st2.deck.view.list_error = Some(err.to_string());
                                }
                            }
                        },
                    );
                },
            )
            .into(),
        );
    }

    // Hover-revealed quick action strip
    let did_pin_quick = deck.id.clone();
    let deck_split_quick = deck.clone();
    let host_split_quick = host.clone();
    let deck_pop_quick = deck.clone();
    let host_pop_quick = host.clone();

    let split_btn = tooltip(
        button_with(
            cx,
            format!("deck/card-split/{section_prefix}/{}", deck.id),
            ButtonContent::Icon(icons::columns_2(13.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
        )
        .on_press(move |st: &mut State, tx: &mut Tx| {
            open_deck_split(st, &deck_split_quick, &host_split_quick, tx);
        }),
        "Open in split pane",
    );

    let popout_btn = tooltip(
        button_with(
            cx,
            format!("deck/card-popout/{section_prefix}/{}", deck.id),
            ButtonContent::Icon(icons::external_link(13.0, t.fg_secondary)),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
        )
        .on_press(move |st: &mut State, tx: &mut Tx| {
            popout_deck(st, &deck_pop_quick, &host_pop_quick, tx);
        }),
        "Pop out window",
    );

    let pin_btn = tooltip(
        button_with(
            cx,
            format!("deck/card-pin/{section_prefix}/{}", deck.id),
            ButtonContent::Icon(icons::pin(
                13.0,
                if deck.pin.is_some() {
                    pin_color.unwrap_or(t.fg_accent)
                } else {
                    t.fg_secondary
                },
            )),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
        )
        .on_press(move |st: &mut State, _tx: &mut Tx| {
            pin_dialog::open_for_deck(st, &did_pin_quick);
        }),
        if deck.pin.is_some() {
            "Customize pin"
        } else {
            "Pin to sidebar"
        },
    );

    let more_trigger = button_with(
        cx,
        format!("deck/card-more/{section_prefix}/{}", deck.id),
        ButtonContent::Icon(icons::more_horizontal(14.0, t.fg_secondary)),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
    );
    let more_menu = dropdown_menu_with(
        cx,
        &menu_key,
        menu_open,
        more_trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(176.0),
    );

    let mut actions = row()
        .items_center()
        .gap(2.0)
        .child(split_btn)
        .child(popout_btn)
        .child(pin_btn)
        .child(more_menu);
    if !menu_open {
        actions = actions.group_opacity(0.0, 1.0);
    }

    // Title or inline rename input
    let title_el = if is_renaming {
        let did_sub = deck.id.clone();
        input_with(
            cx,
            format!("deck/card-rename/{section_prefix}/{}", deck.id),
            &s.deck.view.list_rename_draft,
            InputProps::default().autofocus(true).a11y_label("Rename Deck"),
        )
        .h(26.0)
        .grow(1.0)
        .on_edit(|st: &mut State| &mut st.deck.view.list_rename_draft)
        .on_input_key(|st: &mut State, k: &KeyEvent, _tx: &mut Tx| {
            if k.key == Key::Escape {
                st.deck.view.list_renaming_id = None;
                return true;
            }
            false
        })
        .on_submit(move |st: &mut State, _tx: &mut Tx| {
            let next_title = st.deck.view.list_rename_draft.text.trim().to_string();
            st.deck.view.list_renaming_id = None;
            if next_title.is_empty() {
                return;
            }
            let id_cb = did_sub.clone();
            let title_cb = next_title.clone();
            st.rpc.call::<methods::DocRename>(
                (did_sub.clone(), next_title),
                move |st2, res, _tx2| {
                    if res.is_ok() {
                        if let Some(slot) = st2.deck.list.iter_mut().find(|d| d.id == id_cb) {
                            slot.title = title_cb.clone();
                        }
                        if let Some(entry) = st2.deck.open.get_mut(&id_cb) {
                            if let Some(ref mut detail) = entry.detail {
                                detail.doc.title = title_cb;
                            }
                        }
                    }
                },
            );
        })
    } else {
        let mut title_row = row()
            .items_center()
            .gap(6.0)
            .grow(1.0)
            .min_w(0.0)
            .child(
                text(display_title)
                    .font(text_sm(weight::SEMIBOLD))
                    .color(t.fg_primary)
                    .truncate()
                    .min_w(0.0),
            );
        if deck.trusted {
            title_row = title_row.child(
                row()
                    .items_center()
                    .gap(3.0)
                    .px(5.0)
                    .py(1.5)
                    .radius(radius::FULL)
                    .fill(t.status_success_fg.alpha(0.10))
                    .border(1.0, t.status_success_fg.alpha(0.28))
                    .child(icons::shield_check(10.0, t.status_success_fg))
                    .child(
                        text("Trusted")
                            .font(text_px(10.0, 12.0, weight::MEDIUM))
                            .color(t.status_success_fg),
                    ),
            );
        }
        title_row
    };

    // Description
    let desc_text = if deck.description.trim().is_empty() {
        "No description"
    } else {
        deck.description.trim()
    };

    // Status pills
    let mut status_row = row().items_center().flex_wrap().gap(6.0);
    status_row = status_row.child(
        row()
            .items_center()
            .gap(5.0)
            .px(7.0)
            .py(2.0)
            .radius(radius::FULL)
            .fill(state_bg)
            .child(el().w(6.0).h(6.0).radius(radius::FULL).fill(state_fg))
            .child(
                text(state_label)
                    .font(text_px(10.5, 13.0, weight::MEDIUM))
                    .color(state_fg),
            ),
    );
    if deck.stale {
        status_row = status_row.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.share_amber.alpha(0.12))
                .child(
                    text("Stale")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.share_amber),
                ),
        );
    }
    if deck.pending_rev.is_some() {
        status_row = status_row.child(
            row()
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.share_amber.alpha(0.12))
                .border(1.0, t.share_amber.alpha(0.3))
                .child(
                    text("Pending review")
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(t.share_amber),
                ),
        );
    }

    let sec_word = if deck.section_count == 1 {
        "section"
    } else {
        "sections"
    };
    let meta_str = format!(
        "{} {sec_word} · {}",
        deck.section_count,
        format_relative_ms(deck.updated_ms)
    );

    let did_open = deck.id.clone();
    let host_open = host.clone();

    let mut card = col()
        .key(format!("deck/card/{section_prefix}/{}", deck.id))
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .padding(14.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .hover_fill(t.bg_layer_2.alpha(0.65))
        .hover_border(t.border_strong)
        .cursor(if is_renaming {
            Cursor::Default
        } else {
            Cursor::Pointer
        })
        .hover_group()
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(
                    row()
                        .w(28.0)
                        .h(28.0)
                        .items_center()
                        .justify_center()
                        .radius(radius::MD)
                        .fill(
                            pin_color
                                .map(|c| c.alpha(0.12))
                                .unwrap_or(t.bg_layer_2),
                        )
                        .child(card_icon),
                )
                .child(title_el)
                .child(actions),
        )
        .child(
            text(desc_text)
                .font(text_xs(weight::NORMAL))
                .color(if deck.description.trim().is_empty() {
                    t.fg_tertiary
                } else {
                    t.fg_secondary
                })
                .wrap(),
        )
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(status_row)
                .child(
                    row()
                        .items_center()
                        .gap(10.0)
                        .child(mini_sparkline(cx, &deck.id, deck.state))
                        .child(
                            text(meta_str)
                                .font(text_px(11.0, 14.0, weight::NORMAL))
                                .color(t.fg_tertiary),
                        ),
                ),
        );

    if !is_renaming {
        card = card.on_press(move |st: &mut State, tx: &mut Tx| {
            navigate_in_host(st, &host_open, &format!("/decks/{did_open}"), tx);
        });
    }

    card
}

/// Frozen seam: renders the `/decks` index view.
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let win_w = cx.window_size().0;
    let two_col = win_w >= 720.0;
    let creating = s.deck.view.list_creating;
    let lens = active_lens(s);

    // Filter by active lens and search query
    let query = s.deck.view.list_search.text.trim().to_lowercase();
    let visible: Vec<&DeckSummary> = s
        .deck
        .list
        .iter()
        .filter(|d| deck_in_lens(&lens, d.project.as_deref()))
        .filter(|d| {
            if query.is_empty() {
                return true;
            }
            let pin_label = d
                .pin
                .as_ref()
                .and_then(|p| p.label.as_deref())
                .unwrap_or("");
            d.title.to_lowercase().contains(&query)
                || d.description.to_lowercase().contains(&query)
                || pin_label.to_lowercase().contains(&query)
                || d.id.to_lowercase().contains(&query)
        })
        .collect();

    let visible_owned: Vec<DeckSummary> = visible.iter().copied().cloned().collect();
    let pinned_sorted = sort_pinned_decks(&visible_owned);
    let unpinned: Vec<&DeckSummary> = visible.iter().copied().filter(|d| d.pin.is_none()).collect();

    // Template dropdown
    let tmpl_menu_key = "deck/list/template-menu";
    let tmpl_open = s.ui.is_open(tmpl_menu_key);
    let host_fp = host.clone();
    let tmpl_entries: Vec<DropdownEntry> = vec![
        dropdown_menu_item(
            cx,
            tmpl_menu_key,
            "frontpage",
            "Front page",
            DropdownMenuItemProps::default().icon(icons::newspaper(13.0, t.fg_secondary)),
            move |st, tx| {
                trigger_create_deck(
                    st,
                    Some("Front page".to_string()),
                    Some(false),
                    Some("frontpage".to_string()),
                    host_fp.clone(),
                    tx,
                );
            },
        )
        .into(),
    ];

    let tmpl_trigger = button_with(
        cx,
        "deck/list/template-btn",
        btn_icon_label(icons::chevron_down(13.0, t.fg_secondary), "From template"),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm).disabled(creating),
    );
    let tmpl_dropdown = dropdown_menu_with(
        cx,
        tmpl_menu_key,
        tmpl_open,
        tmpl_trigger,
        tmpl_entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(170.0),
    );

    let host_ex = host.clone();
    let example_btn = button_with(
        cx,
        "deck/list/example-btn",
        btn_icon_label(
            icons::sparkles(13.0, t.fg_secondary),
            "Workspace Pulse (Example)",
        ),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm).disabled(creating),
    )
    .on_press(move |st: &mut State, tx: &mut Tx| {
        trigger_create_deck(
            st,
            Some("Workspace Pulse".to_string()),
            Some(true),
            None,
            host_ex.clone(),
            tx,
        );
    });

    let host_new = host.clone();
    let new_btn = button_with(
        cx,
        "deck/list/new-btn",
        btn_icon_label(icons::plus(13.0, t.primary_foreground), "New deck"),
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm).disabled(creating),
    )
    .on_press(move |st: &mut State, tx: &mut Tx| {
        trigger_create_deck(
            st,
            Some("Untitled Deck".to_string()),
            Some(false),
            None,
            host_new.clone(),
            tx,
        );
    });

    // Search box
    let search_box = row()
        .items_center()
        .gap(6.0)
        .w(220.0)
        .child(
            input_with(
                cx,
                "deck/list/search",
                &s.deck.view.list_search,
                InputProps::default()
                    .placeholder("Search decks…")
                    .a11y_label("Search decks"),
            )
            .h(30.0)
            .on_edit(|st: &mut State| &mut st.deck.view.list_search),
        );

    // Header
    let header = row()
        .key("deck/list/header")
        .w_full()
        .min_w(0.0)
        .items_center()
        .flex_wrap()
        .gap(10.0)
        .px(24.0)
        .py(16.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(icons::layers(18.0, t.fg_primary))
                .child(
                    text("Decks")
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text(format!("{}", visible.len()))
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary)
                        .px(6.0)
                        .py(1.5)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2),
                ),
        )
        .child(spacer())
        .child(search_box)
        .child(example_btn)
        .child(tmpl_dropdown)
        .child(new_btn);

    // Body scroll content
    let mut content = col()
        .key("deck/list/body")
        .w_full()
        .max_w(1060.0)
        .gap(20.0)
        .px(24.0)
        .py(20.0);

    if let Some(ref err) = s.deck.view.list_error {
        content = content.child(
            row()
                .key("deck/list/error")
                .w_full()
                .items_center()
                .justify_between()
                .gap(10.0)
                .px(12.0)
                .py(9.0)
                .radius(radius::MD)
                .fill(t.status_danger_fg.alpha(0.10))
                .border(1.0, t.status_danger_fg.alpha(0.30))
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(icons::alert_circle(14.0, t.status_danger_fg))
                        .child(
                            text(err.clone())
                                .font(text_xs(weight::NORMAL))
                                .color(t.status_danger_fg)
                                .wrap(),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        "deck/list/error-dismiss",
                        ButtonContent::Icon(icons::x(12.0, t.status_danger_fg)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs),
                    )
                    .on_press(|st: &mut State, _tx: &mut Tx| {
                        st.deck.view.list_error = None;
                    }),
                ),
        );
    }

    if s.deck.list_loading && !s.deck.list_loaded {
        let tracks: &[GridTrack] = if two_col {
            &[GridTrack::fr(1.0), GridTrack::fr(1.0)]
        } else {
            &[GridTrack::fr(1.0)]
        };
        let mut skel_grid = col().w_full().grid_columns(tracks).gap(12.0);
        for i in 0..4 {
            skel_grid = skel_grid.child(
                col()
                    .key(format!("deck/list/skel/{i}"))
                    .w_full()
                    .h(112.0)
                    .gap(10.0)
                    .padding(14.0)
                    .radius(radius::LG)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(el().w(140.0).h(14.0).radius(4.0).fill(t.bg_layer_2))
                    .child(el().w(220.0).h(11.0).radius(4.0).fill(t.bg_layer_2))
                    .child(spacer())
                    .child(el().w(90.0).h(18.0).radius(radius::FULL).fill(t.bg_layer_2)),
            );
        }
        content = content.child(skel_grid);
    } else if visible.is_empty() {
        let empty = if !query.is_empty() {
            col()
                .key("deck/list/empty-search")
                .w_full()
                .items_center()
                .justify_center()
                .gap(10.0)
                .py(56.0)
                .child(icons::search(22.0, t.fg_tertiary))
                .child(
                    text(format!(
                        "No Decks match \"{}\"",
                        s.deck.view.list_search.text.trim()
                    ))
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_primary),
                )
                .child(
                    button_with(
                        cx,
                        "deck/list/clear-search",
                        ButtonContent::from("Clear search"),
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm),
                    )
                    .on_press(|st: &mut State, _tx: &mut Tx| {
                        st.deck.view.list_search = TextEdit::new("");
                    }),
                )
        } else {
            let host_e1 = host.clone();
            let host_e2 = host.clone();
            let host_e3 = host.clone();
            col()
                .key("deck/list/empty")
                .w_full()
                .items_center()
                .justify_center()
                .gap(14.0)
                .py(64.0)
                .px(24.0)
                .radius(radius::LG)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(
                    row()
                        .w(44.0)
                        .h(44.0)
                        .items_center()
                        .justify_center()
                        .radius(radius::FULL)
                        .fill(t.bg_layer_2)
                        .child(icons::layers(20.0, t.fg_secondary)),
                )
                .child(
                    text("No Decks yet")
                        .font(text_base(weight::SEMIBOLD))
                        .color(t.fg_primary),
                )
                .child(
                    text(DECKS_BLURB)
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_secondary)
                        .max_w(460.0)
                        .wrap(),
                )
                .child(
                    row()
                        .items_center()
                        .flex_wrap()
                        .justify_center()
                        .gap(8.0)
                        .child(
                            button_with(
                                cx,
                                "deck/list/empty-new",
                                btn_icon_label(
                                    icons::plus(13.0, t.primary_foreground),
                                    "New deck",
                                ),
                                ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                                    .disabled(creating),
                            )
                            .on_press(move |st: &mut State, tx: &mut Tx| {
                                trigger_create_deck(
                                    st,
                                    Some("Untitled Deck".to_string()),
                                    Some(false),
                                    None,
                                    host_e1.clone(),
                                    tx,
                                );
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                "deck/list/empty-example",
                                btn_icon_label(
                                    icons::sparkles(13.0, t.fg_secondary),
                                    "Workspace Pulse (Example)",
                                ),
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                    .disabled(creating),
                            )
                            .on_press(move |st: &mut State, tx: &mut Tx| {
                                trigger_create_deck(
                                    st,
                                    Some("Workspace Pulse".to_string()),
                                    Some(true),
                                    None,
                                    host_e2.clone(),
                                    tx,
                                );
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                "deck/list/empty-frontpage",
                                btn_icon_label(
                                    icons::newspaper(13.0, t.fg_secondary),
                                    "Front page template",
                                ),
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                    .disabled(creating),
                            )
                            .on_press(move |st: &mut State, tx: &mut Tx| {
                                trigger_create_deck(
                                    st,
                                    Some("Front page".to_string()),
                                    Some(false),
                                    Some("frontpage".to_string()),
                                    host_e3.clone(),
                                    tx,
                                );
                            }),
                        ),
                )
        };
        content = content.child(empty);
    } else {
        let tracks: &[GridTrack] = if two_col {
            &[GridTrack::fr(1.0), GridTrack::fr(1.0)]
        } else {
            &[GridTrack::fr(1.0)]
        };

        if !pinned_sorted.is_empty() {
            let mut pin_grid = col()
                .key("deck/list/pinned-grid")
                .w_full()
                .grid_columns(tracks)
                .gap(12.0);
            for d in &pinned_sorted {
                pin_grid = pin_grid.child(deck_card(s, cx, d, host, "pinned"));
            }
            content = content.child(
                col()
                    .key("deck/list/pinned-section")
                    .w_full()
                    .gap(10.0)
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .child(icons::pin(12.0, t.fg_tertiary))
                            .child(
                                text("Pinned")
                                    .font(text_xs(weight::SEMIBOLD))
                                    .color(t.fg_secondary),
                            )
                            .child(
                                text(format!("{}", pinned_sorted.len()))
                                    .font(text_px(10.5, 13.0, weight::NORMAL))
                                    .color(t.fg_tertiary),
                            ),
                    )
                    .child(pin_grid),
            );
        }

        if !unpinned.is_empty() {
            let mut all_grid = col()
                .key("deck/list/all-grid")
                .w_full()
                .grid_columns(tracks)
                .gap(12.0);
            for d in &unpinned {
                all_grid = all_grid.child(deck_card(s, cx, d, host, "all"));
            }
            content = content.child(
                col()
                    .key("deck/list/all-section")
                    .w_full()
                    .gap(10.0)
                    .child(
                        row()
                            .items_center()
                            .gap(6.0)
                            .child(
                                text(if pinned_sorted.is_empty() {
                                    "All decks"
                                } else {
                                    "Other decks"
                                })
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.fg_secondary),
                            )
                            .child(
                                text(format!("{}", unpinned.len()))
                                    .font(text_px(10.5, 13.0, weight::NORMAL))
                                    .color(t.fg_tertiary),
                            ),
                    )
                    .child(all_grid),
            );
        }
    }

    let mut root = col()
        .key("deck/list/root")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(t.bg_page)
        .child(header)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec::default())
                .child(content),
        );

    if let Some(ref pin_id) = s.deck.view.list_pin_dialog_deck_id {
        if let Some(modal) = pin_dialog::view(s, cx, pin_id) {
            root = root.child(modal);
        }
    }

    root
}
