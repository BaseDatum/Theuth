//! Unified Library page — token omnibox, multi-select type chips, filter/sort/grouping bar,
//! virtualized dense rows, Web Archives grid toggle, `+ New` creation menu, partial-error
//! banners, and delete confirmation dialog.
//!
//! Ports `crates/desktop/ui/src/routes/library.tsx` and
//! `crates/desktop/ui/src/components/library/UnifiedLibrary.tsx`.
//!
//! INVARIANT: Secrets NEVER appear in chips, counts, omnibox tokens, suggestions, or list rows.
//!
//! Owned by lane `library-ui`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{
    Align, Color, Cursor, Cx, El, EscapeBand, FocusGroupAxis, Key, KeyEvent, LoopSpec, Orientation,
    ScrollSpec, Side, TextEdit, Tx, col, el, row, spacer, text, text_input,
};

use crate::app::State;
use crate::icons;
use crate::library::filter::{self, FilterToken, LibrarySort, UpdatedWindow};
use crate::library::items;
use crate::library::omnibox;
use crate::library::origin;
use crate::library::overview;
use crate::library::page;
use crate::library::router::{self, ViewHost};
use crate::library::scrollable_chip_row::{self, ChipRowOpts};
use crate::library::sources_registry::{
    self, LibraryItemType, LibraryRow, LibrarySubType, RowAction, RowStatusTone,
};
use crate::library::web_archive_grid;
use crate::new_chat::pickers::defaults::MAIN_ID;
use crate::new_chat::pickers::project_style::{color_for, project_icon, render_project_glyph};
use crate::panes::DropEdge;
use crate::status::{NoticeItem, NoticeKind};
use crate::theme::{Tok, text_px, text_sm, text_xs, tok, tok_for, weight};
use crate::ui::{
    ButtonContent, ButtonProps, ButtonSize, ButtonVariant, DialogFooterProps, DialogProps,
    DropdownEntry, DropdownItemVariant, DropdownMenuItemProps, DropdownMenuProps, OVERLAY_POPOVERS,
    SelectEntry, SelectOption, SelectProps, SelectSize, apply_shadow_md, button, button_with,
    dialog_description, dialog_footer, dialog_header, dialog_title, dialog_with,
    dropdown_menu_item, dropdown_menu_separator, dropdown_menu_with, popover_transition, radius_md,
    select_with,
};
use crate::wire::methods;

const LIBRARY_ROW_HEIGHT: f32 = 44.0;
const LIBRARY_GROUP_HEADER_HEIGHT: f32 = 28.0;
const NEW_MENU_KEY: &str = "library/new-menu";
const ROW_MENU_KEY: &str = "library/row-menu";
const DELETE_DIALOG_KEY: &str = "library/delete-confirm";
const PROJECT_SELECT_KEY: &str = "library/filter-project";
const UPDATED_SELECT_KEY: &str = "library/filter-updated";
const SORT_SELECT_KEY: &str = "library/sort-select";
const ARCHIVE_URL_INPUT_KEY: &str = "library/archive-url-input";
const VIRTUAL_LIST_KEY: &str = "library/virtual-list";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ArchiveLayoutMode {
    #[default]
    Grid,
    List,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LibraryGrouping {
    #[default]
    None,
    Date,
    Project,
}

#[derive(Default)]
pub struct UnifiedLibraryUiState {
    pub tokens: Vec<FilterToken>,
    pub free_text: String,
    pub sort: LibrarySort,
    pub archive_layout: ArchiveLayoutMode,
    pub selected_index: Option<usize>,
    pub new_menu_open: bool,
    pub archive_url_open: bool,
    pub archive_url_draft: String,
    pub archive_url_busy: bool,
    pub row_menu_key: Option<String>,
    pub delete_confirm_key: Option<String>,
    pub space_lens_bypassed: bool,
    pub(crate) grouping: LibraryGrouping,
    pub(crate) archive_url_edit: TextEdit,
    pub(crate) creating: bool,
    pub(crate) deleting_key: Option<String>,
}

// ---------------------------------------------------------------------------
// Helpers: icons, notices, space lens, filtering, grouping, row dispatch
// ---------------------------------------------------------------------------

fn kind_icon(item_type: LibraryItemType, size: f32, color: Color) -> El {
    match item_type {
        LibraryItemType::Artifact => icons::file_text(size, color),
        LibraryItemType::Archive => icons::globe(size, color),
        LibraryItemType::Knowledge => icons::book_open(size, color),
        LibraryItemType::Skill => icons::sparkles(size, color),
        LibraryItemType::Note => icons::sticky_note(size, color),
        LibraryItemType::Board => icons::layout_dashboard(size, color),
        LibraryItemType::Whiteboard => icons::presentation(size, color),
        LibraryItemType::Deck => icons::layers(size, color),
        LibraryItemType::Terminal => icons::terminal(size, color),
        LibraryItemType::Notebook => icons::notebook(size, color),
        LibraryItemType::Ask => icons::message_circle_question(size, color),
        LibraryItemType::Meeting => icons::mic(size, color),
        LibraryItemType::Brief => icons::scroll_text(size, color),
    }
}

fn push_toast(s: &mut State, kind: NoticeKind, text: impl Into<String>) {
    crate::status::store::push_notice(
        s,
        NoticeItem {
            id: String::new(),
            kind,
            text: text.into(),
            detail: None,
            created_ms: 0,
            expires_ms: None,
            action_label: None,
            cancel_label: None,
        },
    );
}

fn active_space_lens(s: &State) -> Option<(&str, &[String])> {
    if s.pickers.active_lens_id == MAIN_ID || s.pickers.active_lens_id.is_empty() {
        return None;
    }
    s.pickers
        .lenses
        .iter()
        .find(|l| l.id == s.pickers.active_lens_id)
        .and_then(|l| l.projects.as_deref().map(|ps| (l.name.as_str(), ps)))
}

fn effective_space_projects(s: &State) -> Option<&[String]> {
    if s.library.ui.space_lens_bypassed {
        return None;
    }
    let has_explicit_project = s
        .library
        .ui
        .tokens
        .iter()
        .any(|t| matches!(t, FilterToken::Project(_)));
    if has_explicit_project {
        return None;
    }
    active_space_lens(s).map(|(_, ps)| ps)
}

fn row_stable_key(row: &LibraryRow) -> String {
    format!("lib-row:{}:{}", row.item_type as u8, row.id)
}

fn row_more_btn_key(row: &LibraryRow) -> String {
    format!("lib-row-more:{}:{}", row.item_type as u8, row.id)
}

fn current_library_return_path(s: &State) -> String {
    let mut parts: Vec<String> = s
        .library
        .ui
        .tokens
        .iter()
        .map(filter::format_token)
        .collect();
    let trimmed = s.library.ui.free_text.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed.to_owned());
    }
    if parts.is_empty() {
        "/library".to_owned()
    } else {
        format!("/library?q={}", parts.join(" "))
    }
}

fn dispatch_row_action(
    s: &mut State,
    row: &LibraryRow,
    action: RowAction,
    host: &ViewHost,
    tx: &mut Tx,
) {
    if matches!(action, RowAction::Open) && !host.is_tiled() {
        let return_path = current_library_return_path(s);
        origin::set_origin(s, return_path, "Library");
    }
    if matches!(action, RowAction::CopyLink) {
        let link = if row.route_path.is_empty() {
            row.id.clone()
        } else {
            row.route_path.clone()
        };
        tx.copy(link);
        push_toast(s, NoticeKind::Info, "Copied link");
        return;
    }
    if let Some(src) = sources_registry::all_sources()
        .iter()
        .find(|src| src.item_type() == row.item_type)
    {
        src.execute_action(s, row, action, tx);
        return;
    }
    if matches!(action, RowAction::Open) && !row.route_path.is_empty() {
        router::navigate_in_host(s, host, &row.route_path, tx);
    }
}

struct ComputedView<'a> {
    filtered: Vec<&'a LibraryRow>,
    base_total: usize,
    counts_by_type: BTreeMap<LibraryItemType, usize>,
    counts_by_sub: BTreeMap<String, usize>,
}

fn compute_filtered<'a>(s: &'a State) -> ComputedView<'a> {
    let all = items::all_rows(s);
    let space_projects = effective_space_projects(s);
    let now_ms = s.library.items.now_ms;

    let tokens_without_type_or_sub: Vec<FilterToken> = s
        .library
        .ui
        .tokens
        .iter()
        .filter(|t| !matches!(t, FilterToken::Type(_) | FilterToken::Sub(_)))
        .cloned()
        .collect();

    let tokens_without_sub: Vec<FilterToken> = s
        .library
        .ui
        .tokens
        .iter()
        .filter(|t| !matches!(t, FilterToken::Sub(_)))
        .cloned()
        .collect();

    let mut counts_by_type: BTreeMap<LibraryItemType, usize> = BTreeMap::new();
    let mut base_total = 0usize;
    let mut counts_by_sub: BTreeMap<String, usize> = BTreeMap::new();
    let mut filtered: Vec<&'a LibraryRow> = Vec::new();

    for row in all {
        // Count per-type ignoring `type:` and `sub:` filters (so picking one chip keeps siblings).
        if filter::matches_row(
            row,
            &tokens_without_type_or_sub,
            &s.library.ui.free_text,
            space_projects,
            now_ms,
        ) {
            base_total += 1;
            *counts_by_type.entry(row.item_type).or_insert(0) += 1;
        }

        // Count per-sub-type ignoring `sub:` filter itself (keeping sibling sub-types visible).
        if let Some(sub) = &row.sub_type {
            if filter::matches_row(
                row,
                &tokens_without_sub,
                &s.library.ui.free_text,
                space_projects,
                now_ms,
            ) {
                *counts_by_sub.entry(sub.clone()).or_insert(0) += 1;
            }
        }

        // Full match
        if filter::matches_row(
            row,
            &s.library.ui.tokens,
            &s.library.ui.free_text,
            space_projects,
            now_ms,
        ) {
            filtered.push(row);
        }
    }

    filter::sort_rows(&mut filtered, s.library.ui.sort);

    ComputedView {
        filtered,
        base_total,
        counts_by_type,
        counts_by_sub,
    }
}

