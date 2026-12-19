//! Shared `SessionMenu` dropdown portal (with `Move to project` and `Spaces` submenus),
//! `Delete chat?` confirmation AlertDialog, and session mutation RPC helpers.
//!
//! Ports `SessionMenu`, `ProjectItems`, `SpaceItems`, `DeleteConfirm`, and `useSessionActions`
//! from `components/sidebar/SessionItem.tsx`.
//! Owned by the `sidebar-menu` lane.

use std::collections::BTreeSet;

use rune::{
    Align, Color, Cursor, Cx, El, EscapeBand, FocusGroupAxis, HasPopup, Key, KeyEvent, Orientation,
    ScrollSpec, Side, Tx, col, el, row, text,
};

use crate::app::{Route, State};
use crate::icons;
use crate::new_chat::pickers::project_style::{color_for, project_icon};
use crate::new_chat::pickers::{Lens, MAIN_ID};
use crate::sidebar::open_in_cli::{can_open_in_cli, open_in_cli};
use crate::sidebar::session_item::start_rename;
use crate::sidebar::session_tree::finished_subagent_count;
use crate::sidebar::store::{rebuild_rows, refresh_sessions};
use crate::theme::{self, Tok, tok, weight};
use crate::ui::button::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_title, dialog_with,
};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownMenuItemProps, DropdownSubProps, dropdown_menu_item,
    dropdown_menu_separator, dropdown_menu_sub,
};
use crate::ui::popover::{PopoverAnchor, PopoverProps, popover_portal};
use crate::ui::{OVERLAY_POPOVERS, apply_shadow_lg, popover_transition, radius_md, radius_sm};
use crate::wire::methods;
use crate::wire::types::SessionSummary;

const SESSION_MENU_KEY: &str = "sidebar/session-menu";
const SPACES_SUB_MENU_KEY: &str = "sidebar/session-menu/sub/spaces";
const DELETE_DIALOG_KEY: &str = "sidebar/delete-session-dialog";

/// Identifies which session row opened the shared `SessionMenu` portal.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionMenuTarget {
    pub session_id: String,
    pub anchor_key: String,
    /// Window-point rect `[x, y, 1, 1]` when opened via right-click (`on_secondary_press`).
    pub pointer_rect: Option<[f32; 4]>,
}

/// State owned by the `sidebar-menu` lane (`State::sidebar.menu`).
#[derive(Default)]
pub struct MenuState {
    pub open_target: Option<SessionMenuTarget>,
    pub delete_confirm_id: Option<String>,
    pub busy: bool,
}

/// Open the shared session context/ellipsis menu for `target`.
pub fn open_session_menu(s: &mut State, target: SessionMenuTarget) {
    s.ui.clear_submenu(SESSION_MENU_KEY);
    s.ui.clear_submenu(SPACES_SUB_MENU_KEY);
    s.sidebar.menu.open_target = Some(target);
}

/// Close the shared session menu if open.
pub fn close_session_menu(s: &mut State) {
    s.sidebar.menu.open_target = None;
    s.ui.close(SESSION_MENU_KEY);
    s.ui.clear_submenu(SESSION_MENU_KEY);
    s.ui.clear_submenu(SPACES_SUB_MENU_KEY);
}

// ---------------------------------------------------------------------------
// Pure display & Space/Project lookup helpers
// ---------------------------------------------------------------------------

