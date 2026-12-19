//! Pinned Decks rows (expanded sidebar), rail icons (collapsed rail), and `DeckPinIcons` lookup.
//!
//! Ports `components/sidebar/PinnedDecks.tsx` and `components/decks/DeckPinIcons.ts`.
//! Owned by the `sidebar-desks` lane.

use rune::{Align, Color, Cursor, Cx, El, Side, Tx, col, el};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::project_style;
use crate::sidebar::chrome::sidebar_nav_row;
use crate::sidebar::decks::deck_status_dot;
use crate::sidebar::desks::refresh_decks;
use crate::theme::{self, Tok};
use crate::ui::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, TooltipOptions, dropdown_menu_item,
    dropdown_menu_with, tooltip_with,
};
use crate::wire::methods::DeckPinSet;
use crate::wire::types::{DeckSummary, DecksRuntimeState};

/// Default Deck pin icon key (`DEFAULT_DECK_PIN_ICON` in `DeckPinIcons.ts`).
pub const DEFAULT_DECK_PIN_ICON: &str = "layout-dashboard";

/// Effective sidebar display label for a pinned Deck (`deckPinDisplayLabel` in `DeckPinIcons.ts`).
pub fn deck_pin_display_label(deck: &DeckSummary) -> &str {
    if let Some(custom) = deck
        .pin
        .as_ref()
        .and_then(|p| p.label.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return custom;
    }
    let title = deck.title.trim();
    if !title.is_empty() {
        title
    } else {
        "Untitled Deck"
    }
}