#[derive(Clone)]
enum VirtualEntry {
    GroupHeader {
        id: String,
        label: String,
        count: usize,
    },
    Item {
        item_index: usize,
        row: LibraryRow,
    },
}

fn date_bucket(updated_ms: u64, now_ms: u64) -> (&'static str, &'static str) {
    if updated_ms == 0 || now_ms == 0 {
        return ("earlier", "Earlier");
    }
    let delta_ms = now_ms.saturating_sub(updated_ms);
    const DAY_MS: u64 = 86_400_000;
    if delta_ms < DAY_MS {
        ("today", "Today")
    } else if delta_ms < 2 * DAY_MS {
        ("yesterday", "Yesterday")
    } else if delta_ms < 7 * DAY_MS {
        ("week", "This week")
    } else {
        ("earlier", "Earlier")
    }
}

fn build_virtual_entries(
    rows: &[&LibraryRow],
    grouping: LibraryGrouping,
    now_ms: u64,
) -> Vec<VirtualEntry> {
    match grouping {
        LibraryGrouping::None => rows
            .iter()
            .enumerate()
            .map(|(idx, r)| VirtualEntry::Item {
                item_index: idx,
                row: (*r).clone(),
            })
            .collect(),
        LibraryGrouping::Date => {
            let order = [
                ("today", "Today"),
                ("yesterday", "Yesterday"),
                ("week", "This week"),
                ("earlier", "Earlier"),
            ];
            let mut buckets: BTreeMap<&'static str, Vec<(usize, &LibraryRow)>> = BTreeMap::new();
            for (idx, r) in rows.iter().enumerate() {
                let (k, _) = date_bucket(r.updated_ms, now_ms);
                buckets.entry(k).or_default().push((idx, r));
            }
            let mut out = Vec::with_capacity(rows.len() + 4);
            for (k, label) in order {
                if let Some(items_in_bucket) = buckets.remove(k) {
                    out.push(VirtualEntry::GroupHeader {
                        id: format!("date:{k}"),
                        label: label.to_owned(),
                        count: items_in_bucket.len(),
                    });
                    for (idx, r) in items_in_bucket {
                        out.push(VirtualEntry::Item {
                            item_index: idx,
                            row: (*r).clone(),
                        });
                    }
                }
            }
            out
        }
        LibraryGrouping::Project => {
            let mut by_proj: BTreeMap<String, Vec<(usize, &LibraryRow)>> = BTreeMap::new();
            let mut unfiled: Vec<(usize, &LibraryRow)> = Vec::new();
            for (idx, r) in rows.iter().enumerate() {
                match r.project.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
                    Some(p) => by_proj.entry(p.to_owned()).or_default().push((idx, r)),
                    None => unfiled.push((idx, r)),
                }
            }
            let mut out = Vec::with_capacity(rows.len() + by_proj.len() + 1);
            for (proj, group_items) in by_proj {
                out.push(VirtualEntry::GroupHeader {
                    id: format!("proj:{proj}"),
                    label: proj,
                    count: group_items.len(),
                });
                for (idx, r) in group_items {
                    out.push(VirtualEntry::Item {
                        item_index: idx,
                        row: (*r).clone(),
                    });
                }
            }
            if !unfiled.is_empty() {
                out.push(VirtualEntry::GroupHeader {
                    id: "proj:__unfiled".to_owned(),
                    label: "Unfiled".to_owned(),
                    count: unfiled.len(),
                });
                for (idx, r) in unfiled {
                    out.push(VirtualEntry::Item {
                        item_index: idx,
                        row: (*r).clone(),
                    });
                }
            }
            out
        }
    }
}