/// Displayed title for a session (falling back to `"Untitled chat"` when blank).
fn display_title(sess: &SessionSummary) -> String {
    let trimmed = sess.title.trim();
    if trimmed.is_empty() {
        "Untitled chat".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Active custom spaces in space order (excludes Main and archived spaces; mirrors `customSpaces`
/// in `lib/lens.ts`).
fn custom_spaces(lenses: &[Lens]) -> Vec<&Lens> {
    lenses
        .iter()
        .filter(|l| l.id != MAIN_ID && !l.archived)
        .collect()
}

/// Names of active custom spaces that contain `project` (mirrors `spacesOfProject` in `lib/lens.ts`).
fn spaces_of_project(lenses: &[Lens], project: &str) -> Vec<String> {
    custom_spaces(lenses)
        .into_iter()
        .filter(|l| {
            l.projects
                .as_deref()
                .is_some_and(|ps| ps.iter().any(|p| p == project))
        })
        .map(|l| l.name.clone())
        .collect()
}

/// Right-aligned muted hint inside a menu row (`max-w-[55%] shrink-0 truncate text-xs text-fg-tertiary`).
fn hint_text(t: &Tok, value: impl Into<String>) -> El {
    text(value.into())
        .font(theme::text_xs(weight::NORMAL))
        .color(t.fg_tertiary)
        .max_w(120.0)
        .truncate()
}

/// Small 8px mineral color dot for Space items.
fn space_color_dot(t: &Tok, color_key: Option<&str>) -> El {
    el().size(8.0, 8.0)
        .radius(4.0)
        .fill(color_for(color_key, t))
        .a11y_hidden()
}

// ---------------------------------------------------------------------------
// Submenu builders (`ProjectItems` & `SpaceItems` from `SessionItem.tsx`)
// ---------------------------------------------------------------------------

/// Submenu entries for `"Move to project"`: all active projects (with `project_icon`, custom
/// Spaces hint, and checkmark on current), `"No project"` (`None`), and `"New project…"`.
fn project_submenu_entries(
    s: &State,
    cx: &mut Cx<State>,
    sess: &SessionSummary,
) -> Vec<DropdownEntry> {
    let t = tok(cx);
    let current = sess.project.as_deref();

    // Merge known active projects with any project currently assigned on the session so the
    // checkmark always has a visible row.
    let mut names = s.pickers.known_projects();
    if let Some(cur) = current
        && !cur.is_empty()
        && !names.iter().any(|p| p == cur)
    {
        names.push(cur.to_owned());
        names.sort();
    }

    let mut entries: Vec<DropdownEntry> = Vec::with_capacity(names.len() + 4);

    for proj in &names {
        let is_current = current == Some(proj.as_str());
        let in_spaces = spaces_of_project(&s.pickers.lenses, proj);
        let hint = (!in_spaces.is_empty()).then(|| format!("in {}", in_spaces.join(", ")));
        let icon = project_icon(s, cx, Some(proj), 14.0);

        let mut item_props = DropdownMenuItemProps::default().icon(icon);
        let trailing = match (hint.as_deref(), is_current) {
            (Some(h), true) => Some(
                row()
                    .items_center()
                    .gap(6.0)
                    .child(hint_text(t, h))
                    .child(icons::check(14.0, t.foreground)),
            ),
            (Some(h), false) => Some(hint_text(t, h)),
            (None, true) => Some(icons::check(14.0, t.foreground)),
            (None, false) => None,
        };
        if let Some(tr) = trailing {
            item_props = item_props.trailing(tr);
        }

        let sid = sess.id.clone();
        let proj_target = proj.clone();
        let mut item = dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/proj/{proj}"),
            proj.clone(),
            item_props,
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s);
                move_session_to_project(s, sid.clone(), Some(proj_target.clone()));
            },
        );
        if let Some(ref h) = hint {
            item = item.help(format!("{proj}, {h}"));
        }
        entries.push(DropdownEntry::Item(item));
    }

    if !names.is_empty() {
        entries.push(DropdownEntry::Separator);
    }

    // "No project" (unassigns project -> None).
    let no_proj_current = current.is_none();
    let mut no_proj_props =
        DropdownMenuItemProps::default().icon(icons::x(14.0, t.muted_foreground));
    if no_proj_current {
        no_proj_props = no_proj_props.trailing(icons::check(14.0, t.foreground));
    }
    let sid_none = sess.id.clone();
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        SESSION_MENU_KEY,
        format!("{SESSION_MENU_KEY}/proj-none"),
        "No project",
        no_proj_props,
        move |s: &mut State, _tx: &mut Tx| {
            close_session_menu(s);
            move_session_to_project(s, sid_none.clone(), None);
        },
    )));

    entries.push(DropdownEntry::Separator);

    // "New project…" opens the existing surface-1 NewProjectDialog.
    entries.push(DropdownEntry::Item(dropdown_menu_item(
        cx,
        SESSION_MENU_KEY,
        format!("{SESSION_MENU_KEY}/proj-new"),
        "New project\u{2026}",
        DropdownMenuItemProps::default().icon(icons::plus(14.0, t.muted_foreground)),
        |s: &mut State, _tx: &mut Tx| {
            close_session_menu(s);
            s.pickers.open_new_project_dialog();
        },
    )));

    entries
}