/// Return pinned decks sorted deterministically by `pin.order`, display label, then `id`
/// (`sortPinnedDecks` in `DeckPinIcons.ts`).
pub fn sort_pinned_decks(decks: &[DeckSummary]) -> Vec<&DeckSummary> {
    let mut pinned: Vec<&DeckSummary> = decks.iter().filter(|d| d.pin.is_some()).collect();
    pinned.sort_by(|a, b| {
        let a_pin = a.pin.as_ref().expect("filtered to pinned decks");
        let b_pin = b.pin.as_ref().expect("filtered to pinned decks");

        a_pin
            .order
            .cmp(&b_pin.order)
            .then_with(|| {
                let a_label = a_pin
                    .label
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(a.title.as_str());
                let b_label = b_pin
                    .label
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(b.title.as_str());
                a_label
                    .to_lowercase()
                    .cmp(&b_label.to_lowercase())
                    .then_with(|| a_label.cmp(b_label))
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    pinned
}

/// Resolve a Deck pin accent colour key (`project-*` mineral tokens + legacy aliases)
/// via `crate::new_chat::pickers::project_style`, returning `None` for unset/neutral.
pub fn deck_pin_color(t: Tok, color_key: Option<&str>) -> Option<Color> {
    let trimmed = color_key?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    let bare = lowered.strip_prefix("project-").unwrap_or(&lowered);
    let resolved = project_style::resolve_color_key(Some(bare))?;
    Some(project_style::color_for(Some(resolved.as_str()), &t))
}

/// Normalize PascalCase / camelCase / snake_case / whitespace icon keys to kebab-case
/// (`normalizeIconKey` in `DeckPinIcons.ts`, e.g. `LayoutDashboard` -> `layout-dashboard`).
fn normalize_icon_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len() + 4);
    let mut prev: Option<char> = None;
    for c in trimmed.chars() {
        if c == '_' || c == '-' || c.is_whitespace() {
            if !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
            prev = Some('-');
            continue;
        }
        if c.is_ascii_uppercase()
            && prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
            && !out.ends_with('-')
        {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
        prev = Some(c);
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Resolve a Deck pin icon key (kebab-case, snake_case, or PascalCase) to a `crate::icons` glyph,
/// mapping every icon from `DeckPinIcons.ts` present in `crate::icons` and falling back to
/// `icons::layout_dashboard` for any unmapped or missing key.
pub fn deck_pin_icon(key: Option<&str>, size: f32, color: Color) -> El {
    let Some(raw) = key.map(str::trim).filter(|s| !s.is_empty()) else {
        return icons::layout_dashboard(size, color);
    };
    let normalized = normalize_icon_key(raw);
    match normalized.as_str() {
        "activity" => icons::activity(size, color),
        "alert-triangle" | "triangle-alert" => icons::alert_triangle(size, color),
        "app-window" => icons::app_window(size, color),
        "archive" => icons::archive(size, color),
        "book" => icons::book(size, color),
        "book-open" => icons::book_open(size, color),
        "bookmark" => icons::bookmark(size, color),
        "bot" => icons::bot(size, color),
        "box" => icons::r#box(size, color),
        "brain" => icons::brain(size, color),
        "briefcase" => icons::briefcase(size, color),
        "bug" => icons::bug(size, color),
        "calendar-clock" => icons::calendar_clock(size, color),
        "camera" => icons::camera(size, color),
        "check-square" | "square-check" => icons::check_square(size, color),
        "circle-alert" | "alert-circle" => icons::circle_alert(size, color),
        "circle-check" => icons::circle_check(size, color),
        "clock" => icons::clock(size, color),
        "cloud" => icons::cloud(size, color),
        "code" => icons::code(size, color),
        "coins" => icons::coins(size, color),
        "cpu" => icons::cpu(size, color),
        "database" => icons::database(size, color),
        "eye" => icons::eye(size, color),
        "file-text" => icons::file_text(size, color),
        "film" => icons::film(size, color),
        "flask-conical" => icons::flask_conical(size, color),
        "folder" => icons::folder(size, color),
        "folder-kanban" => icons::folder_kanban(size, color),
        "gauge" => icons::gauge(size, color),
        "git-branch" => icons::git_branch(size, color),
        "globe" => icons::globe(size, color),
        "heart" => icons::heart(size, color),
        "hourglass" => icons::hourglass(size, color),
        "house" => icons::house(size, color),
        "image" => icons::image(size, color),
        "key" => icons::key(size, color),
        "key-round" => icons::key_round(size, color),
        "keyboard" => icons::keyboard(size, color),
        "landmark" => icons::landmark(size, color),
        "laptop" => icons::laptop(size, color),
        "layers" => icons::layers(size, color),
        "layout-dashboard" => icons::layout_dashboard(size, color),
        "lightbulb" => icons::lightbulb(size, color),
        "link-2" | "link2" => icons::link_2(size, color),
        "lock" => icons::lock(size, color),
        "mail" => icons::mail(size, color),
        "message-square" => icons::message_square(size, color),
        "mic" => icons::mic(size, color),
        "monitor" => icons::monitor(size, color),
        "music" => icons::music(size, color),
        "network" => icons::network(size, color),
        "newspaper" => icons::newspaper(size, color),
        "notebook" => icons::notebook(size, color),
        "package" => icons::package(size, color),
        "palette" => icons::palette(size, color),
        "phone" => icons::phone(size, color),
        "pin" => icons::pin(size, color),
        "play" => icons::play(size, color),
        "presentation" => icons::presentation(size, color),
        "qr-code" => icons::qr_code(size, color),
        "radio" => icons::radio(size, color),
        "refresh-cw" => icons::refresh_cw(size, color),
        "rocket" => icons::rocket(size, color),
        "rss" => icons::rss(size, color),
        "scale" => icons::scale(size, color),
        "search" => icons::search(size, color),
        "server" => icons::server(size, color),
        "settings" => icons::settings(size, color),
        "shield" => icons::shield(size, color),
        "shield-check" => icons::shield_check(size, color),
        "sliders-horizontal" => icons::sliders_horizontal(size, color),
        "sparkles" => icons::sparkles(size, color),
        "star" => icons::star(size, color),
        "table" => icons::table(size, color),
        "terminal" => icons::terminal(size, color),
        "timer" => icons::timer(size, color),
        "users" => icons::users(size, color),
        "workflow" => icons::workflow(size, color),
        "wrench" => icons::wrench(size, color),
        "zap" => icons::zap(size, color),
        _ => icons::layout_dashboard(size, color),
    }
}

/// Resolve whether a Deck shows a live/error/pending status dot (`deckStatusDot` in `Decks.tsx`),
/// delegating the semantic dot colour to `crate::sidebar::decks::deck_status_dot`.
fn deck_live_dot(t: Tok, deck: &DeckSummary) -> Option<(Color, &'static str)> {
    match deck.state {
        DecksRuntimeState::Error => Some((deck_status_dot(t, deck.state), "error")),
        DecksRuntimeState::Streaming
        | DecksRuntimeState::Starting
        | DecksRuntimeState::ScheduledIdle => Some((deck_status_dot(t, deck.state), "live")),
        DecksRuntimeState::WaitingApproval => {
            Some((deck_status_dot(t, deck.state), "awaiting approval"))
        }
        DecksRuntimeState::Stopped | DecksRuntimeState::Paused => {
            if deck.pending_rev.is_some() && deck.active_rev.is_none() {
                Some((
                    deck_status_dot(t, DecksRuntimeState::WaitingApproval),
                    "awaiting approval",
                ))
            } else {
                None
            }
        }
    }
}

/// Record a non-panicking TODO notice when opening an unported Deck surface.
fn open_deck_stub(s: &mut State, deck_id: String, label: String) {
    s.sidebar.desks.deck_menu_id = None;
    s.sidebar.shell.active_nav_stub = Some(format!("deck:{deck_id}"));
    s.new_chat.status_notice = Some(format!(
        "TODO: Deck view \"{label}\" ({deck_id}) is not ported yet"
    ));
}

/// Unpin a Deck via `methods::DeckPinSet` with optimistic UI update and rollback on failure.
fn unpin_deck(s: &mut State, deck_id: String) {
    s.sidebar.desks.deck_menu_id = None;
    let prev_pin = s
        .sidebar
        .desks
        .decks
        .iter_mut()
        .find(|d| d.id == deck_id)
        .and_then(|d| d.pin.take());

    let id_for_cb = deck_id.clone();
    s.rpc.call::<DeckPinSet>(
        (deck_id, false, None, None, None, None),
        move |s, res, _tx| match res {
            Ok(updated) => {
                if let Some(slot) = s
                    .sidebar
                    .desks
                    .decks
                    .iter_mut()
                    .find(|d| d.id == updated.id)
                {
                    *slot = updated;
                }
                refresh_decks(s);
            }
            Err(err) => {
                if let Some(old_pin) = prev_pin {
                    if let Some(slot) = s
                        .sidebar
                        .desks
                        .decks
                        .iter_mut()
                        .find(|d| d.id == id_for_cb)
                    {
                        slot.pin = Some(old_pin);
                    }
                }
                s.new_chat.status_notice = Some(format!("Could not unpin deck: {err}"));
            }
        },
    );
}

/// Build the `⋯` / context menu entries for a pinned Deck (`Open`, pane/window stubs, `Unpin`).
fn pinned_deck_menu_entries(
    cx: &Cx<State>,
    t: Tok,
    menu_key: &str,
    deck_id: &str,
    label: &str,
) -> Vec<DropdownEntry> {
    let open_id = deck_id.to_owned();
    let open_label = label.to_owned();
    let open_item = dropdown_menu_item(
        cx,
        menu_key,
        format!("{menu_key}/open"),
        "Open",
        DropdownMenuItemProps::default().icon(icons::external_link(14.0, t.fg_secondary)),
        move |s: &mut State, _tx: &mut Tx| {
            open_deck_stub(s, open_id.clone(), open_label.clone());
        },
    );

    let pane_label = label.to_owned();
    let pane_item = dropdown_menu_item(
        cx,
        menu_key,
        format!("{menu_key}/open-pane"),
        "Open in new pane",
        DropdownMenuItemProps::default().icon(icons::columns_2(14.0, t.fg_secondary)),
        move |s: &mut State, _tx: &mut Tx| {
            s.sidebar.desks.deck_menu_id = None;
            s.new_chat.status_notice = Some(format!(
                "TODO: Open \"{pane_label}\" in split pane is not ported yet"
            ));
        },
    );

    let win_label = label.to_owned();
    let win_item = dropdown_menu_item(
        cx,
        menu_key,
        format!("{menu_key}/open-window"),
        "Open in new window",
        DropdownMenuItemProps::default().icon(icons::app_window(14.0, t.fg_secondary)),
        move |s: &mut State, _tx: &mut Tx| {
            s.sidebar.desks.deck_menu_id = None;
            s.new_chat.status_notice = Some(format!(
                "TODO: Pop-out window for \"{win_label}\" is not ported yet"
            ));
        },
    );

    let unpin_id = deck_id.to_owned();
    let unpin_item = dropdown_menu_item(
        cx,
        menu_key,
        format!("{menu_key}/unpin"),
        "Unpin",
        DropdownMenuItemProps::default()
            .destructive()
            .icon(icons::pin_off(14.0, t.destructive)),
        move |s: &mut State, _tx: &mut Tx| {
            unpin_deck(s, unpin_id.clone());
        },
    );

    vec![
        DropdownEntry::Item(open_item),
        DropdownEntry::Item(pane_item),
        DropdownEntry::Item(win_item),
        DropdownEntry::Separator,
        DropdownEntry::Item(unpin_item),
    ]
}

/// Render pinned deck rows in the expanded sidebar nav list (`None` when no decks are pinned).
pub fn pinned_decks_rows(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let pinned = sort_pinned_decks(&s.sidebar.desks.decks);
    if pinned.is_empty() {
        return None;
    }

    let t = *theme::tok(cx);
    let mut list = col()
        .key("sidebar/pinned-decks")
        .w_full()
        .min_w(0.0)
        .gap(4.0);

    for deck in pinned {
        let label = deck_pin_display_label(deck);
        let active_tag = format!("deck:{}", deck.id);
        let active = s.sidebar.shell.active_nav_stub.as_deref() == Some(active_tag.as_str());
        let menu_open = s.sidebar.shell.open
            && s.sidebar.desks.deck_menu_id.as_deref() == Some(deck.id.as_str());

        let pin = deck.pin.as_ref();
        let default_icon_fg = if active {
            t.sidebar_accent_foreground
        } else {
            t.sidebar_foreground
        };
        let icon_color =
            deck_pin_color(t, pin.and_then(|p| p.color.as_deref())).unwrap_or(default_icon_fg);
        let icon = deck_pin_icon(pin.map(|p| p.icon.as_str()), 16.0, icon_color);
        let dot = deck_live_dot(t, deck);

        let menu_key = format!("sidebar/pinned-deck-menu/{}", deck.id);
        let trigger_key = format!("sidebar/pinned-deck-menu-trigger/{}", deck.id);
        let toggle_id = deck.id.clone();

        let mut more_btn = el()
            .key(trigger_key)
            .role("button")
            .label(format!("Deck options for {label}"))
            .pin(None, Some(6.0), Some(6.0), None)
            .size(24.0, 24.0)
            .radius(6.0)
            .center()
            .fill(if menu_open {
                t.accent
            } else {
                t.sidebar_accent
            })
            .hover_fill(t.accent)
            .press_fill(t.accent)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 0.0, t.sidebar_ring)
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                if s.sidebar.desks.deck_menu_id.as_deref() == Some(toggle_id.as_str()) {
                    s.sidebar.desks.deck_menu_id = None;
                } else {
                    s.sidebar.desks.deck_menu_id = Some(toggle_id.clone());
                }
            })
            .child(icons::more_horizontal(
                14.0,
                if menu_open {
                    t.accent_foreground
                } else {
                    t.fg_tertiary
                },
            ));

        more_btn = if menu_open {
            more_btn.opacity(1.0)
        } else {
            more_btn.group_opacity(0.0, 1.0)
        };

        let entries = pinned_deck_menu_entries(cx, t, &menu_key, &deck.id, label);
        let menu = dropdown_menu_with(
            cx,
            menu_key,
            menu_open,
            more_btn,
            entries,
            DropdownMenuProps::default()
                .side(Side::Bottom)
                .align(Align::End)
                .wire_trigger_toggle(false)
                .a11y_label(format!("Deck options for {label}"))
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    s.sidebar.desks.deck_menu_id = None;
                }),
        );

        let trailing = dot.map(|(dot_color, dot_label)| {
            el().key(format!("sidebar/pinned-deck-dot/{}", deck.id))
                .size(6.0, 6.0)
                .radius(9999.0)
                .fill(dot_color)
                .help(dot_label)
        });

        let nav_key = format!("sidebar/pinned-deck/{}", deck.id);
        let press_id = deck.id.clone();
        let press_label = label.to_owned();
        let nav_row = sidebar_nav_row(
            cx,
            &nav_key,
            icon,
            label,
            active,
            trailing,
            move |s: &mut State, _tx: &mut Tx| {
                open_deck_stub(s, press_id.clone(), press_label.clone());
            },
        );

        let ctx_id = deck.id.clone();
        let wrapped = el()
            .key(format!("sidebar/pinned-deck-row/{}", deck.id))
            .w_full()
            .h(36.0)
            .min_w(0.0)
            .hover_group()
            .on_secondary_press(move |s: &mut State, _pt, _tx: &mut Tx| {
                s.sidebar.desks.deck_menu_id = Some(ctx_id.clone());
            })
            .child(nav_row)
            .child(menu);

        list = list.child(wrapped);
    }

    Some(list)
}