fn active_project_for_create(s: &State) -> Option<String> {
    s.library.ui.tokens.iter().find_map(|t| match t {
        FilterToken::Project(p) => Some(p.clone()),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Creation & Archive URL RPC actions
// ---------------------------------------------------------------------------

fn create_note(s: &mut State, host: ViewHost) {
    if s.library.ui.creating {
        return;
    }
    s.library.ui.creating = true;
    let project = active_project_for_create(s);
    s.rpc.call::<methods::DocCreate>(
        ("Untitled note".to_owned(), None, project),
        move |s, res, tx| {
            s.library.ui.creating = false;
            match res {
                Ok(doc) => {
                    items::refresh_source(s, "notes");
                    let path = format!("/notes/{}", doc.id);
                    router::navigate_in_host(s, &host, &path, tx);
                }
                Err(err) => push_toast(s, NoticeKind::Error, err.message),
            }
        },
    );
}

fn create_whiteboard(s: &mut State, host: ViewHost) {
    if s.library.ui.creating {
        return;
    }
    s.library.ui.creating = true;
    let project = active_project_for_create(s);
    s.rpc.call::<methods::WhiteboardCreate>(
        (Some("Untitled whiteboard".to_owned()), project),
        move |s, res, tx| {
            s.library.ui.creating = false;
            match res {
                Ok(wb) => {
                    items::refresh_source(s, "whiteboards");
                    let path = format!("/whiteboards/{}", wb.doc);
                    router::navigate_in_host(s, &host, &path, tx);
                }
                Err(err) => push_toast(s, NoticeKind::Error, err.message),
            }
        },
    );
}

fn create_deck(s: &mut State, host: ViewHost, title: Option<String>, template: Option<String>) {
    if s.library.ui.creating {
        return;
    }
    s.library.ui.creating = true;
    let project = active_project_for_create(s);
    s.rpc.call::<methods::DeckCreate>(
        (title, None, None, project, template),
        move |s, res, tx| {
            s.library.ui.creating = false;
            match res {
                Ok(detail) => {
                    items::refresh_source(s, "decks");
                    let path = format!("/decks/{}", detail.doc.doc_id);
                    router::navigate_in_host(s, &host, &path, tx);
                }
                Err(err) => push_toast(s, NoticeKind::Error, err.message),
            }
        },
    );
}

fn create_notebook(s: &mut State, host: ViewHost) {
    if s.library.ui.creating {
        return;
    }
    s.library.ui.creating = true;
    let project = active_project_for_create(s);
    s.rpc.call::<methods::NotebookCreate>(
        ("Untitled notebook".to_owned(), None, project),
        move |s, res, tx| {
            s.library.ui.creating = false;
            match res {
                Ok(nb) => {
                    items::refresh_source(s, "notebooks");
                    let path = format!("/notebooks/{}", nb.doc.id);
                    router::navigate_in_host(s, &host, &path, tx);
                }
                Err(err) => push_toast(s, NoticeKind::Error, err.message),
            }
        },
    );
}

fn create_terminal(s: &mut State, host: ViewHost) {
    if s.library.ui.creating {
        return;
    }
    s.library.ui.creating = true;
    s.rpc
        .call::<methods::EngineShell>((None, None, None, None), move |s, res, tx| {
            s.library.ui.creating = false;
            match res {
                Ok(sh) => {
                    items::refresh_source(s, "terminals");
                    let path = format!("/terminals/{}/{}", sh.engine, sh.shell);
                    router::navigate_in_host(s, &host, &path, tx);
                }
                Err(err) => push_toast(s, NoticeKind::Error, err.message),
            }
        });
}

fn submit_archive_url(s: &mut State) {
    let url = s.library.ui.archive_url_edit.text.trim().to_owned();
    if url.is_empty() || s.library.ui.archive_url_busy {
        return;
    }
    s.library.ui.archive_url_busy = true;
    s.library.ui.archive_url_draft = url.clone();
    s.rpc.call::<methods::WebArchiveCapture>(
        (url, None, None, None, None, None),
        move |s, res, _tx| {
            s.library.ui.archive_url_busy = false;
            match res {
                Ok(cap) => {
                    s.library.ui.archive_url_open = false;
                    s.library.ui.archive_url_draft.clear();
                    s.library.ui.archive_url_edit.text.clear();
                    s.library.ui.archive_url_edit.anchor = 0;
                    s.library.ui.archive_url_edit.focus = 0;
                    items::refresh_source(s, "web_archives");
                    let msg = if cap.status.eq_ignore_ascii_case("unchanged") {
                        "Already archived (unchanged)".to_owned()
                    } else {
                        format!("Archived {}", cap.title)
                    };
                    push_toast(s, NoticeKind::Done, msg);
                }
                Err(err) => push_toast(s, NoticeKind::Error, err.message),
            }
        },
    );
}

// ---------------------------------------------------------------------------
// Keyboard navigation (`unified_library::on_key`)
// ---------------------------------------------------------------------------

/// Frozen seam: handle keyboard shortcuts on `/library` (`/`, omnibox keys, `↑`/`↓`/`Enter`/`⌘+Enter`/`Esc`).
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    // Modal / popover Escape dismissals first.
    if k.key == Key::Escape {
        if s.library.ui.delete_confirm_key.is_some() {
            s.library.ui.delete_confirm_key = None;
            return true;
        }
        if s.library.ui.row_menu_key.is_some() {
            s.library.ui.row_menu_key = None;
            return true;
        }
        if s.library.ui.archive_url_open {
            s.library.ui.archive_url_open = false;
            return true;
        }
    }

    // Omnibox shortcuts (`/` global focus, plus ↑/↓/Tab/Enter/Backspace/Esc while focused).
    if omnibox::on_key(s, k, tx) {
        return true;
    }

    if tx.text_focused() {
        return false;
    }

    // List keyboard navigation (`↑`, `↓`, `Enter`, `⌘+Enter`, `Escape`).
    let rows_snapshot: Vec<LibraryRow> = {
        let computed = compute_filtered(s);
        computed.filtered.into_iter().cloned().collect()
    };

    if rows_snapshot.is_empty() {
        return false;
    }

    match k.key {
        Key::Down if !k.mods.cmd && !k.mods.ctrl && !k.mods.alt => {
            let next = match s.library.ui.selected_index {
                None => 0,
                Some(cur) => (cur + 1).min(rows_snapshot.len() - 1),
            };
            s.library.ui.selected_index = Some(next);
            let target_key = row_stable_key(&rows_snapshot[next]);
            tx.scroll_into_view(&target_key);
            true
        }
        Key::Up if !k.mods.cmd && !k.mods.ctrl && !k.mods.alt => {
            let next = match s.library.ui.selected_index {
                None => rows_snapshot.len() - 1,
                Some(cur) => cur.saturating_sub(1),
            };
            s.library.ui.selected_index = Some(next);
            let target_key = row_stable_key(&rows_snapshot[next]);
            tx.scroll_into_view(&target_key);
            true
        }
        Key::Enter => {
            if let Some(idx) = s.library.ui.selected_index {
                if let Some(target_row) = rows_snapshot.get(idx) {
                    let action = if k.mods.cmd {
                        RowAction::OpenInPane(Some(DropEdge::Right))
                    } else {
                        RowAction::Open
                    };
                    dispatch_row_action(s, target_row, action, &ViewHost::FullWindow, tx);
                    return true;
                }
            }
            false
        }
        Key::Escape => {
            if s.library.ui.selected_index.is_some() {
                s.library.ui.selected_index = None;
                return true;
            }
            false
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Sub-components: Header, Type Chips, Secondary Filter Bar, Rows, Menus, Modals
// ---------------------------------------------------------------------------

fn render_header(
    s: &State,
    cx: &mut Cx<State>,
    host: &ViewHost,
    any_loading: bool,
) -> El {
    let t = tok(cx);
    let tiled = host.is_tiled();
    let pad_l = page::header_left_pad(s, cx, host, tiled);

    // Refresh button
    let mut refresh_icon = icons::refresh_cw(14.0, t.fg_secondary);
    if any_loading {
        refresh_icon = refresh_icon.looping(LoopSpec::rotation(1.0).essential(true));
    }
    let refresh_btn = button_with(
        cx,
        ButtonContent::Icon(refresh_icon),
        ButtonProps::default()
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .key("library/refresh-btn")
            .a11y_label("Refresh library"),
    )
    .help("Refresh library")
    .on_press(|s: &mut State, _tx: &mut Tx| {
        items::refresh_all(s);
    });

    // `+ New` dropdown menu
    let creating = s.library.ui.creating;
    let new_trigger = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::plus(14.0, t.fg_inverse).shrink_by(0.0),
            text("New")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_inverse)
                .shrink_by(0.0),
        ]),
        ButtonProps::default()
            .variant(ButtonVariant::Default)
            .size(ButtonSize::Sm)
            .has_svg(true)
            .key("library/new-trigger")
            .a11y_label("Create new library item"),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        s.library.ui.new_menu_open = !s.library.ui.new_menu_open;
    });

    let h_note = host.clone();
    let h_wb = host.clone();
    let h_deck = host.clone();
    let h_fp = host.clone();
    let h_nb = host.clone();
    let h_term = host.clone();
    let h_meet = host.clone();
    let h_skills = host.clone();

    let new_entries: Vec<DropdownEntry> = vec![
        dropdown_menu_item(
            cx,
            NEW_MENU_KEY,
            "new-note",
            "New note",
            DropdownMenuItemProps::default()
                .icon(icons::sticky_note(14.0, t.fg_secondary))
                .disabled(creating),
            move |s: &mut State, _tx: &mut Tx| {
                s.library.ui.new_menu_open = false;
                create_note(s, h_note.clone());
            },
        )
        .into(),
        dropdown_menu_item(
            cx,
            NEW_MENU_KEY,
            "new-whiteboard",
            "New whiteboard",
            DropdownMenuItemProps::default()
                .icon(icons::presentation(14.0, t.fg_secondary))
                .disabled(creating),
            move |s: &mut State, _tx: &mut Tx| {
                s.library.ui.new_menu_open = false;
                create_whiteboard(s, h_wb.clone());
            },
        )
        .into(),
        dropdown_menu_item(
            cx,
            NEW_MENU_KEY,
            "new-deck",
            "New deck",
            DropdownMenuItemProps::default()
                .icon(icons::layers(14.0, t.fg_secondary))
                .disabled(creating),
            move |s: &mut State, _tx: &mut Tx| {
                s.library.ui.new_menu_open = false;
                create_deck(s, h_deck.clone(), Some("Untitled Deck".to_owned()), None);
            },
        )
        .into(),
        dropdown_menu_item(
            cx,
            NEW_MENU_KEY,
            "new-front-page",
            "Front page (template)",
            DropdownMenuItemProps::default()
                .icon(icons::newspaper(14.0, t.fg_secondary))
                .disabled(creating),
            move |s: &mut State, _tx: &mut Tx| {
                s.library.ui.new_menu_open = false;
                create_deck(s, h_fp.clone(), None, Some("front-page".to_owned()));
            },
        )
        .into(),
        dropdown_menu_item(
            cx,
            NEW_MENU_KEY,
            "new-notebook",
            "New notebook",
            DropdownMenuItemProps::default()
                .icon(icons::notebook(14.0, t.fg_secondary))
                .disabled(creating),
            move |s: &mut State, _tx: &mut Tx| {
                s.library.ui.new_menu_open = false;
                create_notebook(s, h_nb.clone());
            },
        )
        .into(),
        dropdown_menu_item(
            cx,
            NEW_MENU_KEY,
            "new-terminal",
            "New terminal",
            DropdownMenuItemProps::default()
                .icon(icons::terminal(14.0, t.fg_secondary))
                .disabled(creating),
            move |s: &mut State, _tx: &mut Tx| {
                s.library.ui.new_menu_open = false;
                create_terminal(s, h_term.clone());
            },
        )
        .into(),
        DropdownEntry::Separator,
        dropdown_menu_item(
            cx,
            NEW_MENU_KEY,
            "start-meeting",
            "Start meeting…",
            DropdownMenuItemProps::default().icon(icons::mic(14.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                s.library.ui.new_menu_open = false;
                router::navigate_in_host(s, &h_meet, "/meetings/new", tx);
            },
        )
        .into(),
        dropdown_menu_item(
            cx,
            NEW_MENU_KEY,
            "manage-skills",
            "Manage skills…",
            DropdownMenuItemProps::default().icon(icons::sparkles(14.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                s.library.ui.new_menu_open = false;
                router::navigate_in_host(s, &h_skills, "/skills", tx);
            },
        )
        .into(),
    ];

    let new_menu = dropdown_menu_with(
        cx,
        NEW_MENU_KEY,
        s.library.ui.new_menu_open,
        new_trigger,
        new_entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(192.0)
            .wire_trigger_toggle(false)
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.library.ui.new_menu_open = false;
            }),
    );

    let mut header = row()
        .key("library/header")
        .w_full()
        .min_w(0.0)
        .min_h(if tiled { 40.0 } else { 52.0 })
        .shrink_by(0.0)
        .flex_wrap()
        .items_center()
        .gap(8.0)
        .pl(pad_l)
        .pr(12.0)
        .py(8.0)
        .fill(t.bg_page)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if let Some(lead) = page::sidebar_lead(s, cx, host) {
        header = header.child(lead);
    }

    header
        .child(
            text("Library")
                .font(text_sm(weight::SEMIBOLD))
                .color(t.fg_primary)
                .mr(4.0)
                .shrink_by(0.0),
        )
        .child(omnibox::view(s, cx))
        .child(
            row()
                .items_center()
                .gap(6.0)
                .shrink_by(0.0)
                .child(refresh_btn)
                .child(new_menu),
        )
}