/// Nested submenu for a multi-project Space inside `"Spaces"` (mirrors `SpaceItems` in
/// `SessionItem.tsx` lines 225-241).
fn space_nested_sub(
    s: &State,
    cx: &mut Cx<State>,
    space: &Lens,
    projects: &[String],
    sess: &SessionSummary,
) -> El {
    let t = tok(cx);
    let current = sess.project.as_deref();
    let space_id = space.id.clone();
    let trigger_key = format!("{SPACES_SUB_MENU_KEY}/{space_id}/trigger");
    let content_key = format!("{SPACES_SUB_MENU_KEY}/{space_id}/content");
    let open = s.ui.is_submenu_open(SPACES_SUB_MENU_KEY, &space_id);
    let count_hint = format!("{} projects", projects.len());

    let sid_press = space_id.clone();
    let ck_press = content_key.clone();
    let sid_key = space_id.clone();
    let ck_key = content_key.clone();

    let trigger = row()
        .key(trigger_key.clone())
        .role("menuitem")
        .label(format!("{}, {count_hint}", space.name))
        .has_popup(HasPopup::Menu)
        .expanded(open)
        .controls(content_key.clone())
        .help(format!("{}, {count_hint}", space.name))
        .w_full()
        .items_center()
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .radius(radius_sm(t))
        .fill(if open { t.accent } else { Color::TRANSPARENT })
        .no_focus_ring()
        .unselectable()
        .focusable(true)
        .focus_highlight(t.accent)
        .press_on_return()
        .cursor(Cursor::Default)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let next = !s.ui.is_submenu_open(SPACES_SUB_MENU_KEY, &sid_press);
            s.ui.set_open_submenu(SPACES_SUB_MENU_KEY, next.then(|| sid_press.clone()));
            if next {
                tx.focus_when_shown(ck_press.clone(), true);
            }
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Right {
                s.ui.set_open_submenu(SPACES_SUB_MENU_KEY, Some(sid_key.clone()));
                tx.focus_when_shown(ck_key.clone(), true);
                true
            } else {
                false
            }
        })
        .child(space_color_dot(t, space.color.as_deref()))
        .child(
            text(space.name.clone())
                .font(theme::text_sm(weight::NORMAL))
                .color(if open {
                    t.accent_foreground
                } else {
                    t.popover_foreground
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(hint_text(t, count_hint))
        .child(icons::chevron_right(16.0, t.muted_foreground));

    if !open {
        return trigger;
    }

    let mut seen = BTreeSet::new();
    let mut sub_rows = Vec::with_capacity(projects.len());
    for proj in projects {
        if !seen.insert(proj.as_str()) {
            continue;
        }
        let is_current = current == Some(proj.as_str());
        let icon = project_icon(s, cx, Some(proj), 14.0);
        let mut props = DropdownMenuItemProps::default()
            .icon(icon)
            .disabled(is_current);
        if is_current {
            props = props.trailing(hint_text(t, "current"));
        }
        let sid = sess.id.clone();
        let proj_target = proj.clone();
        let row_el = dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SPACES_SUB_MENU_KEY}/{space_id}/proj/{proj}"),
            proj.clone(),
            props,
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s);
                move_session_to_project(s, sid.clone(), Some(proj_target.clone()));
            },
        )
        .help(if is_current {
            format!("{proj}, current")
        } else {
            proj.clone()
        });
        sub_rows.push(row_el);
    }

    let (win_w, _) = cx.window_size();
    let max_w = (win_w - 16.0).clamp(192.0, 256.0);
    let tk_left = trigger_key.clone();

    let sub_scroll = col()
        .key(format!("{content_key}/scroll"))
        .w_full()
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .child(col().w_full().padding(4.0).children(sub_rows));

    let sub_surface = apply_shadow_lg(
        col()
            .key(content_key)
            .role("menu")
            .label(space.name.clone())
            .orientation(Orientation::Vertical)
            .focus_group()
            .focus_group_axis(FocusGroupAxis::Vertical)
            .focus_group_wrap(true)
            .no_focus_follows()
            .min_w(192.0)
            .max_w(max_w)
            .min_h(0.0)
            .radius(radius_md(t))
            .fill(t.popover)
            .border(1.0, t.border)
            .no_focus_ring()
            .anchored_fit(trigger_key.clone(), Side::Right, Align::Start, 2.0)
            .anchored_margin(8.0)
            .anchored_round()
            .escape_band(EscapeBand::POPOVER)
            .on_escape(|s: &mut State, _tx: &mut Tx| {
                s.ui.clear_submenu(SPACES_SUB_MENU_KEY);
            })
            .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key == Key::Left {
                    s.ui.clear_submenu(SPACES_SUB_MENU_KEY);
                    tx.focus(tk_left.clone(), true);
                    true
                } else {
                    false
                }
            })
            .focus_return(trigger_key)
            .transition(popover_transition(Side::Right))
            .child(sub_scroll),
    );

    trigger.portal(OVERLAY_POPOVERS, sub_surface)
}