/// Render pinned deck icon buttons in the collapsed 56 pt rail (`None` when no decks are pinned).
pub fn pinned_decks_rail(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let pinned = sort_pinned_decks(&s.sidebar.desks.decks);
    if pinned.is_empty() {
        return None;
    }

    let t = *theme::tok(cx);
    let mut rail_col = col()
        .key("sidebar/pinned-decks-rail")
        .w_full()
        .items_center()
        .gap(4.0);

    for deck in pinned {
        let label = deck_pin_display_label(deck);
        let active_tag = format!("deck:{}", deck.id);
        let active = s.sidebar.shell.active_nav_stub.as_deref() == Some(active_tag.as_str());
        let menu_open = !s.sidebar.shell.open
            && s.sidebar.desks.deck_menu_id.as_deref() == Some(deck.id.as_str());

        let pin = deck.pin.as_ref();
        let default_icon_fg = if active || menu_open {
            t.sidebar_accent_foreground
        } else {
            t.fg_secondary
        };
        let icon_color =
            deck_pin_color(t, pin.and_then(|p| p.color.as_deref())).unwrap_or(default_icon_fg);
        let dot = deck_live_dot(t, deck);

        let mut icon_box = el()
            .size(18.0, 18.0)
            .center()
            .child(deck_pin_icon(pin.map(|p| p.icon.as_str()), 18.0, icon_color));

        if let Some((dot_color, _dot_label)) = dot {
            icon_box = icon_box.child(
                el().key(format!("sidebar/pinned-deck-rail-dot/{}", deck.id))
                    .size(6.0, 6.0)
                    .radius(9999.0)
                    .fill(dot_color)
                    .outline(2.0, 0.0, t.sidebar)
                    .pin(None, Some(-2.0), Some(-2.0), None)
                    .a11y_hidden(),
            );
        }

        let press_id = deck.id.clone();
        let press_label = label.to_owned();
        let ctx_id = deck.id.clone();

        let btn = el()
            .key(format!("sidebar/pinned-deck-rail/{}", deck.id))
            .role("button")
            .label(label.to_owned())
            .size(36.0, 36.0)
            .radius(10.0)
            .center()
            .fill(if active || menu_open {
                t.sidebar_accent
            } else {
                Color::TRANSPARENT
            })
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 0.0, t.sidebar_ring)
            .press_on_return()
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                open_deck_stub(s, press_id.clone(), press_label.clone());
            })
            .on_secondary_press(move |s: &mut State, _pt, _tx: &mut Tx| {
                s.sidebar.desks.deck_menu_id = Some(ctx_id.clone());
            })
            .child(icon_box);

        let tip_text = match dot {
            Some((_, dot_label)) => format!("{label} · {dot_label}"),
            None => label.to_owned(),
        };
        let with_tip = tooltip_with(btn, tip_text, TooltipOptions::default().side(Side::Right));

        let menu_key = format!("sidebar/pinned-deck-rail-menu/{}", deck.id);
        let entries = pinned_deck_menu_entries(cx, t, &menu_key, &deck.id, label);
        let item = dropdown_menu_with(
            cx,
            menu_key,
            menu_open,
            with_tip,
            entries,
            DropdownMenuProps::default()
                .side(Side::Right)
                .align(Align::Start)
                .side_offset(8.0)
                .wire_trigger_toggle(false)
                .a11y_label(format!("Deck options for {label}"))
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    s.sidebar.desks.deck_menu_id = None;
                }),
        );

        rail_col = rail_col.child(item);
    }

    Some(rail_col)
}