fn render_type_chips(
    s: &State,
    cx: &mut Cx<State>,
    computed: &ComputedView<'_>,
) -> El {
    let t = tok(cx);
    let active_types: BTreeSet<LibraryItemType> = s
        .library
        .ui
        .tokens
        .iter()
        .filter_map(|tok| match tok {
            FilterToken::Type(ty) => Some(*ty),
            _ => None,
        })
        .collect();

    let all_active = active_types.is_empty();
    let mut chips: Vec<El> = Vec::with_capacity(LibraryItemType::ALL.len() + 1);

    // `All` chip
    chips.push(
        row()
            .key("library/type-chip/all")
            .h(28.0)
            .shrink_by(0.0)
            .items_center()
            .gap(6.0)
            .px(10.0)
            .radius(999.0)
            .fill(if all_active {
                t.fg_accent.alpha(0.14)
            } else {
                t.bg_layer_1
            })
            .border(
                1.0,
                if all_active {
                    t.fg_accent.alpha(0.45)
                } else {
                    t.border_default
                },
            )
            .hover_fill(if all_active {
                t.fg_accent.alpha(0.18)
            } else {
                t.bg_layer_2
            })
            .hover_border(if all_active {
                t.fg_accent.alpha(0.55)
            } else {
                t.border_strong
            })
            .cursor(Cursor::Pointer)
            .label(format!("All ({})", computed.base_total))
            .child(
                text("All")
                    .font(text_xs(weight::MEDIUM))
                    .color(if all_active {
                        t.fg_accent
                    } else {
                        t.fg_secondary
                    }),
            )
            .child(
                text(computed.base_total.to_string())
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(if all_active {
                        t.fg_accent.alpha(0.85)
                    } else {
                        t.fg_tertiary
                    })
                    .font_features([(*b"tnum", 1)]),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.library
                    .ui
                    .tokens
                    .retain(|tok| !matches!(tok, FilterToken::Type(_) | FilterToken::Sub(_)));
                s.library.ui.selected_index = None;
            }),
    );

    // Multi-select type chips for all LibraryItemType::ALL (strictly zero secrets)
    for &item_type in LibraryItemType::ALL {
        let active = active_types.contains(&item_type);
        let count = computed.counts_by_type.get(&item_type).copied().unwrap_or(0);
        let icon_c = if active {
            t.fg_accent
        } else {
            item_type.tint_color(t)
        };

        chips.push(
            row()
                .key(format!("library/type-chip/{}", item_type.token()))
                .h(28.0)
                .shrink_by(0.0)
                .items_center()
                .gap(5.0)
                .px(10.0)
                .radius(999.0)
                .fill(if active {
                    t.fg_accent.alpha(0.14)
                } else {
                    t.bg_layer_1
                })
                .border(
                    1.0,
                    if active {
                        t.fg_accent.alpha(0.45)
                    } else {
                        t.border_default
                    },
                )
                .hover_fill(if active {
                    t.fg_accent.alpha(0.18)
                } else {
                    t.bg_layer_2
                })
                .hover_border(if active {
                    t.fg_accent.alpha(0.55)
                } else {
                    t.border_strong
                })
                .cursor(Cursor::Pointer)
                .label(format!("{} ({})", item_type.plural(), count))
                .child(kind_icon(item_type, 13.0, icon_c).shrink_by(0.0))
                .child(
                    text(item_type.plural())
                        .font(text_xs(weight::MEDIUM))
                        .color(if active {
                            t.fg_accent
                        } else {
                            t.fg_secondary
                        }),
                )
                .child(
                    text(count.to_string())
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(if active {
                            t.fg_accent.alpha(0.85)
                        } else {
                            t.fg_tertiary
                        })
                        .font_features([(*b"tnum", 1)]),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    omnibox::toggle_or_set_token(
                        &mut s.library.ui.tokens,
                        FilterToken::Type(item_type),
                    );
                    s.library.ui.selected_index = None;
                }),
        );
    }

    scrollable_chip_row::view_with(
        cx,
        "library/type-chips",
        ChipRowOpts {
            fade_color: Some(t.bg_page),
            bg: Some(t.bg_page),
            border_bottom: true,
            compact: false,
            gap: 6.0,
            pad_x: 12.0,
            pad_y: 8.0,
            a11y_label: Some("Filter by item type"),
        },
        chips,
    )
}

fn render_sub_type_strip(
    s: &State,
    cx: &mut Cx<State>,
    computed: &ComputedView<'_>,
) -> Option<El> {
    let active_types: Vec<LibraryItemType> = s
        .library
        .ui
        .tokens
        .iter()
        .filter_map(|tok| match tok {
            FilterToken::Type(ty) => Some(*ty),
            _ => None,
        })
        .collect();
    if active_types.is_empty() {
        return None;
    }

    let active_subs: BTreeSet<&str> = s
        .library
        .ui
        .tokens
        .iter()
        .filter_map(|tok| match tok {
            FilterToken::Sub(sub) => Some(sub.as_str()),
            _ => None,
        })
        .collect();

    let mut seen: BTreeSet<&'static str> = BTreeSet::new();
    let mut sub_types: Vec<LibrarySubType> = Vec::new();
    for src in sources_registry::all_sources() {
        if active_types.contains(&src.item_type()) {
            for &st in src.sub_types() {
                if seen.insert(st.value) {
                    let count = computed.counts_by_sub.get(st.value).copied().unwrap_or(0);
                    if count > 0 || active_subs.contains(st.value) {
                        sub_types.push(st);
                    }
                }
            }
        }
    }

    if sub_types.is_empty() {
        return None;
    }

    let t = tok(cx);
    let mut chips: Vec<El> = Vec::with_capacity(sub_types.len());
    for st in sub_types {
        let active = active_subs.contains(st.value);
        let count = computed.counts_by_sub.get(st.value).copied().unwrap_or(0);
        let val = st.value.to_owned();
        chips.push(
            row()
                .key(format!("library/sub-chip/{}", st.value))
                .h(24.0)
                .shrink_by(0.0)
                .items_center()
                .gap(4.0)
                .px(8.0)
                .radius(999.0)
                .fill(if active {
                    t.fg_accent.alpha(0.14)
                } else {
                    t.bg_page
                })
                .border(
                    1.0,
                    if active {
                        t.fg_accent.alpha(0.45)
                    } else {
                        t.border_default
                    },
                )
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .label(format!("{} ({})", st.label, count))
                .child(
                    text(st.label)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if active {
                            t.fg_accent
                        } else {
                            t.fg_secondary
                        }),
                )
                .child(
                    text(count.to_string())
                        .font(text_px(10.0, 13.0, weight::NORMAL))
                        .color(if active {
                            t.fg_accent.alpha(0.85)
                        } else {
                            t.fg_tertiary
                        })
                        .font_features([(*b"tnum", 1)]),
                )
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    omnibox::toggle_or_set_token(
                        &mut s.library.ui.tokens,
                        FilterToken::Sub(val.clone()),
                    );
                    s.library.ui.selected_index = None;
                }),
        );
    }

    Some(scrollable_chip_row::view_with(
        cx,
        "library/sub-chips",
        ChipRowOpts {
            fade_color: Some(t.bg_layer_1),
            bg: Some(t.bg_layer_1.alpha(0.6)),
            border_bottom: true,
            compact: true,
            gap: 4.0,
            pad_x: 12.0,
            pad_y: 6.0,
            a11y_label: Some("Filter by sub-type"),
        },
        chips,
    ))
}