/// Submenu entries for `"Spaces"` (exact port of `SpaceItems` in `SessionItem.tsx`):
/// - Single-project Space moves straight to that project (disabled `"already here"` if current).
/// - Multi-project Space opens a nested submenu of its projects (`"current"` disabled).
/// - Empty Space is disabled (`"no projects"`).
fn space_submenu_entries(
    s: &State,
    cx: &mut Cx<State>,
    sess: &SessionSummary,
) -> Vec<DropdownEntry> {
    let t = tok(cx);
    let current = sess.project.as_deref();
    let spaces = custom_spaces(&s.pickers.lenses);
    let mut entries = Vec::with_capacity(spaces.len());

    for space in spaces {
        let projects = space.projects.as_deref().unwrap_or(&[]);
        if projects.len() > 1 {
            entries.push(DropdownEntry::Item(space_nested_sub(
                s, cx, space, projects, sess,
            )));
            continue;
        }

        let only = projects.first().map(String::as_str);
        let already = only.is_some() && current == only;
        let disabled = only.is_none() || already;
        let hint = match only {
            None => "no projects",
            Some(_) if already => "already here",
            Some(p) => p,
        };

        let props = DropdownMenuItemProps::default()
            .icon(space_color_dot(t, space.color.as_deref()))
            .trailing(hint_text(t, hint))
            .disabled(disabled);

        let sid = sess.id.clone();
        let target_proj = only.map(str::to_owned);
        let item = dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/space/{}", space.id),
            space.name.clone(),
            props,
            move |s: &mut State, _tx: &mut Tx| {
                if let Some(proj) = target_proj.clone() {
                    close_session_menu(s);
                    move_session_to_project(s, sid.clone(), Some(proj));
                }
            },
        )
        .help(format!("{}, {hint}", space.name));
        entries.push(DropdownEntry::Item(item));
    }

    entries
}

// ---------------------------------------------------------------------------
// Portals (`session_menu_portal` & `delete_session_dialog`)
// ---------------------------------------------------------------------------

