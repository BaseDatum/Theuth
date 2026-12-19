//! Notebook detail header action cluster (`NotebookHeaderActions.tsx`).
//!
//! Renders:
//! - `Ask across notebooks` button (opens `AskDialog` with this notebook pre-selected first)
//! - `Overviews ▾` dropdown menu (Briefing, FAQ, Timeline, Mind map, Audio overview; disabled with
//!   `running…` trailing text while that kind is running)
//! - `Open in new window` popout icon button (when `can_popout() && !is_popout_window(cx)`)
//! - `Share` action button
//!
//! Owned by lane `viewer-notebooks`.

#![allow(dead_code, unused_imports, unused_variables)]

use std::collections::HashSet;

use rune::{Align, Color, Cx, El, Side, Tx, row, text};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::panes::lib_popout;
use crate::theme::{text_xs, tok};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, dropdown_menu_item,
    dropdown_menu_with,
};
use crate::ui::tooltip::{TooltipOptions, tooltip_with};
use crate::viewers::notebooks::store;
use crate::wire::types::{OverviewKind, OverviewStatus};

/// Frozen contract signature: renders notebook header actions for `notebook_id`.
pub fn view(s: &State, cx: &mut Cx<State>, notebook_id: &str) -> El {
    view_with_host(s, cx, notebook_id, &ViewHost::FullWindow)
}

/// Renders notebook header actions with explicit `ViewHost`.
pub fn view_with_host(
    s: &State,
    cx: &mut Cx<State>,
    notebook_id: &str,
    _host: &ViewHost,
) -> El {
    let t = tok(cx);
    let nb = &s.viewers.notebooks;
    let nb_id = notebook_id.to_owned();

    // ---- Ask across notebooks ----
    let nb_id_ask = nb_id.clone();
    let ask_btn = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::sparkles(14.0, t.fg_secondary),
            text("Ask across notebooks").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_primary),
        ]),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("notebooks/{notebook_id}/header/ask"))
            .a11y_label("Ask across notebooks"),
    )
    .on_press(move |st: &mut State, tx: &mut Tx| {
        store::open_ask_dialog(st, Some(nb_id_ask.clone()), String::new(), tx);
    });

    // ---- Overviews dropdown ----
    let mut running_kinds: HashSet<OverviewKind> = HashSet::new();
    if let Some(list) = nb.overviews_by_notebook.get(notebook_id) {
        for o in list {
            if o.status == OverviewStatus::Running {
                running_kinds.insert(o.kind);
            }
        }
    }

    let menu_key = format!("notebooks/{notebook_id}/header/overviews-menu");
    let menu_open = s.ui.is_open(&menu_key);
    let overviews_trigger = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::sparkles(14.0, t.fg_secondary),
            text("Overviews").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_primary),
            icons::chevron_down(14.0, t.fg_tertiary),
        ]),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("notebooks/{notebook_id}/header/overviews-trigger"))
            .a11y_label("Generate overview"),
    );

    let mut entries: Vec<DropdownEntry> = Vec::with_capacity(store::ALL_OVERVIEW_KINDS.len());
    for kind in store::ALL_OVERVIEW_KINDS {
        let is_running = running_kinds.contains(&kind);
        let disabled = is_running || nb.overviews_running_mut;
        let nb_id_run = nb_id.clone();
        let mut props = DropdownMenuItemProps::default()
            .icon(overview_kind_icon(kind, t.fg_secondary))
            .disabled(disabled);
        if is_running {
            props = props.trailing(
                text("running…")
                    .font(text_xs(crate::theme::weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        }
        let item = dropdown_menu_item(
            cx,
            &menu_key,
            format!("{menu_key}/{kind:?}"),
            store::overview_label(kind),
            props,
            move |st: &mut State, _tx: &mut Tx| {
                store::run_overview(st, nb_id_run.clone(), kind);
            },
        );
        entries.push(DropdownEntry::Item(item));
    }

    let overviews_menu = dropdown_menu_with(
        cx,
        menu_key,
        menu_open,
        overviews_trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(190.0)
            .a11y_label("Overviews"),
    );

    // ---- Share action ----
    let share_title = store::notebook_row(s, notebook_id)
        .map(|n| n.doc.title.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Untitled notebook".to_owned());
    let share_btn = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::share_2(14.0, t.fg_secondary),
            text("Share").font(text_xs(crate::theme::weight::NORMAL)).color(t.fg_primary),
        ]),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("notebooks/{notebook_id}/header/share"))
            .a11y_label("Share notebook"),
    )
    .on_press(move |st: &mut State, tx: &mut Tx| {
        store::notify_info(
            st,
            format!("Sharing \"{share_title}\" is managed from the shared channels sheet"),
            tx,
        );
    });

    let mut cluster = row()
        .key(format!("notebooks/{notebook_id}/header/actions"))
        .items_center()
        .gap(6.0)
        .shrink_by(0.0)
        .child(ask_btn)
        .child(overviews_menu)
        .child(share_btn);

    // ---- Popout button ----
    if lib_popout::can_popout() && !lib_popout::is_popout_window(cx) {
        let nb_id_pop = nb_id.clone();
        let popout_btn = tooltip_with(
            button_with(
                cx,
                icons::app_window(15.0, t.fg_secondary),
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconSm)
                    .key(format!("notebooks/{notebook_id}/header/popout"))
                    .a11y_label("Open in new window"),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                store::popout_notebook(st, &nb_id_pop, tx);
            }),
            "Open in new window",
            TooltipOptions::default().side(Side::Bottom),
        );
        cluster = cluster.child(popout_btn);
    }

    cluster
}

pub(crate) fn overview_kind_icon(kind: OverviewKind, color: Color) -> El {
    match kind {
        OverviewKind::Briefing => icons::file_text(14.0, color),
        OverviewKind::Faq => icons::message_circle_question(14.0, color),
        OverviewKind::Timeline => icons::calendar_range(14.0, color),
        OverviewKind::MindMap => icons::network(14.0, color),
        OverviewKind::Audio => icons::audio_lines(14.0, color),
    }
}