fn render_filter_sort_bar(
    s: &State,
    cx: &mut Cx<State>,
    computed: &ComputedView<'_>,
    exclusive_archive: bool,
    is_dirty: bool,
) -> El {
    let t = tok(cx);

    // 1. Project dropdown
    let active_project = s.library.ui.tokens.iter().find_map(|tok| match tok {
        FilterToken::Project(p) => Some(p.as_str()),
        _ => None,
    });
    let project_names = omnibox::collect_project_names(s);
    let mut project_entries: Vec<SelectEntry> = Vec::with_capacity(project_names.len() + 1);
    project_entries.push(SelectOption::new("__all__", "All projects").into());
    for proj in &project_names {
        let icon = project_icon(s, cx, Some(proj.as_str()), 13.0);
        project_entries.push(SelectOption::new(proj.clone(), proj.clone()).leading(icon).into());
    }
    let project_select = select_with(
        s,
        cx,
        PROJECT_SELECT_KEY,
        Some(active_project.unwrap_or("__all__")),
        project_entries,
        SelectProps::default()
            .size(SelectSize::Sm)
            .min_popup_width(176.0)
            .max_popup_height(260.0)
            .a11y_label("Filter by project"),
        |s: &mut State, val: String, _tx: &mut Tx| {
            s.library
                .ui
                .tokens
                .retain(|tok| !matches!(tok, FilterToken::Project(_)));
            if val != "__all__" && !val.is_empty() {
                s.library.ui.tokens.push(FilterToken::Project(val));
            }
            s.library.ui.selected_index = None;
        },
    );

    // 2. Updated window dropdown
    let active_updated = s.library.ui.tokens.iter().find_map(|tok| match tok {
        FilterToken::Updated(w) => Some(w.clone()),
        _ => None,
    });
    let updated_value = match &active_updated {
        None => "__any__".to_owned(),
        Some(UpdatedWindow::Hours(24)) => "24h".to_owned(),
        Some(UpdatedWindow::Days(7)) => "7d".to_owned(),
        Some(UpdatedWindow::Days(30)) => "30d".to_owned(),
        Some(other) => format!("custom:{}", other.label()),
    };
    let mut updated_entries: Vec<SelectEntry> = vec![
        SelectOption::new("__any__", "Any time").into(),
        SelectOption::new("24h", "Last 24h").into(),
        SelectOption::new("7d", "Last 7 days").into(),
        SelectOption::new("30d", "Last 30 days").into(),
    ];
    if let Some(other) = &active_updated {
        if !matches!(
            other,
            UpdatedWindow::Hours(24) | UpdatedWindow::Days(7) | UpdatedWindow::Days(30)
        ) {
            updated_entries.insert(
                1,
                SelectOption::new(
                    format!("custom:{}", other.label()),
                    format!("Updated: {}", other.label()),
                )
                .into(),
            );
        }
    }
    let updated_select = select_with(
        s,
        cx,
        UPDATED_SELECT_KEY,
        Some(updated_value.as_str()),
        updated_entries,
        SelectProps::default()
            .size(SelectSize::Sm)
            .min_popup_width(148.0)
            .a11y_label("Filter by updated time"),
        |s: &mut State, val: String, _tx: &mut Tx| {
            s.library
                .ui
                .tokens
                .retain(|tok| !matches!(tok, FilterToken::Updated(_)));
            match val.as_str() {
                "24h" => s
                    .library
                    .ui
                    .tokens
                    .push(FilterToken::Updated(UpdatedWindow::Hours(24))),
                "7d" => s
                    .library
                    .ui
                    .tokens
                    .push(FilterToken::Updated(UpdatedWindow::Days(7))),
                "30d" => s
                    .library
                    .ui
                    .tokens
                    .push(FilterToken::Updated(UpdatedWindow::Days(30))),
                _ => {}
            }
            s.library.ui.selected_index = None;
        },
    );

    // 3. Grouping segmented control (`None` / `Date` / `Project`)
    let grouping_seg = {
        let mut seg = row()
            .key("library/grouping-toggle")
            .h(28.0)
            .shrink_by(0.0)
            .items_center()
            .padding(2.0)
            .gap(2.0)
            .radius(8.0)
            .fill(t.bg_page)
            .border(1.0, t.border_default);

        let modes = [
            (LibraryGrouping::None, "Flat"),
            (LibraryGrouping::Date, "Date"),
            (LibraryGrouping::Project, "Project"),
        ];
        for (mode, label) in modes {
            let active = s.library.ui.grouping == mode;
            seg = seg.child(
                el().key(format!("library/group-mode/{label}"))
                    .h(22.0)
                    .px(8.0)
                    .center()
                    .radius(6.0)
                    .fill(if active {
                        t.bg_layer_2
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .label(format!("Group by {label}"))
                    .child(
                        text(label)
                            .font(text_px(11.0, 14.0, if active { weight::MEDIUM } else { weight::NORMAL }))
                            .color(if active {
                                t.fg_primary
                            } else {
                                t.fg_tertiary
                            }),
                    )
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.library.ui.grouping = mode;
                    }),
            );
        }
        seg
    };

    // 4. Left filter cluster
    let mut bar = row()
        .key("library/filter-bar")
        .w_full()
        .min_w(0.0)
        .shrink_by(0.0)
        .flex_wrap()
        .items_center()
        .gap(8.0)
        .px(12.0)
        .py(6.0)
        .fill(t.bg_layer_1.alpha(0.6))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(project_select)
        .child(updated_select)
        .child(grouping_seg);

    // Space lens pill (when an active workspace space lens is present)
    if let Some((lens_name, _)) = active_space_lens(s) {
        let bypassed = s.library.ui.space_lens_bypassed;
        let label = if bypassed {
            format!("All spaces (bypassed {lens_name})")
        } else {
            format!("Space: {lens_name}")
        };
        bar = bar.child(
            row()
                .key("library/space-lens-pill")
                .h(26.0)
                .shrink_by(0.0)
                .items_center()
                .gap(6.0)
                .px(8.0)
                .radius(999.0)
                .fill(if bypassed {
                    t.bg_layer_2
                } else {
                    t.fg_accent.alpha(0.10)
                })
                .border(
                    1.0,
                    if bypassed {
                        t.border_default
                    } else {
                        t.fg_accent.alpha(0.35)
                    },
                )
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .help(if bypassed {
                    "Click to re-apply space filter"
                } else {
                    "Click to show items from all spaces"
                })
                .child(
                    text(label)
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(if bypassed {
                            t.fg_secondary
                        } else {
                            t.fg_accent
                        }),
                )
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.library.ui.space_lens_bypassed = !s.library.ui.space_lens_bypassed;
                    s.library.ui.selected_index = None;
                }),
        );
    }

    // Reset button when any filter is active
    if is_dirty {
        bar = bar.child(
            button_with(
                cx,
                ButtonContent::Children(vec![
                    icons::rotate_ccw(12.0, t.fg_secondary).shrink_by(0.0),
                    text("Reset")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary)
                        .shrink_by(0.0),
                ]),
                ButtonProps::default()
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .has_svg(true)
                    .key("library/reset-filters")
                    .a11y_label("Reset filters"),
            )
            .on_press(|s: &mut State, tx: &mut Tx| {
                omnibox::clear_all(s, tx);
            }),
        );
    }

    bar = bar.child(spacer());

    // 5. Right cluster: Archive Grid/List toggle + Archive URL form (when exclusive `type:archive`), count, Sort
    if exclusive_archive {
        let layout_mode = s.library.ui.archive_layout;
        let layout_toggle = row()
            .key("library/archive-layout-toggle")
            .h(28.0)
            .shrink_by(0.0)
            .items_center()
            .padding(2.0)
            .gap(2.0)
            .radius(8.0)
            .fill(t.bg_page)
            .border(1.0, t.border_default)
            .child(
                el().key("library/archive-layout-grid")
                    .w(24.0)
                    .h(22.0)
                    .center()
                    .radius(6.0)
                    .fill(if layout_mode == ArchiveLayoutMode::Grid {
                        t.bg_layer_2
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .label("Grid view")
                    .help("Grid view")
                    .child(icons::layout_grid(
                        13.0,
                        if layout_mode == ArchiveLayoutMode::Grid {
                            t.fg_primary
                        } else {
                            t.fg_tertiary
                        },
                    ))
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.library.ui.archive_layout = ArchiveLayoutMode::Grid;
                    }),
            )
            .child(
                el().key("library/archive-layout-list")
                    .w(24.0)
                    .h(22.0)
                    .center()
                    .radius(6.0)
                    .fill(if layout_mode == ArchiveLayoutMode::List {
                        t.bg_layer_2
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover_fill(t.bg_layer_2)
                    .cursor(Cursor::Pointer)
                    .label("List view")
                    .help("List view")
                    .child(icons::list(
                        13.0,
                        if layout_mode == ArchiveLayoutMode::List {
                            t.fg_primary
                        } else {
                            t.fg_tertiary
                        },
                    ))
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.library.ui.archive_layout = ArchiveLayoutMode::List;
                    }),
            );

        bar = bar.child(layout_toggle);

        if s.library.ui.archive_url_open {
            let busy = s.library.ui.archive_url_busy;
            let url_input = text_input(
                &s.library.ui.archive_url_edit,
                text_xs(weight::NORMAL),
            )
            .key(ARCHIVE_URL_INPUT_KEY)
            .single_line()
            .align_y(Align::Center)
            .w(220.0)
            .h(28.0)
            .px(8.0)
            .radius(7.0)
            .fill(t.bg_page)
            .border(1.0, t.border_default)
            .color(t.fg_primary)
            .caret(t.fg_primary, t.fg_accent.alpha(0.25))
            .placeholder("https://…", t.fg_tertiary)
            .label("URL to archive")
            .on_edit(|s: &mut State| &mut s.library.ui.archive_url_edit)
            .on_input_key(|s: &mut State, k: &KeyEvent, _tx: &mut Tx| {
                if k.key == Key::Enter {
                    submit_archive_url(s);
                    return true;
                }
                if k.key == Key::Escape {
                    s.library.ui.archive_url_open = false;
                    return true;
                }
                false
            });

            let submit_btn = button_with(
                cx,
                if busy { "Archiving…" } else { "Archive" },
                ButtonProps::default()
                    .variant(ButtonVariant::Default)
                    .size(ButtonSize::Xs)
                    .disabled(busy || s.library.ui.archive_url_edit.text.trim().is_empty())
                    .key("library/archive-url-submit"),
            )
            .on_press(|s: &mut State, _tx: &mut Tx| {
                submit_archive_url(s);
            });

            let cancel_btn = el()
                .key("library/archive-url-cancel")
                .w(24.0)
                .h(24.0)
                .center()
                .radius(6.0)
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .label("Cancel archive URL")
                .child(icons::x(13.0, t.fg_tertiary))
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.library.ui.archive_url_open = false;
                });

            bar = bar.child(
                row()
                    .items_center()
                    .gap(4.0)
                    .shrink_by(0.0)
                    .child(url_input)
                    .child(submit_btn)
                    .child(cancel_btn),
            );
        } else {
            bar = bar.child(
                button_with(
                    cx,
                    ButtonContent::Children(vec![
                        icons::globe(12.0, t.fg_secondary).shrink_by(0.0),
                        text("Archive a URL")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary)
                            .shrink_by(0.0),
                    ]),
                    ButtonProps::default()
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .has_svg(true)
                        .key("library/archive-url-open"),
                )
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.library.ui.archive_url_open = true;
                    tx.focus(ARCHIVE_URL_INPUT_KEY, true);
                }),
            );
        }
    }

    // Match count
    let shown = computed.filtered.len();
    let total = items::all_rows(s).len();
    let count_text = if shown == total {
        format!("{shown} {}", if shown == 1 { "item" } else { "items" })
    } else {
        format!("{shown} of {total}")
    };
    bar = bar.child(
        text(count_text)
            .font(text_xs(weight::NORMAL))
            .color(t.fg_tertiary)
            .font_features([(*b"tnum", 1)])
            .shrink_by(0.0),
    );

    // Sort select
    let sort_value = match s.library.ui.sort {
        LibrarySort::UpdatedDesc => "updated_desc",
        LibrarySort::UpdatedAsc => "updated_asc",
        LibrarySort::TitleAsc => "title_asc",
        LibrarySort::TitleDesc => "title_desc",
    };
    let sort_entries: Vec<SelectEntry> = vec![
        SelectOption::new("updated_desc", "Sort: Newest").into(),
        SelectOption::new("updated_asc", "Sort: Oldest").into(),
        SelectOption::new("title_asc", "Sort: Title A–Z").into(),
        SelectOption::new("title_desc", "Sort: Title Z–A").into(),
    ];
    let sort_select = select_with(
        s,
        cx,
        SORT_SELECT_KEY,
        Some(sort_value),
        sort_entries,
        SelectProps::default()
            .size(SelectSize::Sm)
            .min_popup_width(152.0)
            .align(Align::End)
            .a11y_label("Sort library items"),
        |s: &mut State, val: String, _tx: &mut Tx| {
            s.library.ui.sort = match val.as_str() {
                "updated_asc" => LibrarySort::UpdatedAsc,
                "title_asc" => LibrarySort::TitleAsc,
                "title_desc" => LibrarySort::TitleDesc,
                _ => LibrarySort::UpdatedDesc,
            };
            s.library.ui.selected_index = None;
        },
    );

    bar.child(sort_select)
}