/// Single shared `SessionMenu` portal mounted outside `El::virtual_rows`.
///
/// Returns an empty zero-size host when closed or if the targeted session is no longer present.
/// Anchors to `PopoverAnchor::Rect(r)` on right-click and `PopoverAnchor::Key(anchor_key)` on
/// `⋯` button press.
pub fn session_menu_portal(s: &State, cx: &mut Cx<State>) -> El {
    let Some(target) = s.sidebar.menu.open_target.as_ref() else {
        return el().key(format!("{SESSION_MENU_KEY}/host")).size(0.0, 0.0);
    };

    let Some(sess) = s
        .sidebar
        .store
        .sessions
        .iter()
        .find(|x| x.id == target.session_id)
    else {
        return el().key(format!("{SESSION_MENU_KEY}/host")).size(0.0, 0.0);
    };

    let t = tok(cx);
    let shown = display_title(sess);
    let pinned = sess.pinned;
    let archived = sess.archived;
    let remote_owned = !sess.here;
    let finished_subs = finished_subagent_count(
        &sess.id,
        &s.sidebar.store.sessions,
        &s.sidebar.store.activities,
        &s.sidebar.store.pending,
    );
    let has_spaces = !custom_spaces(&s.pickers.lenses).is_empty();
    let show_cli = can_open_in_cli(s);
    let is_selected = s.sidebar.list.selected_ids.contains(&sess.id);

    let mut items: Vec<El> = Vec::with_capacity(14);

    // 1. Rename
    {
        let sid = sess.id.clone();
        let title_now = shown.clone();
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/rename"),
            "Rename",
            DropdownMenuItemProps::default().icon(icons::pencil(16.0, t.muted_foreground)),
            move |s: &mut State, tx: &mut Tx| {
                close_session_menu(s);
                start_rename(s, &sid, &title_now, tx);
            },
        ));
    }

    // 2. Pin / Unpin
    {
        let sid = sess.id.clone();
        let next_pinned = !pinned;
        let icon = if pinned {
            icons::pin_off(16.0, t.muted_foreground)
        } else {
            icons::pin(16.0, t.muted_foreground)
        };
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/pin"),
            if pinned { "Unpin" } else { "Pin" },
            DropdownMenuItemProps::default().icon(icon),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s);
                toggle_pin_session(s, sid.clone(), next_pinned);
            },
        ));
    }

    // 3. Move to project (submenu)
    {
        let proj_entries = project_submenu_entries(s, cx, sess);
        items.push(dropdown_menu_sub(
            s,
            cx,
            SESSION_MENU_KEY,
            "project",
            "Move to project",
            proj_entries,
            DropdownSubProps::default()
                .icon(icons::folder_input(16.0, t.muted_foreground))
                .min_width(192.0),
        ));
    }

    // 4. Spaces (submenu, shown when active custom Spaces exist)
    if has_spaces {
        let space_entries = space_submenu_entries(s, cx, sess);
        items.push(dropdown_menu_sub(
            s,
            cx,
            SESSION_MENU_KEY,
            "spaces",
            "Spaces",
            space_entries,
            DropdownSubProps::default()
                .icon(icons::eye(16.0, t.muted_foreground))
                .min_width(192.0),
        ));
    }

    // 5. Take control (only when owned remotely, `!sess.here`)
    if remote_owned {
        let sid = sess.id.clone();
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/take"),
            "Take control",
            DropdownMenuItemProps::default().icon(icons::laptop(16.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s);
                take_session(s, sid.clone());
            },
        ));
    }

    // 6. Archive finished subagents (N) (only when `finished_subagent_count > 0`)
    if finished_subs > 0 {
        let sid = sess.id.clone();
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/archive-subagents"),
            format!("Archive finished subagents ({finished_subs})"),
            DropdownMenuItemProps::default().icon(icons::network(16.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s);
                archive_finished_subagents(s, sid.clone());
            },
        ));
    }

    // 7. Open in CLI (only when `can_open_in_cli(s)`)
    if show_cli {
        let sid = sess.id.clone();
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/open-cli"),
            "Open in CLI",
            DropdownMenuItemProps::default().icon(icons::terminal(16.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s);
                open_in_cli(s, Some(sid.clone()));
            },
        ));
    }

    // 8. Open in split / Open in new window + Select / Copy id (from SessionItem.tsx)
    {
        let sid = sess.id.clone();
        let stitle = sess.title.clone();
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/open-split"),
            "Open in split",
            DropdownMenuItemProps::default().icon(icons::columns_2(16.0, t.muted_foreground)),
            move |s: &mut State, tx: &mut Tx| {
                close_session_menu(s);
                let target = crate::panes::lib_panes::active_pane_leaf(s)
                    .or_else(|| match &s.route {
                        crate::app::Route::Session(id) => Some(id.clone()),
                        crate::app::Route::NewChat | crate::app::Route::View(_) => None,
                    });
                if let Some(target_leaf) = target {
                    if target_leaf != sid {
                        crate::panes::lib_panes::place_payload(
                            s,
                            &target_leaf,
                            crate::panes::DragPayload::Session {
                                session_id: sid.clone(),
                                title: stitle.clone(),
                            },
                            crate::panes::DropEdge::Right,
                            tx,
                        );
                    } else {
                        crate::panes::open_chat(s, sid.clone(), tx);
                    }
                } else {
                    crate::panes::open_chat(s, sid.clone(), tx);
                }
                tx.instant();
            },
        ));
    }

    {
        let sid = sess.id.clone();
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/open-window"),
            "Open in new window",
            DropdownMenuItemProps::default().icon(icons::external_link(16.0, t.muted_foreground)),
            move |s: &mut State, tx: &mut Tx| {
                close_session_menu(s);
                crate::panes::popout::open_popout(
                    s,
                    crate::panes::PopoutTarget::Session(sid.clone()),
                    tx,
                );
                tx.instant();
            },
        ));
    }

    {
        let sid = sess.id.clone();
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/select"),
            if is_selected { "Deselect" } else { "Select" },
            DropdownMenuItemProps::default().icon(icons::square_check(16.0, t.muted_foreground)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s);
                if !s.sidebar.list.selected_ids.remove(&sid) {
                    s.sidebar.list.selected_ids.insert(sid.clone());
                    s.sidebar.list.anchor_id = Some(sid.clone());
                } else if s.sidebar.list.selected_ids.is_empty() {
                    s.sidebar.list.anchor_id = None;
                }
            },
        ));
    }

    {
        let sid = sess.id.clone();
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/copy-id"),
            "Copy id",
            DropdownMenuItemProps::default().icon(icons::copy(16.0, t.muted_foreground)),
            move |s: &mut State, tx: &mut Tx| {
                close_session_menu(s);
                tx.copy(sid.clone());
                s.new_chat.status_notice = Some("Copied session ID".to_owned());
            },
        ));
    }

    // 9. Separator + Archive / Unarchive
    items.push(dropdown_menu_separator(cx));

    {
        let sid = sess.id.clone();
        let next_archived = !archived;
        let icon = if archived {
            icons::archive_restore(16.0, t.muted_foreground)
        } else {
            icons::archive(16.0, t.muted_foreground)
        };
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/archive"),
            if archived { "Unarchive" } else { "Archive" },
            DropdownMenuItemProps::default().icon(icon),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s);
                toggle_archive_session(s, sid.clone(), next_archived);
            },
        ));
    }

    // 10. Delete (destructive -> opens Delete chat? AlertDialog)
    {
        let sid = sess.id.clone();
        items.push(dropdown_menu_item(
            cx,
            SESSION_MENU_KEY,
            format!("{SESSION_MENU_KEY}/delete"),
            "Delete",
            DropdownMenuItemProps::default()
                .destructive()
                .icon(icons::trash_2(16.0, t.destructive)),
            move |s: &mut State, _tx: &mut Tx| {
                close_session_menu(s);
                s.sidebar.menu.delete_confirm_id = Some(sid.clone());
            },
        ));
    }

    let items_col = col()
        .key(format!("{SESSION_MENU_KEY}/items"))
        .w_full()
        .padding(4.0) // p-1
        .children(items);

    let scroll = col()
        .key(format!("{SESSION_MENU_KEY}/scroll"))
        .w_full()
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .child(items_col);

    let menu_body = col()
        .key(format!("{SESSION_MENU_KEY}/menu"))
        .role("menu")
        .label("Chat options")
        .orientation(Orientation::Vertical)
        .focus_group()
        .focus_group_axis(FocusGroupAxis::Vertical)
        .focus_group_wrap(true)
        .no_focus_follows()
        .min_w(260.0)
        .max_w(288.0)
        .min_h(0.0)
        .child(scroll);

    let (anchor, side_offset) = match target.pointer_rect {
        Some(rect) => (PopoverAnchor::Rect(rect), 2.0),
        None => (PopoverAnchor::Key(target.anchor_key.clone()), 4.0),
    };

    let props = PopoverProps::default()
        .anchor(anchor)
        .side(Side::Right)
        .align(Align::Start)
        .side_offset(side_offset)
        .collision_padding(8.0)
        .width(None)
        .max_width(288.0)
        .padding(0.0)
        .modal(true)
        .a11y_label("Chat options")
        .on_close(|s: &mut State, _tx: &mut Tx| close_session_menu(s));

    popover_portal(cx, SESSION_MENU_KEY, true, menu_body, props)
}