fn render_error_banner(s: &State, cx: &mut Cx<State>) -> Option<El> {
    let failed: Vec<(&'static str, String)> = s
        .library
        .items
        .by_source
        .iter()
        .filter_map(|(&src_id, st)| st.error.as_ref().map(|err| (src_id, err.clone())))
        .collect();

    if failed.is_empty() {
        return None;
    }

    let t = tok(cx);
    let mut strip = col()
        .key("library/source-errors")
        .w_full()
        .min_w(0.0)
        .shrink_by(0.0)
        .gap(4.0)
        .px(12.0)
        .py(8.0)
        .fill(t.status_danger_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.status_danger_border);

    for (src_id, err) in failed {
        let retry_btn = el()
            .key(format!("library/retry-source/{src_id}"))
            .px(8.0)
            .py(3.0)
            .radius(6.0)
            .fill(t.bg_page.alpha(0.85))
            .hover_fill(t.bg_layer_2)
            .border(1.0, t.status_danger_border)
            .cursor(Cursor::Pointer)
            .shrink_by(0.0)
            .label(format!("Retry loading {src_id}"))
            .child(
                text("Retry")
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.status_danger_fg),
            )
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                items::refresh_source(s, src_id);
            });

        strip = strip.child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(8.0)
                .child(
                    text(format!("Failed to load {src_id}: {err}"))
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .truncate()
                        .min_w(0.0),
                )
                .child(spacer())
                .child(retry_btn),
        );
    }

    Some(strip)
}

fn render_loading_skeleton(cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let mut list = col()
        .key("library/loading-skeleton")
        .w_full()
        .min_w(0.0)
        .grow(1.0);

    let widths = [210.0, 170.0, 240.0, 190.0, 225.0, 160.0, 200.0, 185.0];
    for (idx, w) in widths.into_iter().enumerate() {
        let phase = (idx as f32) * 0.12;
        list = list.child(
            row()
                .key(format!("library/skel/{idx}"))
                .w_full()
                .h(LIBRARY_ROW_HEIGHT)
                .px(12.0)
                .items_center()
                .gap(10.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .child(
                    el().w(28.0)
                        .h(28.0)
                        .shrink_by(0.0)
                        .radius(7.0)
                        .fill(t.bg_layer_2)
                        .looping(LoopSpec::opacity(1.5, phase, 0.35, 0.9)),
                )
                .child(
                    el().w(w)
                        .h(12.0)
                        .radius(4.0)
                        .fill(t.bg_layer_2)
                        .looping(LoopSpec::opacity(1.5, phase, 0.35, 0.9)),
                )
                .child(spacer())
                .child(
                    el().w(72.0)
                        .h(10.0)
                        .radius(4.0)
                        .fill(t.bg_layer_2)
                        .looping(LoopSpec::opacity(1.5, phase, 0.35, 0.9)),
                ),
        );
    }
    list
}

fn render_column_headers(cx: &mut Cx<State>, eff_w: f32) -> Option<El> {
    if eff_w < 720.0 {
        return None;
    }
    let t = tok(cx);
    let mut hdr = row()
        .key("library/column-headers")
        .w_full()
        .min_w(0.0)
        .h(28.0)
        .shrink_by(0.0)
        .items_center()
        .gap(10.0)
        .px(12.0)
        .fill(t.bg_layer_1.alpha(0.35))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            text("Item")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .grow(1.0)
                .min_w(0.0),
        );

    if eff_w >= 1024.0 {
        hdr = hdr.child(
            text("Details")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .w(220.0)
                .shrink_by(0.0),
        );
    }

    hdr = hdr
        .child(
            text("Project")
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .w(150.0)
                .shrink_by(0.0),
        )
        .child(
            row()
                .w(84.0)
                .shrink_by(0.0)
                .child(spacer())
                .child(
                    text("Updated")
                        .font(text_px(11.0, 14.0, weight::MEDIUM))
                        .color(t.fg_tertiary),
                ),
        )
        .child(el().w(88.0).shrink_by(0.0));

    Some(hdr)
}

fn render_status_pill(label: &str, tone: Option<RowStatusTone>, t: &Tok) -> El {
    let (bg, border_c, fg) = match tone {
        Some(RowStatusTone::Ok) => (t.status_success_bg, t.status_success_border, t.status_success_fg),
        Some(RowStatusTone::Warn) => (t.status_warning_bg, t.status_warning_border, t.status_warning_fg),
        Some(RowStatusTone::Error) => (t.status_danger_bg, t.status_danger_border, t.status_danger_fg),
        Some(RowStatusTone::Info) | Some(RowStatusTone::Active) => {
            (t.status_info_bg, t.status_info_border, t.status_info_fg)
        }
        None => (t.bg_layer_2, t.border_subtle, t.fg_secondary),
    };
    let mut pill = row()
        .shrink_by(0.0)
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(1.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border_c);

    if matches!(tone, Some(RowStatusTone::Active)) {
        pill = pill.child(
            el().w(5.0)
                .h(5.0)
                .radius(999.0)
                .fill(fg)
                .looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0)),
        );
    }

    pill.child(
        text(label)
            .font(text_px(10.0, 13.0, weight::MEDIUM))
            .color(fg),
    )
}