/// `Delete chat?` confirmation dialog mounted at sidebar root.
///
/// Mirrors the `AlertDialog` block in `SessionItem.tsx` lines 523-536 using `crate::ui::dialog`
/// configured without an `X` button or outside-click dismiss (`AlertDialog` semantics).
pub fn delete_session_dialog(s: &State, cx: &mut Cx<State>) -> El {
    let Some(target_id) = s.sidebar.menu.delete_confirm_id.as_ref() else {
        return dialog_with(cx, DELETE_DIALOG_KEY, false, el(), DialogProps::default());
    };

    let shown = s
        .sidebar
        .store
        .sessions
        .iter()
        .find(|x| &x.id == target_id)
        .map(display_title)
        .unwrap_or_else(|| target_id.clone());
    let busy = s.sidebar.menu.busy;
    let id_for_delete = target_id.clone();

    let title_key = format!("{DELETE_DIALOG_KEY}/title");
    let desc_key = format!("{DELETE_DIALOG_KEY}/desc");

    // AlertDialogHeader: gap-1.5 (6px), left-aligned on desktop
    let header = col()
        .w_full()
        .gap(6.0)
        .child(dialog_title(cx, Some(&title_key), "Delete chat?"))
        .child(dialog_description(
            cx,
            Some(&desc_key),
            format!("\u{201C}{shown}\u{201D} and any subagent chats under it are removed for good."),
        ));

    // AlertDialogCancel (outline) + AlertDialogAction (default primary, matching SessionItem.tsx)
    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Default)
            .key(format!("{DELETE_DIALOG_KEY}/cancel"))
            .disabled(busy),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        if !s.sidebar.menu.busy {
            s.sidebar.menu.delete_confirm_id = None;
        }
    });

    let delete_btn = button_with(
        cx,
        if busy { "Deleting\u{2026}" } else { "Delete" },
        ButtonProps::new(ButtonVariant::Default, ButtonSize::Default)
            .key(format!("{DELETE_DIALOG_KEY}/confirm"))
            .disabled(busy)
            .default_button(true),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        if !s.sidebar.menu.busy {
            s.sidebar.menu.delete_confirm_id = None;
            delete_session_now(s, id_for_delete.clone(), tx);
        }
    });

    let footer = dialog_footer(cx, vec![cancel_btn, delete_btn], DialogFooterProps::default());
    let content = col().w_full().gap(16.0).child(header).child(footer);

    let props = DialogProps::default()
        .max_width(512.0) // sm:max-w-lg
        .padding(24.0) // p-6
        .gap(16.0) // gap-4
        .show_close_button(false)
        .close_on_outside_click(false)
        .title_key(title_key)
        .description_key(desc_key)
        .on_close(|s: &mut State, _tx: &mut Tx| {
            if !s.sidebar.menu.busy {
                s.sidebar.menu.delete_confirm_id = None;
            }
        });

    dialog_with(cx, DELETE_DIALOG_KEY, true, content, props)
}