fn render_virtual_row(
    s: &State,
    entry: &VirtualEntry,
    dark: bool,
    eff_w: f32,
    host: &ViewHost,
) -> El {
    let t = tok_for(dark);

    match entry {
        VirtualEntry::GroupHeader { id, label, count } => row()
            .key(format!("lib-group:{id}"))
            .w_full()
            .h(LIBRARY_GROUP_HEADER_HEIGHT)
            .items_center()
            .gap(6.0)
            .px(12.0)
            .fill(t.bg_layer_1.alpha(0.7))
            .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
            .child(
                text(label)
                    .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                    .color(t.fg_secondary),
            )
            .child(
                text(count.to_string())
                    .font(text_px(10.0, 13.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .font_features([(*b"tnum", 1)]),
            ),
        VirtualEntry::Item { item_index, row: item } => {
            let stable_key = row_stable_key(item);
            let more_key = row_more_btn_key(item);
            let selected = s.library.ui.selected_index == Some(*item_index);
            let menu_open = s.library.ui.row_menu_key.as_deref() == Some(item.key.as_str());
            let tint = item.item_type.tint_color(t);

            // Kind icon badge (28x28)
            let icon_badge = el()
                .w(28.0)
                .h(28.0)
                .shrink_by(0.0)
                .center()
                .radius(7.0)
                .fill(tint.alpha(0.15))
                .child(kind_icon(item.item_type, 14.0, tint));

            // Title + inline badges
            let mut title_line = row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .child(
                    text(&item.title)
                        .font(text_px(13.0, 18.0, weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate()
                        .min_w(0.0),
                );

            // Type / sub-type badge
            let badge_label = item
                .sub_type
                .as_deref()
                .filter(|st| !st.is_empty())
                .unwrap_or_else(|| item.item_type.singular());
            title_line = title_line.child(
                el().shrink_by(0.0)
                    .px(6.0)
                    .py(1.0)
                    .radius(5.0)
                    .fill(t.bg_layer_2)
                    .child(
                        text(badge_label)
                            .font(text_px(10.0, 13.0, weight::MEDIUM))
                            .color(t.fg_tertiary),
                    ),
            );

            if let Some(status) = &item.status_label {
                if !status.is_empty() {
                    title_line = title_line.child(render_status_pill(status, item.status_tone, t));
                }
            }

            let detail_text = item
                .subtitle
                .as_deref()
                .or(item.meta.as_deref())
                .unwrap_or("");

            let main_col = if eff_w < 1024.0 && !detail_text.is_empty() {
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(1.0)
                    .child(title_line)
                    .child(
                        text(detail_text)
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .truncate()
                            .min_w(0.0),
                    )
            } else {
                el().grow(1.0).min_w(0.0).child(title_line)
            };

            let mut line = row()
                .key(&stable_key)
                .w_full()
                .min_w(0.0)
                .h(LIBRARY_ROW_HEIGHT)
                .items_center()
                .gap(10.0)
                .px(12.0)
                .fill(if selected {
                    t.fg_accent.alpha(0.09)
                } else if menu_open {
                    t.bg_layer_2.alpha(0.55)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.bg_layer_2.alpha(0.7))
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                .hover_group()
                .cursor(Cursor::Pointer)
                .label(format!("{} ({})", item.title, item.item_type.singular()))
                .child(icon_badge)
                .child(main_col);

            // Wide `Details` column
            if eff_w >= 1024.0 {
                line = line.child(
                    el().w(220.0)
                        .shrink_by(0.0)
                        .min_w(0.0)
                        .child(
                            text(detail_text)
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_tertiary)
                                .truncate()
                                .min_w(0.0),
                        ),
                );
            }

            // Wide `Project` column
            if eff_w >= 720.0 {
                let proj_cell = match item.project.as_deref().filter(|p| !p.trim().is_empty()) {
                    Some(proj) => {
                        let style = s.pickers.project_styles.get(proj);
                        let icon_name = style.and_then(|st| st.icon.as_deref());
                        let color = color_for(style.and_then(|st| st.color.as_deref()), t);
                        let proj_owned = proj.to_owned();
                        row()
                            .w(150.0)
                            .shrink_by(0.0)
                            .min_w(0.0)
                            .items_center()
                            .child(
                                row()
                                    .max_w(148.0)
                                    .min_w(0.0)
                                    .items_center()
                                    .gap(5.0)
                                    .px(6.0)
                                    .py(2.0)
                                    .radius(6.0)
                                    .hover_fill(t.bg_layer_3)
                                    .cursor(Cursor::Pointer)
                                    .help(format!("Filter by project {proj}"))
                                    .child(render_project_glyph(icon_name, 12.0, color).shrink_by(0.0))
                                    .child(
                                        text(proj)
                                            .font(text_xs(weight::NORMAL))
                                            .color(t.fg_secondary)
                                            .truncate()
                                            .min_w(0.0),
                                    )
                                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                                        s.library
                                            .ui
                                            .tokens
                                            .retain(|tok| !matches!(tok, FilterToken::Project(_)));
                                        s.library
                                            .ui
                                            .tokens
                                            .push(FilterToken::Project(proj_owned.clone()));
                                        s.library.ui.selected_index = None;
                                    }),
                            )
                    }
                    None => row().w(150.0).shrink_by(0.0).child(
                        text("—")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary.alpha(0.5)),
                    ),
                };
                line = line.child(proj_cell);
            }

            // Relative timestamp
            let ago = filter::format_relative_updated(item.updated_ms, s.library.items.now_ms);
            line = line.child(
                row()
                    .w(84.0)
                    .shrink_by(0.0)
                    .child(spacer())
                    .child(
                        text(ago)
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .font_features([(*b"tnum", 1)]),
                    ),
            );

            // Hover-revealed action cluster (`Split`, `Popout`, `More ...`)
            // CRITICAL: pure GPU `.group_opacity(0.0, 1.0)` — NEVER `on_hover` state mutations!
            let row_split = item.clone();
            let host_split = host.clone();
            let split_btn = el()
                .key(format!("lib-row-split:{}:{}", item.item_type as u8, item.id))
                .w(26.0)
                .h(26.0)
                .center()
                .radius(6.0)
                .hover_fill(t.bg_layer_3)
                .press_fill(t.bg_layer_3)
                .cursor(Cursor::Pointer)
                .label("Open in split pane")
                .help("Open in split pane")
                .child(icons::panel_right(13.0, t.fg_secondary))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    dispatch_row_action(
                        s,
                        &row_split,
                        RowAction::OpenInPane(Some(DropEdge::Right)),
                        &host_split,
                        tx,
                    );
                });

            let mut actions = row()
                .w(88.0)
                .shrink_by(0.0)
                .items_center()
                .gap(2.0)
                .child(spacer())
                .child(split_btn);

            if item.can_popout {
                let row_pop = item.clone();
                let host_pop = host.clone();
                actions = actions.child(
                    el().key(format!("lib-row-pop:{}:{}", item.item_type as u8, item.id))
                        .w(26.0)
                        .h(26.0)
                        .center()
                        .radius(6.0)
                        .hover_fill(t.bg_layer_3)
                        .press_fill(t.bg_layer_3)
                        .cursor(Cursor::Pointer)
                        .label("Open in new window")
                        .help("Open in new window")
                        .child(icons::external_link(13.0, t.fg_secondary))
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            dispatch_row_action(s, &row_pop, RowAction::Popout, &host_pop, tx);
                        }),
                );
            }

            let row_key_toggle = item.key.clone();
            let more_btn = el()
                .key(more_key)
                .w(26.0)
                .h(26.0)
                .center()
                .radius(6.0)
                .fill(if menu_open {
                    t.bg_layer_3
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.bg_layer_3)
                .press_fill(t.bg_layer_3)
                .cursor(Cursor::Pointer)
                .label("More actions")
                .help("More actions")
                .child(icons::more_horizontal(14.0, t.fg_secondary))
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if s.library.ui.row_menu_key.as_deref() == Some(row_key_toggle.as_str()) {
                        s.library.ui.row_menu_key = None;
                    } else {
                        s.library.ui.row_menu_key = Some(row_key_toggle.clone());
                    }
                });

            actions = actions.child(more_btn);
            if !menu_open && !selected {
                actions = actions.group_opacity(0.0, 1.0);
            }

            let row_open = item.clone();
            let host_open = host.clone();
            let sel_idx = *item_index;
            line.child(actions)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.library.ui.selected_index = Some(sel_idx);
                    dispatch_row_action(s, &row_open, RowAction::Open, &host_open, tx);
                })
        }
    }
}

/// Shared portaled overflow menu anchored to whichever row's `...` button is currently open.
fn render_row_overflow_portal(
    s: &State,
    cx: &mut Cx<State>,
    target_row: &LibraryRow,
    host: &ViewHost,
    body: El,
) -> El {
    let t = tok(cx);
    let anchor_key = row_more_btn_key(target_row);
    let r_open = target_row.clone();
    let h_open = host.clone();
    let r_split = target_row.clone();
    let h_split = host.clone();
    let r_pop = target_row.clone();
    let h_pop = host.clone();
    let r_attach = target_row.clone();
    let h_attach = host.clone();
    let r_copy = target_row.clone();
    let h_copy = host.clone();

    let mut items_vec: Vec<El> = vec![
        dropdown_menu_item(
            cx,
            ROW_MENU_KEY,
            "open",
            "Open",
            DropdownMenuItemProps::default().icon(icons::file_text(14.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                s.library.ui.row_menu_key = None;
                dispatch_row_action(s, &r_open, RowAction::Open, &h_open, tx);
            },
        ),
        dropdown_menu_item(
            cx,
            ROW_MENU_KEY,
            "split",
            "Open in split",
            DropdownMenuItemProps::default().icon(icons::panel_right(14.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                s.library.ui.row_menu_key = None;
                dispatch_row_action(
                    s,
                    &r_split,
                    RowAction::OpenInPane(Some(DropEdge::Right)),
                    &h_split,
                    tx,
                );
            },
        ),
    ];

    if target_row.can_popout {
        items_vec.push(dropdown_menu_item(
            cx,
            ROW_MENU_KEY,
            "popout",
            "Open in new window",
            DropdownMenuItemProps::default().icon(icons::external_link(14.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                s.library.ui.row_menu_key = None;
                dispatch_row_action(s, &r_pop, RowAction::Popout, &h_pop, tx);
            },
        ));
    }

    if target_row.attach_ref.is_some() {
        items_vec.push(dropdown_menu_item(
            cx,
            ROW_MENU_KEY,
            "attach",
            "Attach to chat…",
            DropdownMenuItemProps::default().icon(icons::paperclip(14.0, t.fg_secondary)),
            move |s: &mut State, tx: &mut Tx| {
                s.library.ui.row_menu_key = None;
                dispatch_row_action(s, &r_attach, RowAction::AttachToChat, &h_attach, tx);
            },
        ));
    }

    items_vec.push(dropdown_menu_separator(cx));

    items_vec.push(dropdown_menu_item(
        cx,
        ROW_MENU_KEY,
        "copy-link",
        "Copy link",
        DropdownMenuItemProps::default().icon(icons::copy(14.0, t.fg_secondary)),
        move |s: &mut State, tx: &mut Tx| {
            s.library.ui.row_menu_key = None;
            dispatch_row_action(s, &r_copy, RowAction::CopyLink, &h_copy, tx);
        },
    ));

    for (idx, extra) in target_row.extra_actions.iter().enumerate() {
        if let RowAction::Custom { id, label, danger } = extra {
            let r_extra = target_row.clone();
            let h_extra = host.clone();
            let act_extra = extra.clone();
            let props = if *danger {
                DropdownMenuItemProps::default().variant(DropdownItemVariant::Destructive)
            } else {
                DropdownMenuItemProps::default()
            };
            items_vec.push(dropdown_menu_item(
                cx,
                ROW_MENU_KEY,
                format!("extra-{idx}-{id}"),
                label.clone(),
                props,
                move |s: &mut State, tx: &mut Tx| {
                    s.library.ui.row_menu_key = None;
                    dispatch_row_action(s, &r_extra, act_extra.clone(), &h_extra, tx);
                },
            ));
        }
    }

    if target_row.can_delete {
        let del_key = target_row.key.clone();
        items_vec.push(dropdown_menu_separator(cx));
        items_vec.push(dropdown_menu_item(
            cx,
            ROW_MENU_KEY,
            "delete",
            "Delete",
            DropdownMenuItemProps::default()
                .variant(DropdownItemVariant::Destructive)
                .icon(icons::trash_2(14.0, t.destructive)),
            move |s: &mut State, _tx: &mut Tx| {
                s.library.ui.row_menu_key = None;
                s.library.ui.delete_confirm_key = Some(del_key.clone());
            },
        ));
    }

    let surface = apply_shadow_md(
        col()
            .key("library/row-menu/surface")
            .role("menu")
            .orientation(Orientation::Vertical)
            .focus_group()
            .focus_group_axis(FocusGroupAxis::Vertical)
            .focus_group_wrap(true)
            .min_w(188.0)
            .padding(4.0)
            .radius(radius_md(t))
            .fill(t.popover)
            .border(1.0, t.border)
            .anchored_fit(anchor_key.clone(), Side::Bottom, Align::End, 4.0)
            .anchored_margin(8.0)
            .anchored_round()
            .escape_band(EscapeBand::POPOVER)
            .modal_tx(true, |s: &mut State, _tx: &mut Tx| {
                s.library.ui.row_menu_key = None;
            })
            .modal_wheel_outside(true)
            .on_escape(|s: &mut State, _tx: &mut Tx| {
                s.library.ui.row_menu_key = None;
            })
            .focus_return(anchor_key)
            .transition(popover_transition(Side::Bottom))
            .children(items_vec),
    );

    body.portal(OVERLAY_POPOVERS, surface)
}

fn render_delete_confirm_dialog(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let target_row: Option<LibraryRow> = s.library.ui.delete_confirm_key.as_deref().and_then(|k| {
        items::all_rows(s)
            .into_iter()
            .find(|r| r.key == k)
            .cloned()
    });

    let open = target_row.is_some();
    let Some(row_to_delete) = target_row else {
        return dialog_with(cx, DELETE_DIALOG_KEY, false, el(), DialogProps::default());
    };

    let title_str = format!("Delete {}?", row_to_delete.item_type.singular());
    let desc_str = format!(
        "This permanently removes \"{}\". This action cannot be undone.",
        row_to_delete.title
    );
    let busy = s.library.ui.deleting_key.as_deref() == Some(row_to_delete.key.as_str());
    let host_del = host.clone();

    let cancel_btn = button(cx, "Cancel", ButtonVariant::Outline, ButtonSize::Sm).on_press(
        |s: &mut State, _tx: &mut Tx| {
            s.library.ui.delete_confirm_key = None;
        },
    );

    let confirm_btn = button_with(
        cx,
        if busy { "Deleting…" } else { "Delete" },
        ButtonProps::default()
            .variant(ButtonVariant::Destructive)
            .size(ButtonSize::Sm)
            .disabled(busy)
            .key("library/delete-confirm-btn"),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        s.library.ui.deleting_key = Some(row_to_delete.key.clone());
        s.library.ui.delete_confirm_key = None;
        dispatch_row_action(s, &row_to_delete, RowAction::Delete, &host_del, tx);
        s.library.ui.deleting_key = None;
    });

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("library/delete-title"), title_str),
            dialog_description(cx, Some("library/delete-desc"), desc_str),
        ]))
        .child(dialog_footer(
            cx,
            vec![cancel_btn, confirm_btn],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        DELETE_DIALOG_KEY,
        open,
        content,
        DialogProps::default()
            .max_width(420.0)
            .title_key("library/delete-title")
            .description_key("library/delete-desc")
            .on_close(|s: &mut State, _tx: &mut Tx| {
                s.library.ui.delete_confirm_key = None;
            }),
    )
}