// ---------------------------------------------------------------------------
// Session mutation RPC helpers (optimistic UI updates + refresh on error)
// ---------------------------------------------------------------------------

/// Pin or unpin a session via `methods::PinSession` (with optimistic update).
pub fn toggle_pin_session(s: &mut State, id: String, pinned: bool) {
    if let Some(sess) = s.sidebar.store.sessions.iter_mut().find(|x| x.id == id) {
        sess.pinned = pinned;
    }
    rebuild_rows(s);

    s.rpc.call::<methods::PinSession>((id, pinned), |s, res, _tx| {
        if let Err(err) = res {
            s.new_chat.status_notice = Some(err.message);
        }
        refresh_sessions(s);
    });
}

/// Archive or unarchive a session via `methods::ArchiveSession` (with optimistic update).
pub fn toggle_archive_session(s: &mut State, id: String, archived: bool) {
    if let Some(sess) = s.sidebar.store.sessions.iter_mut().find(|x| x.id == id) {
        sess.archived = archived;
    }
    rebuild_rows(s);

    s.rpc
        .call::<methods::ArchiveSession>((id, archived), |s, res, _tx| {
            if let Err(err) = res {
                s.new_chat.status_notice = Some(err.message);
            }
            refresh_sessions(s);
        });
}

/// Permanently delete a session via `methods::DeleteSession` and navigate away if currently open.
pub fn delete_session_now(s: &mut State, id: String, tx: &mut Tx) {
    // Collect `id` and any descendant subagent sessions so optimistic removal drops the whole tree.
    let mut removed: BTreeSet<String> = BTreeSet::new();
    removed.insert(id.clone());
    loop {
        let before = removed.len();
        for sess in &s.sidebar.store.sessions {
            if let Some(ref parent) = sess.parent
                && removed.contains(parent)
            {
                removed.insert(sess.id.clone());
            }
        }
        if removed.len() == before {
            break;
        }
    }

    let is_open = matches!(&s.route, Route::Session(cur) if removed.contains(cur));

    s.sidebar.store.sessions.retain(|x| !removed.contains(&x.id));
    for rid in &removed {
        s.sidebar.list.selected_ids.remove(rid);
        s.sidebar.store.lingering.remove(rid);
        s.sidebar.store.unread.remove(rid);
        s.sidebar.store.activities.remove(rid);
        s.sidebar.store.pending.remove(rid);
        s.sidebar.tree.expanded_roots.remove(rid);
        s.sidebar.tree.show_all_roots.remove(rid);
        s.sidebar.tree.agents_by_root.remove(rid);
        s.sidebar.tree.costs_by_root.remove(rid);
        s.sidebar.tree.loading_roots.remove(rid);
    }
    if s.sidebar
        .list
        .anchor_id
        .as_deref()
        .is_some_and(|a| removed.contains(a))
    {
        s.sidebar.list.anchor_id = None;
    }
    if s.sidebar
        .menu
        .open_target
        .as_ref()
        .is_some_and(|t| removed.contains(&t.session_id))
    {
        close_session_menu(s);
    }
    if s.sidebar
        .menu
        .delete_confirm_id
        .as_deref()
        .is_some_and(|d| removed.contains(d))
    {
        s.sidebar.menu.delete_confirm_id = None;
    }

    rebuild_rows(s);

    if is_open {
        crate::app::navigate(s, Route::NewChat, tx);
    }

    s.sidebar.menu.busy = true;
    s.rpc.call::<methods::DeleteSession>((id,), |s, res, _tx| {
        s.sidebar.menu.busy = false;
        if let Err(err) = res {
            s.new_chat.status_notice = Some(err.message);
        }
        refresh_sessions(s);
    });
}

/// Move a session to `project` (`None` = Ungrouped) via `methods::SetSessionProject`.
pub fn move_session_to_project(s: &mut State, id: String, project: Option<String>) {
    let next = project
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty());

    let idx = s
        .sidebar
        .store
        .index
        .index_of(&id)
        .filter(|&i| s.sidebar.store.sessions.get(i).is_some_and(|x| x.id == id))
        .or_else(|| s.sidebar.store.sessions.iter().position(|x| x.id == id));
    if let Some(i) = idx {
        if s.sidebar.store.sessions[i].project == next {
            return;
        }
        s.sidebar.store.sessions[i].project = next.clone();
    }
    rebuild_rows(s);

    s.rpc
        .call::<methods::SetSessionProject>((id, next), |s, res, _tx| {
            if let Err(err) = res {
                s.new_chat.status_notice = Some(err.message);
            }
            refresh_sessions(s);
        });
}

/// Archive finished subagents under `root_id` via `methods::ArchiveFinishedSubagents`.
pub fn archive_finished_subagents(s: &mut State, root_id: String) {
    let root_for_cb = root_id.clone();
    s.rpc
        .call::<methods::ArchiveFinishedSubagents>((root_id,), move |s, res, _tx| match res {
            Ok(done) => {
                if !done.archived.is_empty() {
                    let archived_set: BTreeSet<String> = done.archived.into_iter().collect();
                    for sess in &mut s.sidebar.store.sessions {
                        if archived_set.contains(&sess.id) {
                            sess.archived = true;
                        }
                    }
                    if let Some(agents) = s.sidebar.tree.agents_by_root.get_mut(&root_for_cb) {
                        agents.retain(|a| !archived_set.contains(&a.id));
                    }
                }
                rebuild_rows(s);
                refresh_sessions(s);
                s.new_chat.status_notice = Some(if done.count == 0 {
                    "No finished subagents to archive".to_owned()
                } else {
                    format!(
                        "Archived {} finished subagent{}",
                        done.count,
                        if done.count == 1 { "" } else { "s" }
                    )
                });
            }
            Err(err) => {
                s.new_chat.status_notice = Some(err.message);
                refresh_sessions(s);
            }
        });
}

/// Take ownership of a remote-owned session via `methods::SessionTake`.
pub fn take_session(s: &mut State, id: String) {
    let id_for_cb = id.clone();
    s.rpc.call::<methods::SessionTake>(
        (id, "user".to_owned()),
        move |s, res, _tx| match res {
            Ok(owner) => {
                if let Some(sess) = s
                    .sidebar
                    .store
                    .sessions
                    .iter_mut()
                    .find(|x| x.id == id_for_cb)
                {
                    sess.owner = owner.owner;
                    sess.here = owner.here;
                    sess.epoch = owner.epoch;
                }
                rebuild_rows(s);
                refresh_sessions(s);
            }
            Err(err) => {
                s.new_chat.status_notice = Some(err.message);
                refresh_sessions(s);
            }
        },
    );
}