// ---------------------------------------------------------------------------
// Main entry point (`unified_library::view`)
// ---------------------------------------------------------------------------

/// Frozen seam: render the full Unified Library view (`/library`).
pub fn view(s: &State, cx: &mut Cx<State>, host: &ViewHost) -> El {
    let t = tok(cx);
    let dark = cx.system_dark();
    let computed = compute_filtered(s);

    let active_types: Vec<LibraryItemType> = s
        .library
        .ui
        .tokens
        .iter()
        .filter_map(|tok| match tok {
            FilterToken::Type(ty) => Some(*ty),
            _ => None,
        })
        .collect();
    let exclusive_archive =
        active_types.len() == 1 && active_types[0] == LibraryItemType::Archive;
    let is_dirty =
        !s.library.ui.tokens.is_empty() || !s.library.ui.free_text.trim().is_empty();

    let total_sources = s.library.items.by_source.len();
    let loading_sources: Vec<&'static str> = s
        .library
        .items
        .by_source
        .iter()
        .filter_map(|(&id, st)| st.loading.then_some(id))
        .collect();
    let any_loading = !loading_sources.is_empty();
    let any_loaded = s.library.items.by_source.values().any(|st| st.loaded);
    let initial_loading =
        computed.filtered.is_empty() && items::all_rows(s).is_empty() && (any_loading || (total_sources == 0 && !any_loaded));

    let eff_w = if host.is_tiled() {
        (cx.window_width() * 0.55).max(360.0)
    } else {
        cx.window_width().max(360.0)
    };

    // Build main body depending on current state
    let mut main_body: El = if initial_loading {
        render_loading_skeleton(cx)
    } else if computed.filtered.is_empty() && is_dirty {
        // Filtered-empty state with `Clear filters`
        col()
            .key("library/empty-filtered")
            .w_full()
            .min_w(0.0)
            .grow(1.0)
            .center()
            .gap(12.0)
            .padding(32.0)
            .child(icons::search(24.0, t.fg_tertiary))
            .child(
                text("No library items match the current filters.")
                    .font(text_sm(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                button(cx, "Clear filters", ButtonVariant::Outline, ButtonSize::Sm).on_press(
                    |s: &mut State, tx: &mut Tx| {
                        omnibox::clear_all(s, tx);
                    },
                ),
            )
    } else if computed.filtered.is_empty() {
        // Total-empty onboarding state + overview cards
        col()
            .key("library/empty-total")
            .w_full()
            .min_w(0.0)
            .min_h(0.0)
            .grow(1.0)
            .scroll(ScrollSpec::default())
            .child(overview::view(s, cx, host))
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .center()
                    .gap(8.0)
                    .padding(40.0)
                    .child(icons::layers(28.0, t.fg_tertiary))
                    .child(
                        text("Your library is empty.")
                            .font(text_sm(weight::SEMIBOLD))
                            .color(t.fg_primary),
                    )
                    .child(
                        text("Use + New above to create a note, whiteboard, deck, notebook, or terminal.")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    ),
            )
    } else if exclusive_archive && s.library.ui.archive_layout == ArchiveLayoutMode::Grid {
        web_archive_grid::view(s, cx, &computed.filtered, host)
    } else {
        // Virtualized dense row list (`El::virtual_rows`)
        let entries = Rc::new(build_virtual_entries(
            &computed.filtered,
            s.library.ui.grouping,
            s.library.items.now_ms,
        ));
        let count = entries.len();

        // Version hash so virtual_rows skips redundant key scans unless list/selection/layout changed.
        let version = {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            s.library.items.revision.hash(&mut hasher);
            s.library.ui.tokens.hash(&mut hasher);
            s.library.ui.free_text.hash(&mut hasher);
            (s.library.ui.sort as u8).hash(&mut hasher);
            s.library.ui.grouping.hash(&mut hasher);
            s.library.ui.selected_index.hash(&mut hasher);
            s.library.ui.row_menu_key.hash(&mut hasher);
            s.library.ui.space_lens_bypassed.hash(&mut hasher);
            s.library.items.now_ms.hash(&mut hasher);
            ((eff_w / 64.0) as u32).hash(&mut hasher);
            dark.hash(&mut hasher);
            hasher.finish()
        };

        let entries_key = Rc::clone(&entries);
        let entries_height = Rc::clone(&entries);
        let entries_build = Rc::clone(&entries);
        let host_build = host.clone();

        let vlist = col()
            .key(VIRTUAL_LIST_KEY)
            .w_full()
            .min_w(0.0)
            .min_h(0.0)
            .grow(1.0)
            .scroll(ScrollSpec::default())
            .virtual_rows::<State>(
                count,
                LIBRARY_ROW_HEIGHT,
                move |_s, idx| match entries_key.get(idx) {
                    Some(VirtualEntry::GroupHeader { id, .. }) => {
                        Cow::Owned(format!("lib-group:{id}"))
                    }
                    Some(VirtualEntry::Item { row, .. }) => Cow::Owned(row_stable_key(row)),
                    None => Cow::Owned(format!("lib-row-oob:{idx}")),
                },
                move |s, idx| match entries_build.get(idx) {
                    Some(entry) => render_virtual_row(s, entry, dark, eff_w, &host_build),
                    None => el().h(LIBRARY_ROW_HEIGHT),
                },
            )
            .virtual_row_heights::<State, _>(move |_s, idx| match entries_height.get(idx) {
                Some(VirtualEntry::GroupHeader { .. }) => LIBRARY_GROUP_HEADER_HEIGHT,
                _ => LIBRARY_ROW_HEIGHT,
            })
            .virtual_rows_version(version);

        let mut list_wrap = col()
            .w_full()
            .min_w(0.0)
            .min_h(0.0)
            .grow(1.0);
        if let Some(hdr) = render_column_headers(cx, eff_w) {
            list_wrap = list_wrap.child(hdr);
        }
        list_wrap.child(vlist)
    };

    // Mount shared row overflow menu portal if a row menu is open
    if let Some(open_key) = s.library.ui.row_menu_key.as_deref() {
        if let Some(target_row) = computed.filtered.iter().find(|r| r.key == open_key) {
            main_body = render_row_overflow_portal(s, cx, target_row, host, main_body);
        }
    }

    let mut root = col()
        .key("library/unified")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .fill(t.bg_page)
        .child(render_header(s, cx, host, any_loading))
        .child(render_type_chips(s, cx, &computed));

    if let Some(sub_strip) = render_sub_type_strip(s, cx, &computed) {
        root = root.child(sub_strip);
    }

    root = root.child(render_filter_sort_bar(
        s,
        cx,
        &computed,
        exclusive_archive,
        is_dirty,
    ));

    if let Some(err_banner) = render_error_banner(s, cx) {
        root = root.child(err_banner);
    }

    root = root.child(main_body);

    // Per-source still-loading footer notice when rows are already shown
    if any_loading && !initial_loading {
        let names = loading_sources.join(", ");
        root = root.child(
            row()
                .key("library/loading-footer")
                .w_full()
                .min_w(0.0)
                .shrink_by(0.0)
                .items_center()
                .gap(6.0)
                .px(12.0)
                .py(6.0)
                .fill(t.bg_layer_1)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    icons::loader_2(12.0, t.fg_tertiary)
                        .looping(LoopSpec::rotation(1.0).essential(true))
                        .shrink_by(0.0),
                )
                .child(
                    text(format!("Loading {names}…"))
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate()
                        .min_w(0.0),
                ),
        );
    }

    // Delete confirmation modal
    root = root.child(render_delete_confirm_dialog(s, cx, host));

    root
}
